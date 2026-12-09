//! Hearing about what happens outside the open panel, so it can close: a click anywhere
//! else (another program, the desktop, the taskbar, another tray icon or the hidden-icons
//! flyout) and another program coming to the front. The rules are in `crate::dismissal`.
//!
//! Only while the panel is open: Windows tells the hidden window about mouse buttons (raw
//! input, which only observes) and the foreground window changing (an out-of-process
//! accessibility event hook, which only observes). No hook runs inside other programs, and
//! nothing is delayed or recorded. Neither needs a permission.

use std::cell::Cell;

use blankr_ui::win::windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use blankr_ui::win::windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use blankr_ui::win::windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE,
    RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor, GetWindowThreadProcessId, RI_MOUSE_LEFT_BUTTON_DOWN,
    RI_MOUSE_MIDDLE_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_DOWN, WINEVENT_OUTOFCONTEXT, WindowFromPoint,
};
use blankr_ui::win::{after, cursor_position};

thread_local! {
    /// The foreground hook, while one is set (as a plain number).
    static FOREGROUND: Cell<isize> = const { Cell::new(0) };
}

/// Starts or stops hearing about mouse buttons and the foreground window, for the window `hub`.
pub fn watch(hub: HWND, on: bool) {
    let mouse = RAWINPUTDEVICE {
        // The generic desktop page's mouse.
        usUsagePage: 0x01,
        usUsage: 0x02,
        // INPUTSINK: also while other programs are in front.
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { hub } else { HWND::default() },
    };
    // SAFETY: one structure of the size passed.
    let result = unsafe { RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32) };
    if let Err(error) = result
        && on
    {
        eprintln!("{}: watching for clicks failed: {error}", blankr_ui::product().name);
    }
    watch_foreground(on);
}

fn watch_foreground(on: bool) {
    let held = FOREGROUND.with(Cell::get);
    if on && held == 0 {
        // SAFETY: an out-of-context hook: Windows calls `foreground_changed` on this
        // thread, from its message loop, and the hook is removed when the panel closes.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(foreground_changed),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if !hook.is_invalid() {
            FOREGROUND.with(|slot| slot.set(hook.0 as isize));
        }
    } else if !on && held != 0 {
        FOREGROUND.with(|slot| slot.set(0));
        // SAFETY: the handle SetWinEventHook returned, released once.
        unsafe {
            let _ = UnhookWinEvent(HWINEVENTHOOK(held as *mut _));
        }
    }
}

/// Another window came to the front.
unsafe extern "system" fn foreground_changed(
    _hook: HWINEVENTHOOK,
    _event: u32,
    window: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    let own = belongs_to_us(window);
    after(0.0, move || {
        super::with(|app| app.program_activated(own));
    });
}

/// Whether a window is one of this program's (the panel, its menus and dialogs, the
/// recorder's overlays).
fn belongs_to_us(window: HWND) -> bool {
    if window.is_invalid() {
        return false;
    }
    let mut process = 0u32;
    // SAFETY: queries about a window that may have gone; an out parameter of the size asked.
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut process));
        process == blankr_ui::win::windows::Win32::System::Threading::GetCurrentProcessId()
    }
}

/// Whether a `WM_INPUT` message is a mouse button going down.
fn pressed(lparam: LPARAM) -> bool {
    let mut input = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: a buffer of the size stated, for the handle the message carries.
    let read = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as *mut _),
            RID_INPUT,
            Some(std::ptr::from_mut(&mut input).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == u32::MAX || input.header.dwType != RIM_TYPEMOUSE.0 {
        return false;
    }
    // SAFETY: the header says the data is a mouse's.
    let buttons = u32::from(unsafe { input.data.mouse.Anonymous.Anonymous.usButtonFlags });
    buttons & (RI_MOUSE_LEFT_BUTTON_DOWN | RI_MOUSE_RIGHT_BUTTON_DOWN | RI_MOUSE_MIDDLE_BUTTON_DOWN) != 0
}

fn contains(area: RECT, point: POINT) -> bool {
    point.x >= area.left && point.x < area.right && point.y >= area.top && point.y < area.bottom
}

/// Whether this `WM_INPUT` is a click on something that is not this program's: another
/// program, the desktop, the taskbar, another tray icon. `own_icon` is where this
/// program's tray icon is; pressing it is left to the icon's own toggle.
pub fn clicked_elsewhere(lparam: LPARAM, own_icon: Option<RECT>) -> bool {
    if !pressed(lparam) {
        return false;
    }
    let at = cursor_position();
    if own_icon.is_some_and(|area| contains(area, at)) {
        return false;
    }
    // SAFETY: a query about whatever window is under a point.
    let under = unsafe { GetAncestor(WindowFromPoint(at), GA_ROOT) };
    !belongs_to_us(under)
}
