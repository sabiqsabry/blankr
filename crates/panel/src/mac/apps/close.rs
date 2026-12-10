//! "Quit Apps on Close". One slow timer, which exists only while the setting is on, and
//! lives on after the panel is hidden. Each tick:
//!
//! 1. asks the window server for every window (one call) and counts, per app and including
//!    its helper processes, the ones a person could have opened (`blankr_core::apps::is_window`),
//!    the ones it keeps on a desktop without showing them (minimised, or closed but kept) and
//!    the open questions and panels above the normal layer;
//! 2. `blankr_core::apps::CloseWatch` finds the apps that had a window and now have none, and
//!    decides by how much is known (`Trust`):
//!    * **Accessibility works**: after two empty checks (3 s) a short-lived thread asks the app
//!      itself through the Accessibility interface (`ax.rs`) and the app is asked to quit,
//!      politely, only if that agrees.
//!    * **It does not** (not given yet, or macOS holds a stale grant for an older build): a
//!      stricter rule from the window server's data alone: four empty checks (6 s), and no
//!      minimised, kept, other-desktop or full-screen window, no open question or panel, not
//!      hidden, finished starting, and a window seen since watching began. An app that is
//!      asked twice and keeps running is left alone.
//!
//!    Menu bar items do not exempt an app; the "Keep running" list does.
//!
//! 3. Every change of what is known about an app is one line in the system log, subsystem
//!    the product's id, category `quit-on-close` (no window titles, nothing on every check):
//!    `log show --last 5m --predicate 'category == "quit-on-close"'`. The last reason for
//!    each app is also the tip on its row in the App Manager.
//!
//! Why the Accessibility answer is used when there is one: the window server's list also
//! holds invisible strips and helper windows for every app, so it can say "a window exists"
//! (other desktops and displays, full-screen ones included) but never "none do" with
//! certainty. The Accessibility answer cannot see other desktops but knows exactly which
//! windows are real. Together they are safe. The stricter rule gives up speed instead: it
//! treats anything it cannot explain as an open window. It never quits an app on a hunch,
//! and nothing is ever forced.

use std::cell::RefCell;
use std::ffi::{CString, c_void};

use blankr_core::apps::{Ax, CloseWatch, Outcome, Seen, Trust, Watching, Why, is_listed, judge};
use blankr_ui::mac::{bundle_id, timer};
use blankr_ui::{PANEL_SUFFIX, product};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSTimer};

use super::{ax, read};
use crate::mac::permissions::Accessibility;

/// Two checks in a row are needed with Accessibility (four without), so this is also the
/// pause before an app is asked. Accessibility is only asked about apps that look
/// windowless, never on every tick.
const INTERVAL: f64 = 1.5;

/// Test builds write what they decide here, inside the test data folder.
macro_rules! trace {
    ($($arg:tt)*) => {
        #[cfg(feature = "test-hooks")]
        trace(&format!($($arg)*));
    };
}

struct State {
    watch: CloseWatch,
    timer: Option<Retained<NSTimer>>,
    /// Changes whenever the switch does, so a late answer from a thread is ignored.
    generation: u64,
    status: Watching,
    /// How the last check was made, to log when it changes.
    trust: Option<Trust>,
    /// The person is away (locked screen, another user in front): nothing is counted.
    away: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        watch: CloseWatch::default(),
        timer: None,
        generation: 0,
        status: Watching::Off,
        trust: None,
        away: false,
    });
}

/// The one place that asks whether Accessibility works for this program.
fn trust() -> Trust {
    if Accessibility::status() == blankr_core::permissions::Status::Granted { Trust::Full } else { Trust::Basic }
}

/// Starts or stops watching, to match the setting. Takes effect at once: the timer is
/// created or removed right here. `prompt` lets macOS ask for the Accessibility
/// permission, which only the person turning the switch on should cause.
pub fn apply(on: bool, prompt: bool) {
    let start = STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.generation += 1;
        if on && state.timer.is_none() {
            let t = timer(INTERVAL, true, tick);
            t.setTolerance(INTERVAL / 3.0);
            state.timer = Some(t);
            true
        } else if !on {
            if let Some(t) = state.timer.take() {
                t.invalidate();
            }
            state.watch.reset();
            state.status = Watching::Off;
            state.trust = None;
            state.away = false;
            false
        } else {
            false
        }
    });
    trace!("apply on={on} started={start}");
    if start {
        log("watching started");
    } else if !on {
        log("watching stopped");
    }
    if on && start {
        if prompt {
            Accessibility::request_once();
        }
        // The first look, so apps already open are known to have had windows.
        tick();
    }
}

/// What to show under the switch.
pub fn status() -> Watching {
    STATE.with(|state| state.borrow().status)
}

/// The last thing decided about an app, in a sentence, for its row in the App Manager.
pub fn why(pid: i32) -> Option<String> {
    STATE.with(|state| state.borrow().watch.why(u32::try_from(pid).ok()?).map(Why::describe))
}

/// This program, its editor and the other product, none of which may be closed.
pub fn protected() -> Vec<String> {
    let p = product();
    vec![
        bundle_id(),
        p.id.to_owned(),
        format!("{}{PANEL_SUFFIX}", p.id),
        p.companion.id.to_owned(),
        p.companion.mac_panel.to_owned(),
    ]
}

/// What one thread is asked to find out about one app.
#[derive(Clone)]
struct Job {
    pid: i32,
    id: String,
    /// Verify (is it windowless?) or probe (is the new window an ordinary one?).
    probe: bool,
    /// Transparent windows it keeps, which Accessibility lists as windows.
    invisible: u32,
}

fn tick() {
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("BLANKR_TEST_MANUAL_TICKS").is_some() {
        return;
    }
    run(false);
}

fn settings() -> Option<Option<Vec<String>>> {
    crate::mac::with(|app| {
        let s = app.settings();
        s.quit_apps_on_close.then_some(s.keep_running)
    })
}

/// Whether the person is not at the computer: the screen is locked, the display is asleep or
/// another user's session is in front. While the screen is locked the window server lists
/// none of the session's windows at all (measured), so every app would look windowless.
/// Nothing is counted then.
fn session_away() -> bool {
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("BLANKR_TEST_IGNORE_LOCK").is_some() {
        return false;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *mut NSDictionary<NSString, AnyObject>;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayIsAsleep(display: u32) -> u32;
    }
    // SAFETY: plain queries.
    if unsafe { CGDisplayIsAsleep(CGMainDisplayID()) } != 0 {
        return true;
    }
    // SAFETY: a "Copy" function: the result is a new dictionary (or null), owned here.
    let Some(dictionary) = (unsafe { Retained::from_raw(CGSessionCopyCurrentDictionary()) }) else { return false };
    let flag = |key: &str| {
        dictionary
            .objectForKey(&NSString::from_str(key))
            .and_then(|v| v.downcast_ref::<NSNumber>().map(NSNumber::boolValue))
    };
    flag("CGSSessionScreenIsLocked") == Some(true) || flag("kCGSSessionOnConsoleKey") == Some(false)
}

/// Test builds only: `BLANKR_TEST_ONLY` (comma-separated id prefixes) limits what is
/// watched, so a test on someone's computer cannot touch the apps they are using.
fn test_scope(id: &str) -> bool {
    #[cfg(feature = "test-hooks")]
    if let Ok(only) = std::env::var("BLANKR_TEST_ONLY") {
        return only.split(',').any(|p| !p.is_empty() && id.starts_with(p));
    }
    let _ = id;
    true
}

/// One check. `wait` (tests only) does the Accessibility part here instead of on a thread.
fn run(wait: bool) {
    let Some(excluded) = settings() else { return };
    let Some(excluded) = excluded else { return apply(false, false) };
    let away = session_away();
    if STATE.with(|state| std::mem::replace(&mut state.borrow_mut().away, away)) != away {
        log(if away { "screen locked or session inactive: pausing" } else { "back: resuming" });
    }
    if away {
        return;
    }
    // Checked every time, so the permission works the moment it is granted, and stops
    // working the moment it is taken away or goes stale.
    let trust = trust();
    let apps = read::running();
    let windows = read::windows(&apps);
    let seen: Vec<Seen> = apps
        .iter()
        .filter(|a| !a.id.is_empty())
        .filter(|a| test_scope(&a.id))
        .map(|a| {
            let w = windows.get(&a.pid).copied().unwrap_or_default();
            Seen {
                pid: a.pid as u32,
                id: a.id.clone(),
                windows: w.normal,
                present: w.present,
                dialogs: w.dialogs,
                status_item: w.status_item,
                hidden: a.app.isHidden(),
                launched: a.app.isFinishedLaunching(),
            }
        })
        .collect();
    let (check, generation, changes, tier) = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let check = state.watch.check(&seen, &excluded, &protected(), trust);
        let n = state.watch.watching();
        state.status = if trust == Trust::Full { Watching::Apps(n) } else { Watching::Basic(n) };
        let tier = (state.trust != Some(trust)).then(|| state.trust.replace(trust));
        (check, state.generation, state.watch.take_changes(), tier)
    });
    if tier.is_some() {
        log(match trust {
            Trust::Full => "Accessibility works: apps are checked through it",
            Trust::Basic => "Accessibility does not work for this build: using the careful window-server rule only",
        });
    }
    for (pid, why) in changes {
        if why != Why::Protected
            && let Some(app) = seen.iter().find(|s| s.pid == pid)
        {
            let extra = match why {
                Why::HasWindow(n) => format!(" ({n})"),
                _ => String::new(),
            };
            let menu =
                if app.status_item && matches!(why, Why::Asked | Why::HasWindow(_)) { ", menu bar item" } else { "" };
            log(&format!("{} pid {pid}: {}{extra}{menu}", app.id, why.label()));
        }
    }
    #[cfg(feature = "test-hooks")]
    for s in &seen {
        trace!(
            "  {} pid {} windows {} present {} dialogs {} status_item {} hidden {} launched {}",
            s.id, s.pid, s.windows, s.present, s.dialogs, s.status_item, s.hidden, s.launched
        );
    }
    // Without Accessibility the decision is already made: ask, after a last look.
    for &pid in &check.quit {
        let Some(app) = seen.iter().find(|s| s.pid == pid) else { continue };
        let sent = !is_listed(&excluded, &app.id) && still_empty(pid as i32, trust) && ask_to_quit(pid as i32, &app.id);
        if !sent {
            not_asked(pid as i32, &app.id);
        }
    }
    let jobs: Vec<Job> = check
        .verify
        .iter()
        .map(|&p| (p, false))
        .chain(check.probe.iter().map(|&p| (p, true)))
        .filter_map(|(pid, probe)| {
            let id = seen.iter().find(|s| s.pid == pid)?.id.clone();
            let invisible = windows.get(&(pid as i32)).map_or(0, |w| w.invisible);
            Some(Job { pid: pid as i32, id, probe, invisible })
        })
        .collect();
    if jobs.is_empty() {
        return;
    }
    if wait {
        let answers = ask(&jobs);
        answered(generation, answers);
    } else {
        // Accessibility calls can take as long as the app does to answer: not on this thread.
        std::thread::spawn(move || {
            let answers = ask(&jobs);
            DispatchQueue::main().exec_async(move || answered(generation, answers));
        });
    }
}

type Answer = (Job, Option<Ax>);

fn ask(jobs: &[Job]) -> Vec<Answer> {
    jobs.iter().map(|j| (j.clone(), ax::read(j.pid))).collect()
}

/// Back on the main thread with what the apps said.
fn answered(generation: u64, answers: Vec<Answer>) {
    let Some(excluded) = settings().flatten() else { return };
    if STATE.with(|state| state.borrow().generation) != generation {
        return;
    }
    for (job, ax) in answers {
        if job.probe {
            let ordinary = ax.as_ref().map_or(0, Ax::documents);
            STATE.with(|state| state.borrow_mut().watch.probed(job.pid as u32, ordinary));
            trace!("probe {} pid {}: ordinary windows {ordinary}", job.id, job.pid);
            continue;
        }
        let mut outcome = judge(ax.as_ref(), job.invisible);
        // The last look, right before acting: the list may have changed since, and so may
        // the "Keep running" list.
        if outcome == Outcome::Quit && (is_listed(&excluded, &job.id) || !still_empty(job.pid, Trust::Full)) {
            outcome = Outcome::Stay;
        }
        trace!("verify {} pid {}: ax {:?} -> {outcome:?}", job.id, job.pid, ax);
        let ask = STATE.with(|state| state.borrow_mut().watch.settle(job.pid as u32, outcome));
        report(job.pid, &job.id);
        if ask && !ask_to_quit(job.pid, &job.id) {
            not_asked(job.pid, &job.id);
        }
    }
}

/// Writes the reasons that changed because of an answer.
fn report(pid: i32, id: &str) {
    let changes = STATE.with(|state| state.borrow_mut().watch.take_changes());
    for (changed, why) in changes {
        if changed as i32 == pid {
            log(&format!("{id} pid {pid}: {}", why.label()));
        }
    }
}

/// The last look before asking: still no window, by the same rule that said so.
fn still_empty(pid: i32, trust: Trust) -> bool {
    let apps = read::running();
    let windows = read::windows(&apps);
    let w = windows.get(&pid).copied().unwrap_or_default();
    let alive = apps.iter().find(|a| a.pid == pid).is_some_and(|a| !a.app.isHidden());
    trace!("last look pid {pid}: alive {alive} windows {} present {} dialogs {}", w.normal, w.present, w.dialogs);
    alive && w.normal == 0 && (trust == Trust::Full || (w.present == 0 && w.dialogs == 0))
}

/// Sends the normal quit. `false` means it was not sent: the process could not be found
/// under that id any more, or macOS refused to deliver it.
fn ask_to_quit(pid: i32, id: &str) -> bool {
    // From the list of running apps, not looked up by number: that lookup was seen to find
    // nothing for a live app just after other apps had quit.
    let Some(app) = read::running().into_iter().find(|a| a.pid == pid).map(|a| a.app) else {
        trace!("not asked {id} pid {pid}: no such process");
        return false;
    };
    // The number may have been reused since the check.
    if app.isTerminated() || app.bundleIdentifier().is_none_or(|b| !b.to_string().eq_ignore_ascii_case(id)) {
        trace!("not asked {id} pid {pid}: ended or another program, terminated {}", app.isTerminated());
        return false;
    }
    trace!("terminate {id} pid {pid}");
    log(&format!("{id} pid {pid}: asking it to quit (normal quit, never forced)"));
    // Politely, never forced: the app may ask about unsaved work, and may say no. It is not
    // asked again until a window of its own has been open and closed.
    let sent = app.terminate();
    if !sent {
        trace!("not asked {id} pid {pid}: terminate returned false");
        log(&format!("{id} pid {pid}: the quit could not be sent"));
    }
    sent
}

/// The watcher had marked the app as asked, but nothing was sent: take that back.
fn not_asked(pid: i32, id: &str) {
    STATE.with(|state| state.borrow_mut().watch.not_asked(pid as u32));
    report(pid, id);
}

// The system log

#[link(name = "System")]
unsafe extern "C" {
    fn os_log_create(subsystem: *const std::ffi::c_char, category: *const std::ffi::c_char) -> *mut c_void;
    fn _os_log_impl(
        dso: *const c_void,
        log: *mut c_void,
        kind: u8,
        format: *const std::ffi::c_char,
        buffer: *const u8,
        size: u32,
    );
}

/// One line in the unified log: subsystem the product's id, category `quit-on-close`. Called
/// only when something changes, never on every check, and never with a window title.
fn log(line: &str) {
    use std::sync::OnceLock;
    struct Handle(*mut c_void);
    // SAFETY: an os_log_t is a thread-safe object that is never freed.
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}
    static LOG: OnceLock<Handle> = OnceLock::new();
    let handle = LOG.get_or_init(|| {
        let subsystem = CString::new(product().id).unwrap_or_default();
        // SAFETY: two C strings; the result lives for the rest of the program.
        Handle(unsafe { os_log_create(subsystem.as_ptr(), c"quit-on-close".as_ptr()) })
    });
    let Ok(text) = CString::new(line) else { return };
    if handle.0.is_null() {
        return;
    }
    // What the compiler writes for `os_log("%{public}s", text)`: a summary byte (0x02: has
    // a string), the number of arguments, then per argument its kind (0x22: public C
    // string), its size and the bytes, here the pointer.
    let mut buffer = [0u8; 12];
    buffer[0] = 0x02;
    buffer[1] = 1;
    buffer[2] = 0x22;
    buffer[3] = 8;
    buffer[4..].copy_from_slice(&(text.as_ptr() as usize).to_ne_bytes());
    // SAFETY: the format and buffer agree (one public string), and `text` outlives the call.
    unsafe {
        let dso = libc::dlsym(libc::RTLD_DEFAULT, c"_mh_execute_header".as_ptr());
        // OS_LOG_TYPE_DEFAULT is 0.
        _os_log_impl(dso, handle.0, 0, c"%{public}s".as_ptr(), buffer.as_ptr(), buffer.len() as u32);
    }
}

#[cfg(feature = "test-hooks")]
fn trace(line: &str) {
    use std::io::Write;
    let path = blankr_ui::mac::data_directory().join("close-test.log");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

/// Test builds only: lets a script drive the watcher without waiting for the timer.
/// "testCloseSet" ("on" or "off") is the switch, "testKeepRunning" sets the list from
/// comma-separated ids, "testCloseTick" runs one check and finishes it before returning,
/// "testCloseState" writes whether the timer exists. All write to `close-test.log`.
#[cfg(feature = "test-hooks")]
pub fn register_test_hooks() {
    use blankr_ui::mac::observe;
    observe("testCloseSet", |value| {
        let on = value == "on";
        crate::mac::with(|app| app.change_settings(|s| s.quit_apps_on_close = on));
        apply(on, false);
    });
    observe("testKeepRunning", |value| {
        crate::mac::with(|app| {
            app.change_settings(|s| {
                s.keep_running = value.split(',').filter(|v| !v.is_empty()).map(str::to_owned).collect();
            })
        });
    });
    observe("testCloseTick", |_| {
        let on = STATE.with(|state| state.borrow().timer.is_some());
        trace!("--- tick (watcher {})", if on { "on" } else { "off" });
        if on {
            run(true);
        }
    });
    observe("testCloseState", |_| {
        let (on, status) = STATE.with(|state| (state.borrow().timer.is_some(), state.borrow().status));
        trace!("state: timer {} status {status:?}", if on { "exists" } else { "removed" });
    });
}
