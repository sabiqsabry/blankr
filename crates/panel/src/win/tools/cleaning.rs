//! Cleaning Mode: keyboard (and, if asked, mouse and touchpad) hooks that throw input
//! away, behind a dimmed cover on every screen that also soaks up touches.
//!
//! The ways out, so nobody is ever stuck:
//! - it ends by itself after at most five minutes;
//! - holding both Shift keys ends it early, and a button does when the pointer is free;
//! - Ctrl+Alt+Delete and Win+L can't be blocked, and locking the screen ends it, as do
//!   sleeping and signing out;
//! - the hooks belong to this process, so Windows removes them if it quits or crashes,
//!   and a watchdog quits the process should it ever stop responding.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use blankr_core::theme::{ACCENT, Rgba, rgb};
use blankr_core::tools::cleaning::{Keys, Session, countdown};
use blankr_core::tools::{Choices, Id, Note, Tool};
use blankr_ui::product;
use blankr_ui::win::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, PROPERTYKEY, RECT, WPARAM};
use blankr_ui::win::windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use blankr_ui::win::windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use blankr_ui::win::windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::*;
use blankr_ui::win::windows::core::{BOOL, GUID};
use blankr_ui::win::{
    Align, Button, Canvas, Font, Surface, WindowSpec, after, create_window, destroy, dpi_scale, every, instance,
    invalidate, stop_timer, test_directory,
};

use super::super::permissions::Blocked;
use super::keep_awake::Awake;

const TICK: f64 = 0.1;
const LEFT_SHIFT: u32 = 0xA0;
const RIGHT_SHIFT: u32 = 0xA1;
/// Black enough to be easy on the eyes and good for spotting smudges.
const DIM: u8 = 238;
/// Turns off the swipes in from the screen's edges while a window covers it.
const NO_EDGE_SWIPES: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x32CE38B2_2C9A_41B1_9BC5_B3784394AA44), pid: 2 };

/// Bumped whenever cleaning ends, so the watchdog knows it did.
static GENERATION: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
    static STARTED: Instant = Instant::now();
}

fn now() -> f64 {
    STARTED.with(|s| s.elapsed().as_secs_f64())
}

struct Hook(HHOOK);

impl Drop for Hook {
    fn drop(&mut self) {
        // SAFETY: removing a hook this program installed.
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}

/// The dimmed cover on one screen.
struct Cover {
    window: HWND,
}

impl Drop for Cover {
    fn drop(&mut self) {
        destroy(self.window);
    }
}

struct Active {
    session: Session,
    /// Keys whose press was swallowed.
    keys: Keys,
    hooks: Vec<Hook>,
    covers: Vec<Cover>,
    tick: usize,
    /// What the covers show, so they are only redrawn when it changes.
    shown: (u32, u32),
    /// The screen stays on, so the indicator stays visible.
    _awake: Option<Awake>,
}

/// Ends Cleaning Mode, if it is on.
pub fn finish() {
    let Some(mut active) = ACTIVE.with(|a| a.borrow_mut().take()) else { return };
    // Input first: everything else can wait.
    active.hooks.clear();
    stop_timer(active.tick);
    GENERATION.fetch_add(1, Ordering::SeqCst);
    drop(active);
    after(0.0, || {
        super::super::with(|app| app.tools_changed());
    });
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: Windows passes this structure to a low-level keyboard hook.
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let swallow = ACTIVE.with(|active| {
            let Ok(mut active) = active.try_borrow_mut() else { return true };
            let Some(active) = active.as_mut() else { return false };
            // A key already held when cleaning began is allowed to be released, or other
            // programs would think it stuck down.
            if !down && !active.keys.contains(event.vkCode) {
                return false;
            }
            active.keys.set(event.vkCode, down);
            let held = active.keys.exactly(&[LEFT_SHIFT, RIGHT_SHIFT]);
            active.session.exit_keys(held, now());
            true
        });
        if swallow {
            return LRESULT(1);
        }
    }
    // SAFETY: passing the event on.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && ACTIVE.with(|a| a.try_borrow().map_or(true, |a| a.is_some())) {
        // Movement, buttons and wheels: the pointer stays where it is.
        return LRESULT(1);
    }
    // SAFETY: passing the event on.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn hooks(locks_pointer: bool) -> Option<Vec<Hook>> {
    // SAFETY: low-level hooks run on this thread's message loop.
    unsafe {
        let keys = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), Some(instance()), 0).ok()?;
        let mut all = vec![Hook(keys)];
        if locks_pointer {
            all.push(Hook(SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), Some(instance()), 0).ok()?));
        }
        Some(all)
    }
}

unsafe extern "system" fn monitor(_: HMONITOR, _: HDC, area: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the vector passed to EnumDisplayMonitors; `area` is valid.
    unsafe { (*(data.0 as *mut Vec<RECT>)).push(*area) };
    BOOL(1)
}

fn screens() -> Vec<RECT> {
    let mut found: Vec<RECT> = Vec::new();
    // SAFETY: the callback only appends to the vector during this call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(monitor), LPARAM(std::ptr::from_mut(&mut found) as isize));
    }
    found
}

/// The progress of the countdown and of the exit keys.
fn progress() -> (u32, f64, bool) {
    ACTIVE
        .with(|active| {
            let moment = now();
            active.try_borrow().ok().and_then(|a| {
                a.as_ref()
                    .map(|a| (a.session.remaining(moment), a.session.hold_progress(moment), a.session.locks_pointer))
            })
        })
        .unwrap_or((0, 0.0, false))
}

const BAR: f64 = 220.0;
/// The height of everything on a cover, from the title to the button.
const CONTENT: f64 = 292.0;

fn paint(canvas: &Canvas, scale: f64) {
    canvas.fill(canvas.bounds(), rgb(0x000000));
    let (remaining, held, locks_pointer) = progress();
    let white = rgb(0xFFFFFF);
    let grey = rgb(0x9A9A9A);
    let mut top = f64::from(canvas.height) / 2.0 - CONTENT / 2.0 * scale;
    let mut line = |text: &str, font: Font, color: Rgba, height: f64, gap: f64| {
        let area = RECT { left: 0, top: top as i32, right: canvas.width, bottom: (top + height * scale) as i32 };
        canvas.text(text, area, &font, color, Align::Center);
        top += (height + gap) * scale;
    };
    line("Cleaning Mode", Font::semibold(30.0 * scale), white, 40.0, 8.0);
    let off = if locks_pointer { "The keyboard, mouse and touchpad are off." } else { "The keyboard is off." };
    line(off, Font::ui(15.0 * scale), grey, 22.0, 20.0);
    line(&countdown(remaining), Font::mono(54.0 * scale), white, 66.0, 22.0);
    line("Hold both Shift keys for 3 seconds to finish", Font::ui(14.0 * scale), white, 20.0, 14.0);
    let width = (BAR * scale) as i32;
    let left = (canvas.width - width) / 2;
    let track = RECT { left, top: top as i32, right: left + width, bottom: (top + 4.0 * scale) as i32 };
    canvas.fill(track, rgb(0x333333));
    canvas.fill(RECT { right: left + (f64::from(width) * held) as i32, ..track }, ACCENT.dark);
}

fn cover(area: RECT, locks_pointer: bool) -> Cover {
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    let window = create_window(
        WindowSpec {
            class: "Blankr.Cleaning",
            title: &format!("{} Cleaning Mode", product().name),
            style: WS_POPUP | WS_CLIPCHILDREN,
            ex_style: WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            frame: area,
            parent: None,
        },
        Box::new(|_, message, _, _| match message {
            // Only Cleaning Mode ending removes a cover.
            WM_CLOSE => Some(LRESULT(0)),
            WM_ERASEBKGND => Some(LRESULT(1)),
            _ => None,
        }),
    );
    // SAFETY: settings of a window of this thread.
    unsafe {
        let _ = SetLayeredWindowAttributes(window, Default::default(), DIM, LWA_ALPHA);
        if let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(window) {
            let _ = store.SetValue(&NO_EDGE_SWIPES, &PROPVARIANT::from(true));
        }
    }
    let scale = dpi_scale(window);
    let page = Surface::new(window, move |canvas| paint(canvas, scale), |_, _, _, _| None);
    blankr_ui::win::move_window(page.hwnd, 0, 0, width, height);
    if !locks_pointer {
        let button = Button::new(page.hwnd, "Finish Cleaning Mode", move |canvas, state| {
            canvas.fill(canvas.bounds(), rgb(0x000000));
            let fill = if state.pressed {
                0x404040
            } else if state.hover {
                0x333333
            } else {
                0x262626
            };
            canvas.round(canvas.bounds(), 6.0 * scale, rgb(fill));
            let font = Font::semibold(14.0 * scale);
            canvas.text("Finish Cleaning", canvas.bounds(), &font, rgb(0xFFFFFF), Align::Center);
        });
        // Afterwards: finishing removes the window the click is still being handled in.
        let button = button.on_click(|| {
            after(0.0, finish);
        });
        let (w, h) = ((160.0 * scale) as i32, (34.0 * scale) as i32);
        let top = (f64::from(height) / 2.0 + (CONTENT / 2.0 - 34.0) * scale + 6.0 * scale) as i32;
        button.place((width - w) / 2, top, w, h);
    }
    // SAFETY: showing a window of this thread above everything else.
    unsafe {
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(window);
    }
    Cover { window }
}

fn covers(locks_pointer: bool) -> Vec<Cover> {
    screens().into_iter().map(|area| cover(area, locks_pointer)).collect()
}

/// Displays were added, removed or rearranged: cover them afresh.
pub fn screens_changed() {
    let locks = ACTIVE.with(|a| a.borrow().as_ref().map(|a| a.session.locks_pointer));
    let Some(locks) = locks else { return };
    let new = covers(locks);
    let old = ACTIVE.with(|a| a.borrow_mut().as_mut().map(|a| std::mem::replace(&mut a.covers, new)));
    drop(old);
}

/// What to do after looking at the clock.
enum Next {
    Finish,
    Redraw(Vec<HWND>),
    Nothing,
}

fn tick() {
    let next = ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let Some(active) = active.as_mut() else { return Next::Nothing };
        let moment = now();
        if active.session.finished(moment).is_some() {
            return Next::Finish;
        }
        let shown = (active.session.remaining(moment), (active.session.hold_progress(moment) * BAR) as u32);
        if std::mem::replace(&mut active.shown, shown) == shown {
            return Next::Nothing;
        }
        Next::Redraw(active.covers.iter().map(|c| c.window).collect())
    });
    match next {
        Next::Finish => finish(),
        Next::Redraw(windows) => {
            for window in windows {
                // The page is the cover's only child that needs repainting.
                // SAFETY: a query.
                if let Ok(page) = unsafe { GetWindow(window, GW_CHILD) } {
                    invalidate(page);
                }
            }
        }
        Next::Nothing => {}
    }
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

/// Lets tests press and release the exit keys without a real keyboard hook.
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
        let covers = covers(session.locks_pointer);
        // Automated tests run the whole thing except for taking the keyboard away.
        let hooks = if test_directory().is_some() {
            Vec::new()
        } else {
            hooks(session.locks_pointer).ok_or_else(|| Note::new(Blocked::KeyboardLock.why()))?
        };
        let seconds = session.remaining(now());
        let active = Active {
            session,
            keys: Keys::default(),
            hooks,
            covers,
            tick: every(TICK, tick),
            shown: (0, 0),
            _awake: Awake::display(&format!("{} Cleaning Mode", product().name)),
        };
        ACTIVE.with(|a| *a.borrow_mut() = Some(active));
        watchdog(seconds);
        Ok(())
    }

    fn stop(&self) {
        finish();
    }
}
