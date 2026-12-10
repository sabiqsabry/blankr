//! "Quit Apps on Close". One slow timer, which exists only while the setting is on, and
//! lives on after the panel is hidden. Each tick:
//!
//! 1. reads the window server's list (`windows.rs`) and sorts every app's windows, helper
//!    processes included, into the ones the person still has (shown, on another desktop,
//!    minimised, hidden with the app), panels and dialogs, and leftovers the app closed or
//!    ordered out but keeps;
//! 2. `blankr_core::apps::CloseWatch` finds the apps that had a window and now have none for
//!    two checks (1.5 to 3 seconds). Where Accessibility works, a short-lived thread then
//!    asks the app for minimised windows (`ax.rs`); without it the window server's answer
//!    stands. The app is asked to quit, normally, never forced.
//! 3. Every change of what is known about an app is one line in the system log, subsystem
//!    the product's id, category `quit-on-close`, with the window counts (no window titles,
//!    nothing on every check). In Terminal (zsh has its own `log`, so give the full path):
//!    `/usr/bin/log show --last 5m --predicate 'category == "quit-on-close"'`. The last
//!    reason for each app is also the tip on its row in the App Manager.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::time::Instant;

use blankr_core::apps::{CloseWatch, Held, Seen, Trust, Watching, Why, is_listed, judge};
use blankr_ui::mac::{bundle_id, timer};
use blankr_ui::{PANEL_SUFFIX, product};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSTimer};

use super::{ax, read, windows};
use crate::mac::permissions::Accessibility;

/// Two checks in a row are needed, so this is also the pause before an app is asked.
/// Accessibility is only asked about apps that look windowless, never on every tick.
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
    /// The watched apps of the last check, and when each one that was asked was asked, so
    /// that the log can say what became of them.
    last: HashMap<i32, (String, Option<Instant>)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        watch: CloseWatch::default(),
        timer: None,
        generation: 0,
        status: Watching::Off,
        trust: None,
        away: false,
        last: HashMap::new(),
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
            state.last.clear();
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
    #[cfg(feature = "test-hooks")]
    let started = Instant::now();
    let seen = look();
    let (check, generation, changes, tier) = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let check = state.watch.check(&seen, &excluded, &protected(), trust);
        let n = state.watch.watching();
        state.status = if trust == Trust::Full { Watching::Apps(n) } else { Watching::Basic(n) };
        let tier = (state.trust != Some(trust)).then(|| state.trust.replace(trust));
        (check, state.generation, state.watch.take_changes(), tier)
    });
    trace!("check took {:.1} ms for {} apps", started.elapsed().as_secs_f64() * 1000.0, seen.len());
    if tier.is_some() {
        log(match trust {
            Trust::Full => "Accessibility works: it is asked once more before each quit",
            Trust::Basic => "Accessibility does not work for this build: going by the window list alone",
        });
    }
    for (pid, why) in changes {
        if why != Why::Protected
            && let Some(app) = seen.iter().find(|s| s.pid == pid)
        {
            log(&format!("{} pid {pid}: {} [{}]", app.id, why.label(), counts(&app.held)));
        }
    }
    followed(&seen);
    #[cfg(feature = "test-hooks")]
    for s in &seen {
        trace!(
            "  {} pid {} {} hidden {} launched {} background {} hosts {}",
            s.id,
            s.pid,
            counts(&s.held),
            s.hidden,
            s.launched,
            s.background,
            s.hosts_another
        );
    }
    // Without Accessibility the decision is already made: ask, after a last look.
    for &pid in &check.quit {
        let Some(app) = seen.iter().find(|s| s.pid == pid) else { continue };
        finish(pid as i32, &app.id, &excluded, trust);
    }
    let jobs: Vec<(i32, String)> = check
        .verify
        .iter()
        .filter_map(|&pid| Some((pid as i32, seen.iter().find(|s| s.pid == pid)?.id.clone())))
        .collect();
    if jobs.is_empty() {
        return;
    }
    if wait {
        answered(generation, ask(jobs));
    } else {
        // Accessibility calls can take as long as the app does to answer: not on this thread.
        std::thread::spawn(move || {
            let answers = ask(jobs);
            DispatchQueue::main().exec_async(move || answered(generation, answers));
        });
    }
}

/// The apps as they are now.
fn look() -> Vec<Seen> {
    let apps = read::running();
    let held = windows::read(&apps);
    let declared: Vec<_> = apps.iter().map(|a| read::declared(&a.bundle)).collect();
    apps.iter()
        .zip(&declared)
        .filter(|(a, _)| !a.id.is_empty() && test_scope(&a.id))
        .map(|(a, d)| Seen {
            pid: a.pid as u32,
            id: a.id.clone(),
            held: held.get(&a.pid).copied().unwrap_or_default(),
            hidden: a.app.isHidden(),
            launched: a.app.isFinishedLaunching(),
            background: d.background,
            hosts_another: declared.iter().any(|other| other.host.as_deref() == Some(a.id.as_str())),
        })
        .collect()
}

/// For the log: what became of apps that are no longer among the ordinary ones.
fn followed(seen: &[Seen]) {
    let gone: Vec<(i32, String, Option<Instant>)> = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let mut gone = Vec::new();
        state.last.retain(|&pid, (id, asked)| {
            let here = seen.iter().any(|s| s.pid as i32 == pid);
            if !here {
                gone.push((pid, id.clone(), *asked));
            }
            here
        });
        for s in seen {
            state.last.entry(s.pid as i32).or_insert_with(|| (s.id.clone(), None));
        }
        gone
    });
    for (pid, id, asked) in gone {
        // SAFETY: signal 0 only asks whether the process exists.
        let running = unsafe { libc::kill(pid, 0) } == 0;
        match asked {
            Some(at) if !running => {
                log(&format!("{id} pid {pid}: it has quit, {:.1} s after being asked", at.elapsed().as_secs_f64()));
            }
            // It took itself out of the Dock: from now on it is a menu bar or background app.
            _ if running => log(&format!("{id} pid {pid}: no longer a Dock app, left running")),
            _ => log(&format!("{id} pid {pid}: it has quit")),
        }
    }
}

fn counts(h: &Held) -> String {
    format!(
        "shown {} other-desktop {} minimised {} hidden {} panels {} unsure {} leftover {}",
        h.shown, h.elsewhere, h.minimized, h.hidden, h.above, h.unsure, h.leftover
    )
}

/// Each app asked about: its pid, id and minimised windows (`None`: it did not say).
type Answer = (i32, String, Option<u32>);

fn ask(jobs: Vec<(i32, String)>) -> Vec<Answer> {
    jobs.into_iter().map(|(pid, id)| (pid, id, ax::minimized_windows(pid))).collect()
}

/// Back on the main thread with what the apps said.
fn answered(generation: u64, answers: Vec<Answer>) {
    let Some(excluded) = settings().flatten() else { return };
    if STATE.with(|state| state.borrow().generation) != generation {
        return;
    }
    for (pid, id, minimized) in answers {
        let outcome = judge(minimized);
        trace!("verify {id} pid {pid}: minimised {minimized:?} -> {outcome:?}");
        let ask = STATE.with(|state| state.borrow_mut().watch.settle(pid as u32, outcome));
        report(pid, &id);
        if ask {
            finish(pid, &id, &excluded, Trust::Full);
        }
    }
}

/// The last look right before acting (the windows, and the "Keep running" list, may have
/// changed since), then the quit.
fn finish(pid: i32, id: &str, excluded: &[String], trust: Trust) {
    let now = look();
    let empty = now
        .iter()
        .find(|s| s.pid as i32 == pid)
        .is_some_and(|s| s.held.windows() == 0 && s.held.above == 0 && (trust == Trust::Full || s.held.unsure == 0));
    if !(empty && !is_listed(excluded, id) && ask_to_quit(pid, id)) {
        trace!("not asked {id} pid {pid}: empty {empty}");
        STATE.with(|state| state.borrow_mut().watch.not_asked(pid as u32));
        report(pid, id);
        return;
    }
    STATE.with(|state| {
        if let Some(entry) = state.borrow_mut().last.get_mut(&pid) {
            entry.1 = Some(Instant::now());
        }
    });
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
