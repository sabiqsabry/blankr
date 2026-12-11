//! Pasting a history entry into the program the person was using.
//!
//! The entry is already on the clipboard when this starts. That program is brought to the
//! front, the panel leaves the screen, and Ctrl+V is pressed only once the program is seen
//! to be in front and the keys used to choose the entry have been let go. Windows puts the
//! cursor back where it was in a window that is activated again. Anything that stops the
//! key press leaves the entry on the clipboard and is reported to the caller.

use std::cell::Cell;

use blankr_ui::win::windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use blankr_ui::win::windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use blankr_ui::win::windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use blankr_ui::win::windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use blankr_ui::win::windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC,
    MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow,
    SW_RESTORE, SetForegroundWindow, ShowWindow, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};
use blankr_ui::win::{after, from_wide};

use super::permissions::Blocked;

/// How often to look whether the program is ready.
const STEP: f64 = 0.02;
/// How long to wait for it to come to the front.
const PATIENCE: u32 = 50;
/// How long to wait, on top of that, for the held keys to be let go.
const HELD_PATIENCE: u32 = 100;
/// Between the program being in front and the keys: it puts the cursor back first.
const SETTLE: f64 = 0.08;

/// Why a pick could only be copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteProblem {
    /// There is no other window to paste into.
    NoWindow,
    /// The program did not come back to the front.
    NoFocus,
    /// Windows' rights forbid it.
    Blocked(Blocked),
}

impl PasteProblem {
    /// What to tell the person, in plain words.
    pub fn explain(self) -> &'static str {
        match self {
            PasteProblem::NoWindow => {
                "Copied, but there was no window to paste into. Click where you want it and press Ctrl+V."
            }
            PasteProblem::NoFocus => {
                "Copied, but not pasted: Windows did not switch back to your program. Click there and press Ctrl+V."
            }
            PasteProblem::Blocked(blocked) => blocked.why(),
        }
    }
}

thread_local! {
    /// The last window of another program to be in front.
    static LAST: Cell<isize> = const { Cell::new(0) };
    /// Counts picks, so that only the latest one presses keys.
    static ATTEMPT: Cell<u64> = const { Cell::new(0) };
}

/// The taskbar and its flyouts, which come forward when the tray icon is used, and the
/// desktop, which has nowhere to paste.
fn is_taskbar(window: HWND) -> bool {
    let mut class = [0u16; 64];
    // SAFETY: a buffer of the length passed.
    let length = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
    matches!(
        from_wide(&class[..length]).as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "#32768"
            | "Progman"
            | "WorkerW"
    )
}

fn process_of(window: HWND) -> u32 {
    let mut process = 0;
    // SAFETY: a query with an out parameter.
    unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    process
}

fn keep(window: HWND) {
    if !window.is_invalid() && !is_taskbar(window) && process_of(window) != std::process::id() {
        LAST.with(|l| l.set(window.0 as isize));
    }
}

/// Notes which window is in front. Called as the panel opens, in case the event was missed.
pub fn remember() {
    // SAFETY: a query.
    keep(unsafe { GetForegroundWindow() });
}

unsafe extern "system" fn foreground_changed(
    _hook: HWINEVENTHOOK,
    _event: u32,
    window: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    keep(window);
}

/// Keeps track of the program you were using, so a paste can return to it.
pub fn follow_foreground() {
    remember();
    // SAFETY: a callback delivered to this thread's message loop, kept for its life.
    unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
    }
}

/// Whether a process runs as administrator; `None` if Windows will not say.
fn elevated(process: HANDLE) -> Option<bool> {
    // SAFETY: queries on a process handle; the token is closed again.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0;
        let read = GetTokenInformation(
            token,
            TokenElevation,
            Some(std::ptr::from_mut(&mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        );
        let _ = CloseHandle(token);
        read.ok().map(|()| elevation.TokenIsElevated != 0)
    }
}

/// Windows doesn't let an ordinary program press keys in one run as administrator, and
/// says nothing when it drops them, so this has to be asked first.
fn out_of_reach(window: HWND) -> bool {
    // SAFETY: a pseudo handle for this process.
    if elevated(unsafe { GetCurrentProcess() }) == Some(true) {
        return false;
    }
    // SAFETY: opening the window's process for a query; the handle is closed again.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_of(window)) else { return true };
        let theirs = elevated(handle);
        let _ = CloseHandle(handle);
        theirs.unwrap_or(true)
    }
}

/// The window a paste would go to.
pub fn target() -> Result<HWND, PasteProblem> {
    let window = HWND(LAST.with(Cell::get) as *mut _);
    // SAFETY: a query.
    if window.is_invalid() || !unsafe { IsWindow(Some(window)).as_bool() } {
        return Err(PasteProblem::NoWindow);
    }
    if out_of_reach(window) {
        return Err(PasteProblem::Blocked(Blocked::PasteIntoAdministrator));
    }
    Ok(window)
}

/// Gives `window` the front. Call while the panel is still the program in front, which is
/// what makes Windows allow it.
pub fn bring_forward(window: HWND) {
    // SAFETY: requests about a window that may have gone, which only fail.
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        let _ = SetForegroundWindow(window);
    }
}

/// Forgets a pick that has not pressed its keys yet.
pub fn cancel() {
    ATTEMPT.with(|a| a.set(a.get() + 1));
}

/// Presses Ctrl+V in `window` once it is ready. `failed` is told if it never was.
pub fn send(window: HWND, failed: fn(PasteProblem)) {
    cancel();
    wait(window.0 as isize, ATTEMPT.with(Cell::get), 0, failed);
}

/// In front: the window itself, or another of the same program (a dialog it owns).
fn in_front(window: HWND) -> bool {
    // SAFETY: a query.
    let front = unsafe { GetForegroundWindow() };
    front == window || (!front.is_invalid() && process_of(front) == process_of(window))
}

/// The keys that would change what Ctrl+V means, if they are down.
fn held() -> impl Iterator<Item = VIRTUAL_KEY> {
    [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].into_iter().filter(|k| {
        // SAFETY: a query.
        unsafe { GetAsyncKeyState(i32::from(k.0)) < 0 }
    })
}

fn wait(window: isize, attempt: u64, looked: u32, failed: fn(PasteProblem)) {
    after(STEP, move || {
        if attempt != ATTEMPT.with(Cell::get) {
            return;
        }
        let target = HWND(window as *mut _);
        let ready = in_front(target);
        if ready && (held().next().is_none() || looked >= HELD_PATIENCE) {
            after(SETTLE, move || {
                if attempt != ATTEMPT.with(Cell::get) {
                    return;
                }
                let target = HWND(window as *mut _);
                // Somebody may have switched in the meantime; the keys must not land elsewhere.
                if !in_front(target) {
                    return failed(PasteProblem::NoFocus);
                }
                if let Err(blocked) = press() {
                    failed(PasteProblem::Blocked(blocked));
                }
            });
        } else if !ready && looked >= PATIENCE {
            failed(PasteProblem::NoFocus);
        } else {
            wait(window, attempt, looked + 1, failed);
        }
    });
}

fn key(code: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    // Some programs (remote desktops, a few editors) look at the scan code.
    // SAFETY: a table lookup.
    let scan = unsafe { MapVirtualKeyW(u32::from(code.0), MAPVK_VK_TO_VSC) } as u16;
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: code, wScan: scan, dwFlags: flags, ..Default::default() } },
    }
}

/// Presses Ctrl+V in whichever program has the keyboard. The virtual key "V" is what
/// programs read for Ctrl+V on every keyboard layout.
fn press() -> Result<(), Blocked> {
    // Anything still held after all that waiting is released first.
    let mut inputs: Vec<INPUT> = held().map(|k| key(k, KEYEVENTF_KEYUP)).collect();
    inputs.extend([
        key(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
        key(VK_V, KEYBD_EVENT_FLAGS(0)),
        key(VK_V, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ]);
    // SAFETY: well-formed keyboard input.
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() { Ok(()) } else { Err(Blocked::PasteRefused) }
}
