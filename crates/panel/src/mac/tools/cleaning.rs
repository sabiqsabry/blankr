//! Cleaning Mode: an event tap that throws away keyboard (and, if asked, trackpad and
//! mouse) input behind a dimmed screen.
//!
//! The ways out, so nobody is ever stuck:
//! - it ends by itself after at most five minutes;
//! - holding both ⌘ keys ends it early, and a button does when the pointer is free;
//! - it ends if the screen locks or sleeps, the user switches account, or macOS
//!   disables the tap;
//! - the tap belongs to this process, so macOS removes it if the process quits or
//!   crashes, and a watchdog quits the process should it ever stop responding.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use blankr_core::permissions::Status;
use blankr_core::tools::cleaning::{Keys, Session, countdown};
use blankr_core::tools::{Choices, Fix, Id, Note, Tool};
use blankr_ui::mac::{Backdrop, IconButton, Style, after, font, label, mtm, ns, rect, timer};
use objc2::rc::Retained;
use objc2::{MainThreadOnly, msg_send};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSBackingStoreType, NSColor, NSEvent, NSFont,
    NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSScreen, NSTextAlignment, NSTextField,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType, CGMainDisplayID, CGShieldingWindowLevel, CGWarpMouseCursorPosition,
};
use objc2_foundation::{NSPoint, NSTimer};

use super::super::permissions::Accessibility;
use super::super::window::Panel;
use super::keep_awake::Assertion;
use crate::mac::pasteboard::quiet;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

const TICK: f64 = 0.1;
const KEYCODE: CGEventField = CGEventField::KeyboardEventKeycode;
/// The flag bits that say which ⌘ key is down.
const LEFT_COMMAND: u64 = 0x08;
const RIGHT_COMMAND: u64 = 0x10;
/// Shift, Control and Option.
const OTHER_MODIFIERS: u64 = 0x2_0000 | 0x4_0000 | 0x8_0000;

/// Bumped whenever cleaning ends, so the watchdog knows it did.
static GENERATION: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
    static STARTED: Instant = Instant::now();
}

fn now() -> f64 {
    STARTED.with(|s| s.elapsed().as_secs_f64())
}

struct Tap {
    port: CFRetained<CFMachPort>,
    source: CFRetained<CFRunLoopSource>,
}

impl Drop for Tap {
    fn drop(&mut self) {
        CGEvent::tap_enable(&self.port, false);
        if let Some(run_loop) = CFRunLoop::main() {
            // SAFETY: AppKit's run loop mode constant.
            run_loop.remove_source(Some(&self.source), unsafe { kCFRunLoopCommonModes });
        }
        self.port.invalidate();
    }
}

/// The dimmed cover on one screen.
struct Cover {
    window: Retained<Panel>,
    time: Retained<NSTextField>,
    bar: Retained<Backdrop>,
}

impl Drop for Cover {
    fn drop(&mut self) {
        self.window.orderOut(None);
    }
}

struct Active {
    session: Session,
    keys: Keys,
    tap: Option<Tap>,
    covers: Vec<Cover>,
    tick: Retained<NSTimer>,
    ticks: u32,
    /// The screen stays on, so the indicator stays visible.
    _awake: Option<Assertion>,
}

impl Drop for Active {
    fn drop(&mut self) {
        // Input first: everything else can wait.
        self.tap.take();
        self.tick.invalidate();
        GENERATION.fetch_add(1, Ordering::SeqCst);
    }
}

/// Ends Cleaning Mode, if it is on.
pub fn finish() {
    let Some(active) = ACTIVE.with(|a| a.borrow_mut().take()) else { return };
    drop(active);
    after(0.0, || {
        crate::mac::with(|app| app.tools_changed());
    });
}

fn is_pointer_input(kind: u32) -> bool {
    // Buttons, movement and drags; scrolling; tablets; and trackpad gestures.
    matches!(kind, 1..=7 | 18..=20 | 22..=27 | 29..=34 | 37 | 38)
}

/// True to throw the event away.
fn handle(kind: u32, event: &CGEvent) -> bool {
    // macOS switched the tap off (too slow, or by a security prompt): stop pretending.
    if kind >= 0xFFFF_FFFE {
        after(0.0, finish);
        return false;
    }
    ACTIVE.with(|active| {
        let Ok(mut active) = active.try_borrow_mut() else { return matches!(kind, 10..=12) };
        let Some(active) = active.as_mut() else { return false };
        let locks = active.session.locks_pointer;
        match kind {
            // Key down, key up, modifier change.
            10..=12 => {
                if kind != 12 {
                    let code = CGEvent::integer_value_field(Some(event), KEYCODE);
                    active.keys.set(code as u32, kind == 10);
                }
                let flags: CGEventFlags = CGEvent::flags(Some(event));
                let flags = flags.0;
                let held = flags & LEFT_COMMAND != 0
                    && flags & RIGHT_COMMAND != 0
                    && flags & OTHER_MODIFIERS == 0
                    && active.keys.is_empty();
                active.session.exit_keys(held, now());
                true
            }
            // Volume, brightness and media keys arrive as "system defined" events.
            14 => {
                let subtype = NSEvent::eventWithCGEvent(event).map(|e| e.subtype().0);
                subtype == Some(8) || (locks && subtype == Some(7))
            }
            _ if locks && is_pointer_input(kind) => {
                // The cursor still follows the finger, so it is held away from hot corners.
                if matches!(kind, 5..=7 | 27) {
                    let screen = CGDisplayBounds(CGMainDisplayID());
                    let park = NSPoint::new(
                        screen.origin.x + screen.size.width / 2.0,
                        screen.origin.y + screen.size.height * 0.85,
                    );
                    CGWarpMouseCursorPosition(park);
                }
                true
            }
            _ => false,
        }
    })
}

unsafe extern "C-unwind" fn tapped(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: macOS passes a valid event.
    let swallow = handle(kind.0, unsafe { event.as_ref() });
    if swallow { std::ptr::null_mut() } else { event.as_ptr() }
}

fn create_tap(locks_pointer: bool) -> Option<Tap> {
    // Keys, modifiers and the media keys; or every kind of event, filtered in `handle`.
    let mask: u64 = if locks_pointer { !0 } else { 1 << 10 | 1 << 11 | 1 << 12 | 1 << 14 };
    // The earliest point sees gestures and system shortcuts first.
    let port =
        [CGEventTapLocation::HIDEventTap, CGEventTapLocation::SessionEventTap].into_iter().find_map(|place| {
            // SAFETY: `tapped` matches the callback type and needs no user data.
            unsafe {
                CGEvent::tap_create(
                    place,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    mask,
                    Some(tapped),
                    std::ptr::null_mut(),
                )
            }
        })?;
    let source = CFMachPort::new_run_loop_source(None, Some(&port), 0)?;
    // SAFETY: AppKit's run loop mode constant.
    CFRunLoop::main()?.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    CGEvent::tap_enable(&port, true);
    Some(Tap { port, source })
}

const BAR: f64 = 220.0;

fn cover(screen: &NSScreen, locks_pointer: bool) -> Cover {
    let frame = screen.frame();
    // SAFETY: NSPanel's designated initializer.
    let window: Retained<Panel> = unsafe {
        msg_send![
            Panel::alloc(mtm()),
            initWithContentRect: frame,
            styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            backing: NSBackingStoreType::Buffered,
            defer: false,
        ]
    };
    // SAFETY: the window is released with this value.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setHidesOnDeactivate(false);
    window.setOpaque(false);
    // Nearly black: easy on the eyes and good for spotting smudges.
    window.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, 0.93)));
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    // SAFETY: AppKit's appearance name constant.
    window.setAppearance(NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref());

    let page = Backdrop::new(None, &[]);
    page.setFrame(rect(0.0, 0.0, frame.size.width, frame.size.height));
    // SAFETY: AppKit's weight constants.
    let (regular, medium, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightMedium, NSFontWeightSemibold) };
    let (white, grey) = (NSColor::whiteColor(), NSColor::secondaryLabelColor());
    let mut y = (frame.size.height / 2.0 - 150.0).round();
    let mut line = |text: &str, face: &NSFont, color: &NSColor, height: f64, gap: f64| {
        let field = label(text, face, color);
        field.setAlignment(NSTextAlignment::Center);
        field.setFrame(rect(0.0, y, frame.size.width, height));
        page.addSubview(&field);
        y += height + gap;
        field
    };
    line("Cleaning Mode", &font(30.0, semibold), &white, 38.0, 8.0);
    let off = if locks_pointer { "The keyboard, trackpad and mouse are off." } else { "The keyboard is off." };
    line(off, &font(15.0, regular), &grey, 20.0, 22.0);
    let digits = NSFont::monospacedDigitSystemFontOfSize_weight(54.0, medium);
    let time = line("", &digits, &white, 66.0, 22.0);
    line("Hold both \u{2318} keys for 3 seconds to finish", &font(14.0, regular), &white, 19.0, 14.0);

    let left = ((frame.size.width - BAR) / 2.0).round();
    let track = Backdrop::new(Some(NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, 0.15)), &[]);
    track.setFrame(rect(left, y, BAR, 4.0));
    page.addSubview(&track);
    let bar = Backdrop::new(Some(NSColor::controlAccentColor()), &[]);
    bar.setFrame(rect(left, y, 0.0, 4.0));
    page.addSubview(&bar);
    y += 32.0;

    if !locks_pointer {
        // Afterwards: finishing removes the window the click is still being handled in.
        let button = IconButton::new(Style::tool(1.0), "Finish Cleaning Mode", || {
            after(0.0, finish);
        });
        button.set_text("Finish Cleaning", &font(14.0, semibold), &white);
        button.set_active(true);
        button.setFrame(rect(((frame.size.width - 160.0) / 2.0).round(), y, 160.0, 34.0));
        page.addSubview(&button);
    }
    window.setContentView(Some(&page));

    if quiet() {
        // Tests look at the cover without disturbing whoever is using the computer.
        // All but one column off screen: enough for a screenshot, too little to notice.
        window.setFrameOrigin(NSPoint::new(frame.origin.x + frame.size.width - 1.0, frame.origin.y));
        window.orderBack(None);
    } else {
        window.setLevel(CGShieldingWindowLevel() as isize);
        window.orderFrontRegardless();
    }
    Cover { window, time, bar }
}

fn covers(locks_pointer: bool) -> Vec<Cover> {
    NSScreen::screens(mtm()).iter().map(|screen| cover(&screen, locks_pointer)).collect()
}

/// Displays were added, removed or rearranged: cover them afresh.
pub fn screens_changed() {
    let locks = ACTIVE.with(|a| a.borrow().as_ref().map(|a| a.session.locks_pointer));
    let Some(locks) = locks else { return };
    let new = covers(locks);
    let old = ACTIVE.with(|a| a.borrow_mut().as_mut().map(|a| std::mem::replace(&mut a.covers, new)));
    drop(old);
    update();
}

fn update() {
    ACTIVE.with(|active| {
        let Ok(active) = active.try_borrow() else { return };
        let Some(active) = active.as_ref() else { return };
        let moment = now();
        let left = ns(&countdown(active.session.remaining(moment)));
        let width = BAR * active.session.hold_progress(moment);
        for cover in &active.covers {
            cover.time.setStringValue(&left);
            let mut frame = cover.bar.frame();
            frame.size.width = width;
            cover.bar.setFrame(frame);
            cover.bar.setNeedsDisplay(true);
        }
    });
}

fn tick() {
    let (over, check) = ACTIVE.with(|active| match active.borrow_mut().as_mut() {
        Some(active) => {
            active.ticks += 1;
            (active.session.finished(now()).is_some(), active.tap.is_some() && active.ticks % 10 == 0)
        }
        None => (false, false),
    });
    // Without the permission, or with the keyboard protected, the tap is no use; and one
    // whose permission was withdrawn can stall all input.
    // SAFETY: a query.
    if over || (check && (Accessibility::status() != Status::Granted || unsafe { IsSecureEventInputEnabled() } != 0)) {
        return finish();
    }
    update();
}

/// Quits the program, releasing the keyboard, if cleaning outlives its time limit
/// because this thread stopped responding.
fn watchdog(seconds: u32) {
    let mine = GENERATION.load(Ordering::SeqCst);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(u64::from(seconds) + 15));
        if GENERATION.load(Ordering::SeqCst) == mine {
            std::process::exit(1);
        }
    });
}

/// Lets tests press and release the exit keys without a real keyboard tap.
#[cfg(feature = "test-hooks")]
pub fn test_exit_keys(held: bool) {
    ACTIVE.with(|active| {
        if let Some(active) = active.borrow_mut().as_mut() {
            active.session.exit_keys(held, now());
        }
    });
}

pub struct Cleaning;

impl Tool for Cleaning {
    fn id(&self) -> Id {
        Id::Cleaning
    }

    fn is_on(&self) -> bool {
        ACTIVE.with(|a| a.borrow().is_some())
    }

    fn start(&self, choices: &Choices) -> Result<(), Note> {
        if self.is_on() {
            return Ok(());
        }
        let session = Session::new(choices, now());
        let tap = if quiet() {
            // Tests run the whole thing except for taking anyone's keyboard away.
            None
        } else {
            let permission = || Note {
                text: Accessibility::explain(
                    "Cleaning Mode needs the Accessibility permission to switch off the keyboard.",
                ) + " Then try again.",
                fix: Some(Fix::Accessibility),
            };
            if Accessibility::request_once() != Status::Granted {
                return Err(permission());
            }
            // SAFETY: a query.
            if unsafe { IsSecureEventInputEnabled() } != 0 {
                return Err(Note::new(
                    "A password field or another app is protecting the keyboard, so it can't be switched off \
                     right now. Close it and try again.",
                ));
            }
            Some(create_tap(session.locks_pointer).ok_or_else(permission)?)
        };
        let seconds = session.remaining(now());
        let ticking = timer(TICK, true, tick);
        let active = Active {
            session,
            keys: Keys::default(),
            tap,
            covers: covers(session.locks_pointer),
            tick: ticking,
            ticks: 0,
            _awake: Assertion::display(&format!("{} Cleaning Mode", blankr_ui::product().name)),
        };
        ACTIVE.with(|a| *a.borrow_mut() = Some(active));
        watchdog(seconds);
        update();
        Ok(())
    }

    fn stop(&self) {
        finish();
    }
}
