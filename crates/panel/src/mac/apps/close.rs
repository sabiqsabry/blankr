//! "Quit Apps on Close". One slow timer, which exists only while the setting is on. Each
//! tick asks the window server how many windows every ordinary app has (one call), and
//! `blankr_core::apps::CloseWatch` decides which apps lost their last window. Those are
//! asked to quit politely, so an app with unsaved work shows its own question.
//!
//! Why polling rather than watching: other programs' windows can only be observed with
//! Accessibility permission (`AXObserver`), which people are right to be wary of. The
//! window list needs none, and costs one call every 1.5 seconds, only while switched on.

use std::cell::RefCell;

use blankr_core::apps::{CloseWatch, Seen};
use blankr_ui::mac::{bundle_id, timer};
use blankr_ui::{PANEL_SUFFIX, product};
use objc2::rc::Retained;
use objc2_foundation::NSTimer;

use super::read;

/// Two checks in a row are needed, so this is also the pause before an app is asked.
const INTERVAL: f64 = 1.5;

#[derive(Default)]
struct State {
    watch: CloseWatch,
    timer: Option<Retained<NSTimer>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Starts or stops watching, to match the setting.
pub fn apply(on: bool) {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        if on && state.timer.is_none() {
            let t = timer(INTERVAL, true, tick);
            t.setTolerance(INTERVAL / 3.0);
            state.timer = Some(t);
        } else if !on {
            if let Some(t) = state.timer.take() {
                t.invalidate();
            }
            state.watch.reset();
        }
    });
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
    let Some(excluded) = super::super::with(|app| {
        let s = app.settings();
        s.quit_apps_on_close.then_some(s.keep_running)
    }) else {
        return;
    };
    let Some(excluded) = excluded else { return apply(false) };
    let apps = read::running();
    let windows = read::windows();
    let seen: Vec<Seen> = apps
        .iter()
        .filter(|a| !a.id.is_empty())
        .map(|a| {
            let w = windows.get(&a.pid).copied().unwrap_or_default();
            Seen { pid: a.pid as u32, id: a.id.clone(), windows: w.normal, status_item: w.status_item }
        })
        .collect();
    let quit = STATE.with(|state| state.borrow_mut().watch.check(&seen, &excluded, &protected()));
    for pid in quit {
        if let Some(app) = apps.iter().find(|a| a.pid as u32 == pid) {
            // Politely: the app may ask about unsaved work, and is not asked again.
            app.app.terminate();
        }
    }
}
