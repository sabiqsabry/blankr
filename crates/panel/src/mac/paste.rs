//! Pasting a history entry into the app the person was using.
//!
//! The entry is already on the clipboard when this starts. The panel leaves the screen,
//! the app gets the keyboard back, and ⌘V is pressed only once that app is seen to be in
//! front and the keys used to choose the entry have been let go. Anything that stops the
//! key press leaves the entry on the clipboard and is reported to the caller.
//!
//! The app's own focus (which field the cursor is in) is never touched: the panel does not
//! activate this program, so the app finds its window and field as it left them.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;

use blankr_core::permissions::Status;
use blankr_ui::mac::{after, mtm};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::sel;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace,
};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation};
use objc2_foundation::NSObjectProtocol;

use super::permissions::Accessibility;

/// How often to look whether the app is ready.
const STEP: f64 = 0.02;
/// How long to wait for the app to come to the front.
const PATIENCE: u32 = 75;
/// How long to wait, on top of that, for ⌘, ⌥, ⇧ and ⌃ to be let go.
const HELD_PATIENCE: u32 = 150;
/// Between the app being in front and the keys: its window takes the keyboard back.
const SETTLE: f64 = 0.08;
/// Between ⌘V going down and coming up.
const PRESS: f64 = 0.03;
/// The V key on a US keyboard, used if the layout cannot be read.
const ANSI_V: u16 = 9;
/// The left ⌘ key.
const COMMAND_KEY: u16 = 55;

/// Whether macOS lets this program press keys in other apps. `ask` also shows macOS's own
/// question, which it does only the first time.
pub fn allowed(ask: bool) -> bool {
    // A test can pretend the permission is missing without touching the real records.
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("BLANKR_TEST_NO_ACCESSIBILITY").is_some() {
        return false;
    }
    let status = if ask { Accessibility::request_once() } else { Accessibility::status() };
    status == Status::Granted
}

/// Why nothing was pasted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The app did not come back to the front.
    NoFocus(String),
    /// macOS would not make the key press.
    NoKeys,
}

thread_local! {
    /// The last app other than this one to be in front.
    static LAST: RefCell<Option<Retained<NSRunningApplication>>> = const { RefCell::new(None) };
    /// Counts picks, so that only the latest one presses keys.
    static ATTEMPT: Cell<u64> = const { Cell::new(0) };
}

fn own_pid() -> i32 {
    NSRunningApplication::currentApplication().processIdentifier()
}

/// An app a person can be typing in: not this one, not a background service, still running.
fn usable(app: &NSRunningApplication) -> bool {
    app.processIdentifier() != own_pid()
        && app.activationPolicy() != NSApplicationActivationPolicy::Prohibited
        && !app.isTerminated()
}

fn front() -> Option<Retained<NSRunningApplication>> {
    NSWorkspace::sharedWorkspace().frontmostApplication()
}

/// Notes which app is in front. Called when the panel opens and when apps change.
pub fn remember() {
    if let Some(app) = front().filter(|app| usable(app)) {
        LAST.with(|last| *last.borrow_mut() = Some(app));
    }
}

/// The app a paste should go to: the one in front or, if this program itself is in front
/// (after a file chooser or an alert), the one before it.
pub fn target() -> Option<Retained<NSRunningApplication>> {
    front().filter(|app| usable(app)).or_else(|| LAST.with(|last| last.borrow().clone()).filter(|app| usable(app)))
}

/// Forgets a pick that has not pressed its keys yet.
pub fn cancel() {
    ATTEMPT.with(|a| a.set(a.get() + 1));
}

/// Brings `app` back and presses ⌘V in it. Call once the panel is off the screen.
pub fn send(app: Retained<NSRunningApplication>, done: impl FnOnce(Result<(), Failure>) + 'static) {
    cancel();
    let attempt = ATTEMPT.with(Cell::get);
    if front().is_none_or(|f| f.processIdentifier() != app.processIdentifier()) {
        activate(&app);
    }
    wait(app, attempt, 0, Box::new(done));
}

type Done = Box<dyn FnOnce(Result<(), Failure>)>;

fn wait(app: Retained<NSRunningApplication>, attempt: u64, looked: u32, done: Done) {
    after(STEP, move || {
        if attempt != ATTEMPT.with(Cell::get) {
            return;
        }
        let ready = in_front(&app);
        let held = held();
        if ready && (!held || looked >= HELD_PATIENCE) {
            after(SETTLE, move || press(app, attempt, done));
        } else if !ready && looked >= PATIENCE {
            done(Err(Failure::NoFocus(name(&app))));
        } else {
            wait(app, attempt, looked + 1, done);
        }
    });
}

fn in_front(app: &NSRunningApplication) -> bool {
    front().is_some_and(|f| f.processIdentifier() == app.processIdentifier())
}

fn held() -> bool {
    let flags = CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState);
    flags.intersects(
        CGEventFlags::MaskCommand | CGEventFlags::MaskAlternate | CGEventFlags::MaskShift | CGEventFlags::MaskControl,
    )
}

fn name(app: &NSRunningApplication) -> String {
    app.localizedName().map_or_else(|| "your app".to_owned(), |n| n.to_string())
}

/// Asks for `app` to be the active one. Only needed if this program became active itself.
fn activate(app: &NSRunningApplication) {
    let own = NSApplication::sharedApplication(mtm());
    // macOS 14 and later hand activation over rather than letting it be taken.
    if own.respondsToSelector(sel!(yieldActivationToApplication:)) {
        // SAFETY: the method exists, as just checked, and takes a running application.
        let () = unsafe { msg_send![&*own, yieldActivationToApplication: app] };
    }
    app.activateWithOptions(NSApplicationActivationOptions::empty());
}

fn press(app: Retained<NSRunningApplication>, attempt: u64, done: Done) {
    if attempt != ATTEMPT.with(Cell::get) {
        return;
    }
    // Somebody may have switched in the meantime; the keys must not land elsewhere.
    if !in_front(&app) {
        return done(Err(Failure::NoFocus(name(&app))));
    }
    // A test never presses keys in anything but its own target apps.
    #[cfg(feature = "test-hooks")]
    if !test_may_press(&app) {
        return done(Err(Failure::NoFocus(name(&app))));
    }
    let key = layout::v_key();
    let event = |key: u16, down: bool, flags: CGEventFlags| {
        let event = CGEvent::new_keyboard_event(None, key, down);
        CGEvent::set_flags(event.as_deref(), flags);
        event
    };
    let command = CGEventFlags::MaskCommand;
    // ⌘ is pressed and let go as a key of its own. A V that merely claims ⌘ is down leaves
    // macOS believing so afterwards.
    let (Some(command_down), Some(down), Some(up), Some(command_up)) = (
        event(COMMAND_KEY, true, command),
        event(key, true, command),
        event(key, false, command),
        event(COMMAND_KEY, false, CGEventFlags(0)),
    ) else {
        return done(Err(Failure::NoKeys));
    };
    CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&command_down));
    CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&down));
    after(PRESS, move || {
        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&up));
        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&command_up));
        done(Ok(()));
    });
    #[cfg(feature = "test-hooks")]
    eprintln!("paste: pressed key {key} with Command in {}", name(&app));
}

/// With `BLANKR_TEST_PASTE_ONLY`, only apps whose id starts with it; a copy that is being
/// tested quietly (on a clipboard of its own) presses nothing at all.
#[cfg(feature = "test-hooks")]
fn test_may_press(app: &NSRunningApplication) -> bool {
    match std::env::var("BLANKR_TEST_PASTE_ONLY") {
        Ok(only) => app.bundleIdentifier().is_some_and(|id| id.to_string().starts_with(&only)),
        Err(_) => !super::pasteboard::quiet(),
    }
}

/// Which key types "v" while ⌘ is held. It is not the same on every keyboard layout
/// (Dvorak puts it where "." is), and apps read ⌘V by the letter, not by the key.
mod layout {
    use super::*;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        static kTISPropertyUnicodeKeyLayoutData: *const c_void;
        fn TISCopyCurrentKeyboardLayoutInputSource() -> *const c_void;
        fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *const c_void;
        fn TISGetInputSourceProperty(source: *const c_void, key: *const c_void) -> *const c_void;
        fn LMGetKbdType() -> u8;
        fn UCKeyTranslate(
            layout: *const u8,
            key: u16,
            action: u16,
            modifiers: u32,
            keyboard: u32,
            options: u32,
            dead_keys: *mut u32,
            capacity: usize,
            length: *mut usize,
            text: *mut u16,
        ) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
        fn CFRelease(object: *const c_void);
    }

    /// `cmdKey`, shifted down as UCKeyTranslate wants it.
    const COMMAND: u32 = 0x100 >> 8;

    pub fn v_key() -> u16 {
        // SAFETY: both functions return an owned input source or null. The current layout
        // first; one that cannot type Latin letters (Russian, Greek) is followed by the
        // ASCII layout macOS uses for shortcuts then.
        let sources = unsafe {
            [TISCopyCurrentKeyboardLayoutInputSource(), TISCopyCurrentASCIICapableKeyboardLayoutInputSource()]
        };
        let found = sources.iter().find_map(|&source| key_in(source));
        for source in sources.into_iter().filter(|s| !s.is_null()) {
            // SAFETY: owned by this function, released once.
            unsafe { CFRelease(source) };
        }
        found.unwrap_or(ANSI_V)
    }

    fn key_in(source: *const c_void) -> Option<u16> {
        if source.is_null() {
            return None;
        }
        // SAFETY: the property is a CFData owned by the source, or null.
        let data = unsafe { TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) };
        if data.is_null() {
            return None;
        }
        // SAFETY: the bytes live as long as the source and are a UCKeyboardLayout.
        let (layout, keyboard) = unsafe { (CFDataGetBytePtr(data), u32::from(LMGetKbdType())) };
        // The usual key first, so that nothing changes for most layouts.
        std::iter::once(ANSI_V).chain(0..128).find(|&key| {
            let (mut dead, mut length, mut text) = (0u32, 0usize, [0u16; 4]);
            // SAFETY: the layout just read, and out parameters of the stated size.
            let status = unsafe {
                UCKeyTranslate(
                    layout,
                    key,
                    0,
                    COMMAND,
                    keyboard,
                    1,
                    &mut dead,
                    text.len(),
                    &mut length,
                    text.as_mut_ptr(),
                )
            };
            status == 0 && length == 1 && text[0] == u16::from(b'v')
        })
    }
}
