//! The macOS Accessibility permission, in one place. Pasting, Cleaning Mode and Quit Apps
//! on Close all ask here and nowhere else.
//!
//! Facts this relies on:
//! * The permission is granted to a code identity, not to a name. macOS stores the
//!   program's designated requirement. For an ad-hoc build that is the hash of that exact
//!   build, so every update looks like a new app: the old entry stays listed and switched
//!   on in System Settings but no longer matches, and `AXIsProcessTrusted` stays false.
//!   Builds signed with the project's certificate keep one requirement (docs/signing.md).
//! * Granting takes effect at once, no restart; a stale entry never does.
//! * macOS's own question is raised at most once per identity (`request_once`).
//! * Switching a stale entry off and on does not always renew it. `repair`, behind the "Fix
//!   Permission" button, has `tccutil` forget this program's own entry and asks again.
//! * blankr.'s panel has the app's identifier, so the entry is the app's, "blankr.".
//! * `watch` polls only while somebody waits and the answer is "no", and checks again when
//!   the program becomes active, so coming back from System Settings is noticed.
//!
//! The rules themselves are in `blankr_core::permissions`, where they are tested.

use std::cell::RefCell;
use std::ffi::{CString, c_void};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use blankr_core::permissions::{Help, Memory, Status, Tracker, help, may_ask, reset_arguments};
use blankr_ui::mac::{Prefs, app_id, bundle_id, timer};
use blankr_ui::{PANEL_SUFFIX, product};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplicationDidBecomeActiveNotification, NSWorkspace, NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{
    NSDictionary, NSNotification, NSNotificationCenter, NSNumber, NSOperationQueue, NSString, NSTimer,
};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecCodeCopySelf(flags: u32, code: *mut *const c_void) -> i32;
    fn SecCodeCopyDesignatedRequirement(code: *const c_void, flags: u32, requirement: *mut *const c_void) -> i32;
    fn SecRequirementCopyString(requirement: *const c_void, flags: u32, text: *mut *const c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

/// How often to look while somebody is waiting.
const POLL: f64 = 1.5;
const ASKED: &str = "permissions.accessibility.asked";
const GRANTED: &str = "permissions.accessibility.granted";

/// The permission that lets this program press keys in, and read windows of, other apps.
pub struct Accessibility;

impl Accessibility {
    /// What macOS says now. Cheap; never shows anything.
    pub fn status() -> Status {
        // SAFETY: a query with no arguments.
        let status = if unsafe { AXIsProcessTrusted() } != 0 { Status::Granted } else { Status::NotGranted };
        note(status);
        status
    }

    /// Like `status`, but if it is missing, lets macOS show its own question, and only
    /// if that has not been done for this identity before. Use when a person has just
    /// asked for something that needs it; never for a background check.
    pub fn request_once() -> Status {
        let status = Self::status();
        if status == Status::Granted {
            return status;
        }
        let identity = identity();
        if may_ask(&memory(), &identity) {
            Prefs::shared().set_string(ASKED, &identity);
            log(&format!("asking macOS once for {identity}"));
            let key = NSString::from_str("AXTrustedCheckOptionPrompt");
            let value = NSNumber::new_bool(true);
            let options = NSDictionary::from_slices(&[&*key], &[&*value]);
            // SAFETY: NSDictionary is toll-free bridged with the CFDictionary expected here.
            unsafe { AXIsProcessTrustedWithOptions(Retained::as_ptr(&options).cast()) };
        }
        Self::status()
    }

    /// Calls `on_change` on the main thread whenever the answer changes, for as long as
    /// the returned guard lives. The timer runs only while the answer is "no".
    pub fn watch(on_change: impl Fn(Status) + 'static) -> Watch {
        let id = SHARED.with(|shared| {
            let mut shared = shared.borrow_mut();
            shared.next += 1;
            let id = shared.next;
            shared.listeners.push((id, Rc::new(on_change)));
            shared.tracker.add_watcher();
            id
        });
        hook_activation();
        recheck();
        Watch(id)
    }

    /// Looks again now and tells the watchers if it changed. Call when the panel opens.
    pub fn recheck() {
        recheck();
    }

    /// Opens System Settings at the Accessibility list.
    pub fn open_settings() {
        super::system::open_settings("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility");
    }

    /// The name of this program's row in that list.
    pub fn panel_name_in_settings() -> &'static str {
        product().panel_program
    }

    pub fn help() -> Help {
        help(&memory(), &identity())
    }

    /// Forgets this program's own entry in the Accessibility list, then asks again as on
    /// the first day. Only ever for a button the person pressed: it takes away a
    /// permission, if one matches after all, and nothing calls it by itself.
    pub fn repair() {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        if Self::status() == Status::Granted || RUNNING.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut ids = vec![bundle_id()];
        // The entry the panel had under its own identifier, up to 2.2.0.
        if product().login_helper.is_some() {
            ids.push(format!("{}{PANEL_SUFFIX}", app_id()));
        }
        std::thread::spawn(move || {
            for id in &ids {
                let Some(arguments) = reset_arguments(id) else {
                    log(&format!("not resetting \"{id}\": not an identifier of ours"));
                    continue;
                };
                match std::process::Command::new("/usr/bin/tccutil").args(arguments).output() {
                    Ok(o) if o.status.success() => log(&format!("removed the Accessibility entry of {id}")),
                    Ok(o) => log(&format!("tccutil for {id}: {}", String::from_utf8_lossy(&o.stderr).trim())),
                    Err(e) => log(&format!("tccutil could not be run: {e}")),
                }
            }
            DispatchQueue::main().exec_async(|| {
                // Forgotten here too, so that macOS's question is shown again.
                let prefs = Prefs::shared();
                prefs.set_string(ASKED, "");
                prefs.set_string(GRANTED, "");
                RUNNING.store(false, Ordering::SeqCst);
                Self::request_once();
                Self::open_settings();
                recheck();
            });
        });
    }

    /// The sentence that goes under any feature waiting for the permission, in plain
    /// English. `what` is the feature's need, such as "Cleaning Mode needs it to switch
    /// off the keyboard".
    pub fn explain(what: &str) -> String {
        let name = Self::panel_name_in_settings();
        match Self::help() {
            Help::Allow => format!(
                "{what} In Privacy settings, turn on \u{201C}{name}\u{201D}. If it is already on and this stays, press \
                 Fix Permission in the panel\u{2019}s settings."
            ),
            Help::Stale => format!(
                "{what} macOS is likely holding on to an older copy of \u{201C}{name}\u{201D}. Press Fix Permission in \
                 the panel\u{2019}s settings: it removes only {name}\u{2019}s own entry and asks again."
            ),
        }
    }
}

/// Keeps a `watch` alive. Dropping it stops the watching.
pub struct Watch(u64);

impl Drop for Watch {
    fn drop(&mut self) {
        SHARED.with(|shared| {
            let mut shared = shared.borrow_mut();
            let before = shared.listeners.len();
            shared.listeners.retain(|(id, _)| *id != self.0);
            if shared.listeners.len() != before {
                shared.tracker.remove_watcher();
            }
        });
        sync_timer();
    }
}

type Listener = Rc<dyn Fn(Status)>;

#[derive(Default)]
struct Shared {
    tracker: Tracker,
    listeners: Vec<(u64, Listener)>,
    next: u64,
    timer: Option<Retained<NSTimer>>,
    hooked: bool,
}

thread_local! {
    static SHARED: RefCell<Shared> = RefCell::new(Shared::default());
}

fn recheck() {
    let status = Accessibility::status();
    let (changed, listeners) = SHARED.with(|shared| {
        let mut shared = shared.borrow_mut();
        let changed = shared.tracker.observe(status);
        (changed, shared.listeners.iter().map(|(_, l)| l.clone()).collect::<Vec<_>>())
    });
    sync_timer();
    if changed {
        for listener in listeners {
            listener(status);
        }
    }
}

/// Starts or stops the timer to match whether anybody is waiting.
fn sync_timer() {
    SHARED.with(|shared| {
        let mut shared = shared.borrow_mut();
        match (shared.tracker.polling(), shared.timer.is_some()) {
            (true, false) => {
                let t = timer(POLL, true, recheck);
                t.setTolerance(POLL / 3.0);
                shared.timer = Some(t);
            }
            (false, true) => {
                if let Some(t) = shared.timer.take() {
                    t.invalidate();
                }
            }
            _ => {}
        }
    });
}

/// Checks again when this program or any other becomes the active one, which is what
/// happens when somebody comes back from System Settings.
fn hook_activation() {
    if SHARED.with(|shared| std::mem::replace(&mut shared.borrow_mut().hooked, true)) {
        return;
    }
    let observe = |center: &NSNotificationCenter, name: &NSString| {
        let block = RcBlock::new(|_: NonNull<NSNotification>| recheck());
        // SAFETY: delivered on the main queue; the observer lives as long as the program.
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &block,
            )
        };
        std::mem::forget(token);
    };
    // SAFETY: AppKit's notification names.
    unsafe {
        observe(&NSNotificationCenter::defaultCenter(), NSApplicationDidBecomeActiveNotification);
        observe(&NSWorkspace::sharedWorkspace().notificationCenter(), NSWorkspaceDidActivateApplicationNotification);
    }
}

fn memory() -> Memory {
    let prefs = Prefs::shared();
    let saved = |key| prefs.string(key).filter(|value| !value.is_empty());
    Memory { asked: saved(ASKED), granted: saved(GRANTED) }
}

/// Remembers the identity that was trusted, and writes one line to the system log
/// (`/usr/bin/log show --last 5m --predicate 'eventMessage CONTAINS "blankr permissions"'`;
/// zsh has a `log` of its own) whenever the answer first appears or changes.
fn note(status: Status) {
    static LAST: OnceLock<std::sync::Mutex<Option<Status>>> = OnceLock::new();
    let mut last = LAST.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if *last == Some(status) {
        return;
    }
    *last = Some(status);
    let identity = identity();
    if status == Status::Granted {
        let prefs = Prefs::shared();
        if prefs.string(GRANTED).as_deref() != Some(identity.as_str()) {
            prefs.set_string(GRANTED, &identity);
        }
    }
    log(&format!("Accessibility {status:?} for {} as {identity}", Accessibility::panel_name_in_settings()));
}

fn log(line: &str) {
    if let Ok(text) = CString::new(format!("blankr permissions: {line}")) {
        // SAFETY: a constant format with one string argument.
        unsafe { libc::syslog(libc::LOG_NOTICE, c"%s".as_ptr(), text.as_ptr()) };
    }
}

/// What macOS compares: this program's designated requirement. Read once.
fn identity() -> String {
    static IDENTITY: OnceLock<String> = OnceLock::new();
    IDENTITY.get_or_init(read_identity).clone()
}

fn read_identity() -> String {
    let mut code = std::ptr::null();
    let mut requirement = std::ptr::null();
    let mut text = std::ptr::null();
    // SAFETY: each call fills its out pointer on success (0); what was filled is released.
    unsafe {
        let ok = SecCodeCopySelf(0, &mut code) == 0
            && SecCodeCopyDesignatedRequirement(code, 0, &mut requirement) == 0
            && SecRequirementCopyString(requirement, 0, &mut text) == 0;
        let identity = if ok { (*text.cast::<NSString>()).to_string() } else { String::from("unknown") };
        for object in [text, requirement, code] {
            if !object.is_null() {
                CFRelease(object);
            }
        }
        identity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_its_own_code_identity() {
        // Linked programs carry an ad-hoc signature, whose requirement names a cdhash.
        let identity = identity();
        assert_ne!(identity, "unknown");
        assert!(identity.contains("cdhash") || identity.contains("identifier"), "{identity}");
    }
}
