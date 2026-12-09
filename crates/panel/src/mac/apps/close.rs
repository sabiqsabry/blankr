//! "Quit Apps on Close". One slow timer, which exists only while the setting is on, and
//! lives on after the panel is hidden. Each tick:
//!
//! 1. asks the window server for every window (one call) and counts, per app and including
//!    its helper processes, the ones a person could have opened (`blankr_core::apps::is_window`);
//! 2. `blankr_core::apps::CloseWatch` finds the apps that had a window and now have none on
//!    two checks in a row (hidden, menu bar, protected and "Keep running" apps are skipped);
//! 3. only for those, a short-lived thread asks the app itself through the Accessibility
//!    interface (`ax.rs`) and the app is asked to quit, politely, only if that agrees.
//!
//! Why both: the window server's list also holds invisible strips and helper windows for
//! every app, so it can say "a window exists" (windows on other desktops and displays,
//! minimised and full-screen ones included) but never "none do" with certainty. The
//! Accessibility answer cannot see other desktops, but it knows exactly which windows are
//! real. Together they are safe: an app is only asked when both see none. Without the
//! Accessibility permission nothing is quit and the page says so; granting it needs no
//! restart, because it is checked on every tick.

use std::cell::RefCell;

use blankr_core::apps::{Ax, CloseWatch, Outcome, Seen, Watching, is_listed, judge};
use blankr_ui::mac::{bundle_id, timer};
use blankr_ui::{PANEL_SUFFIX, product};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::NSTimer;

use super::{ax, read};
use crate::mac::system;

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
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        watch: CloseWatch::default(),
        timer: None,
        generation: 0,
        status: Watching::Off,
    });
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
            false
        } else {
            false
        }
    });
    trace!("apply on={on} started={start}");
    if on && start {
        if prompt {
            system::accessibility_trusted(true);
        }
        // The first look, so apps already open are known to have had windows.
        tick();
    }
}

/// What to show under the switch.
pub fn status() -> Watching {
    STATE.with(|state| state.borrow().status)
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

/// One check. `wait` (tests only) does the Accessibility part here instead of on a thread.
fn run(wait: bool) {
    let Some(excluded) = settings() else { return };
    let Some(excluded) = excluded else { return apply(false, false) };
    // Checked every time, so the permission works the moment it is granted.
    if !system::accessibility_trusted(false) {
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            state.watch.reset();
            state.status = Watching::NeedsPermission;
        });
        trace!("tick: no Accessibility permission, nothing is quit");
        return;
    }
    let apps = read::running();
    let windows = read::windows(&apps);
    let seen: Vec<Seen> = apps
        .iter()
        .filter(|a| !a.id.is_empty())
        .map(|a| {
            let w = windows.get(&a.pid).copied().unwrap_or_default();
            Seen {
                pid: a.pid as u32,
                id: a.id.clone(),
                windows: w.normal,
                status_item: w.status_item,
                hidden: a.app.isHidden(),
            }
        })
        .collect();
    let (check, generation) = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let check = state.watch.check(&seen, &excluded, &protected());
        state.status = Watching::Apps(state.watch.watching());
        (check, state.generation)
    });
    #[cfg(feature = "test-hooks")]
    for s in &seen {
        trace!("  {} pid {} windows {} status_item {} hidden {}", s.id, s.pid, s.windows, s.status_item, s.hidden);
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
        if outcome == Outcome::Quit && (is_listed(&excluded, &job.id) || has_window_now(job.pid)) {
            outcome = Outcome::Stay;
        }
        trace!("verify {} pid {}: ax {:?} -> {outcome:?}", job.id, job.pid, ax);
        if STATE.with(|state| state.borrow_mut().watch.settle(job.pid as u32, outcome)) {
            ask_to_quit(job.pid, &job.id);
        }
    }
}

fn has_window_now(pid: i32) -> bool {
    let apps = read::running();
    let windows = read::windows(&apps);
    windows.get(&pid).is_some_and(|w| w.normal > 0)
}

fn ask_to_quit(pid: i32, id: &str) {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else { return };
    // The number may have been reused since the check.
    if app.isTerminated() || app.bundleIdentifier().is_none_or(|b| !b.to_string().eq_ignore_ascii_case(id)) {
        return;
    }
    trace!("terminate {id} pid {pid}");
    // Politely, never forced: the app may ask about unsaved work, and may say no. It is not
    // asked again until a window of its own has been open and closed.
    app.terminate();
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
