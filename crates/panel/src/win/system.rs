//! Things the helper asks Windows for: starting with Windows, pasting into other
//! programs, finding out what a program is called, and opening the editor or Settings.

use std::cell::Cell;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use blankr_ui::product;

use super::permissions::Blocked;
use blankr_ui::win::windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use blankr_ui::win::windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use blankr_ui::win::windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use blankr_ui::win::windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
    RegSetKeyValueW,
};
use blankr_ui::win::windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use blankr_ui::win::windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use blankr_ui::win::windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsWindow,
    SetForegroundWindow, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};
use blankr_ui::win::windows::core::{HSTRING, PCWSTR, PWSTR, w};
use blankr_ui::win::{beep, from_wide, shell_open, test_directory, wide};

// Programs

/// The full path of the program that owns a window.
pub fn program_of(window: HWND) -> Option<String> {
    // SAFETY: queries on a window and its process; the handle is closed again.
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        if process == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let named = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length);
        let _ = CloseHandle(handle);
        named.ok()?;
        Some(from_wide(&buffer[..length as usize]))
    }
}

/// "chrome.exe" from a full path.
pub fn file_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_owned()
}

/// The name a program gives itself, such as "Google Chrome".
pub fn description(path: &str) -> Option<String> {
    let path = HSTRING::from(path);
    // SAFETY: the version block is sized as reported and read within its bounds.
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, block.as_mut_ptr().cast()).ok()?;
        let mut value = std::ptr::null_mut();
        let mut length = 0;
        let found = VerQueryValueW(block.as_ptr().cast(), w!("\\VarFileInfo\\Translation"), &mut value, &mut length);
        if !found.as_bool() || length < 4 {
            return None;
        }
        let [language, code] = std::ptr::read_unaligned(value.cast::<[u16; 2]>());
        let key = HSTRING::from(format!("\\StringFileInfo\\{language:04x}{code:04x}\\FileDescription"));
        let found = VerQueryValueW(block.as_ptr().cast(), &key, &mut value, &mut length);
        if !found.as_bool() || length == 0 || value.is_null() {
            return None;
        }
        let text = std::slice::from_raw_parts(value.cast::<u16>(), length as usize);
        Some(from_wide(text).trim().to_owned()).filter(|t| !t.is_empty())
    }
}

// Starting with Windows

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
/// Where Task Manager and Settings record that a start-up program is switched off.
const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginState {
    Off,
    On,
    /// Switched off by the user in Windows' own start-up settings.
    NeedsApproval,
}

/// The program's name in the list of what starts at sign-in; each product has its own.
fn entry_name() -> HSTRING {
    let folder = product().folder;
    // A test copy never touches the installed program's entry.
    if test_directory().is_some() { HSTRING::from(format!("{folder} (test)")) } else { HSTRING::from(folder) }
}

fn has_value(key: PCWSTR) -> bool {
    // SAFETY: only asking whether the value exists.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key, &entry_name(), RRF_RT_REG_SZ, None, None, None).is_ok() }
}

fn switched_off_by_user() -> bool {
    let mut data = [0u8; 16];
    let mut size = data.len() as u32;
    // SAFETY: a buffer of the size given.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            APPROVED,
            &entry_name(),
            RRF_RT_REG_BINARY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    // An odd first byte means disabled.
    read.is_ok() && size > 0 && data[0] & 1 == 1
}

pub fn login_state() -> LoginState {
    if !has_value(RUN) {
        LoginState::Off
    } else if switched_off_by_user() {
        LoginState::NeedsApproval
    } else {
        LoginState::On
    }
}

pub fn set_open_at_login(open: bool) -> Result<(), String> {
    const CURRENT_USER: HKEY = HKEY_CURRENT_USER;
    if !open {
        if has_value(RUN) {
            // SAFETY: removing this program's own entry.
            let removed = unsafe { RegDeleteKeyValueW(CURRENT_USER, RUN, &entry_name()) };
            return removed.ok().map_err(|e| e.message());
        }
        return Ok(());
    }
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let command = wide(&format!("\"{}\" --login", program.display()));
    // SAFETY: a terminated string and its size in bytes.
    let set = unsafe {
        RegSetKeyValueW(
            CURRENT_USER,
            RUN,
            &entry_name(),
            REG_SZ.0,
            Some(command.as_ptr().cast()),
            (command.len() * 2) as u32,
        )
    };
    set.ok().map_err(|e| e.message())
}

pub fn open_microphone_settings() {
    shell_open("ms-settings:privacy-microphone");
}

pub fn open_startup_settings() {
    shell_open("ms-settings:startupapps");
}

// The program in front

thread_local! {
    static LAST: Cell<isize> = const { Cell::new(0) };
}

/// The taskbar and its flyouts, which come forward when the tray icon is used.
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
    )
}

fn remember(window: HWND) {
    if !window.is_invalid() && !is_taskbar(window) {
        // SAFETY: a query.
        let mut process = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        if process != std::process::id() {
            LAST.with(|l| l.set(window.0 as isize));
        }
    }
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
    remember(window);
}

/// Keeps track of the program you were using, so a paste can return to it.
pub fn follow_foreground() {
    // SAFETY: a callback delivered to this thread's message loop, kept for its life.
    unsafe {
        remember(GetForegroundWindow());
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

// Pasting

/// Windows doesn't let an ordinary program press keys in one run as administrator.
fn is_elevated(window: HWND) -> bool {
    // SAFETY: queries on the window's process; handles are closed again.
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process) else { return true };
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(handle, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(handle);
        if opened.is_err() {
            return true;
        }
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
        read.is_ok() && elevation.TokenIsElevated != 0
    }
}

/// The window a paste would go to. `Ok(None)`: there is none, so the text is only copied.
/// `Err`: there is one, but Windows would not let this program type into it.
pub fn paste_target() -> Result<Option<HWND>, Blocked> {
    let window = HWND(LAST.with(Cell::get) as *mut _);
    // SAFETY: a query.
    let alive = !window.is_invalid() && unsafe { IsWindow(Some(window)).as_bool() };
    match (alive, alive && is_elevated(window)) {
        (false, _) => Ok(None),
        (true, true) => Err(Blocked::PasteIntoAdministrator),
        (true, false) => Ok(Some(window)),
    }
}

pub fn bring_forward(window: HWND) {
    // SAFETY: allowed because this program is the one in front.
    unsafe {
        let _ = SetForegroundWindow(window);
    }
}

fn key(code: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: code, dwFlags: flags, ..Default::default() } },
    }
}

/// Presses Ctrl+V in whichever program has the keyboard.
pub fn paste() -> Result<(), Blocked> {
    let mut inputs = Vec::new();
    // Keys still held from choosing the entry would change what Ctrl+V means.
    for held in [VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN] {
        // SAFETY: a query.
        if unsafe { GetAsyncKeyState(i32::from(held.0)) } < 0 {
            inputs.push(key(held, KEYEVENTF_KEYUP));
        }
    }
    inputs.extend([
        key(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
        key(VK_V, KEYBD_EVENT_FLAGS(0)),
        key(VK_V, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ]);
    // SAFETY: well-formed keyboard input.
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    // Fewer than asked: Windows blocked them (a program with more rights is in front).
    if sent as usize == inputs.len() { Ok(()) } else { Err(Blocked::PasteRefused) }
}

// Opening things

/// Opens a file's folder in Explorer with the file selected.
pub fn reveal(path: &Path) {
    // Explorer reads its own command line, so the quotes are placed by hand. File names
    // can't contain them.
    let selected = format!("/select,\"{}\"", path.display());
    if let Err(error) = Command::new("explorer.exe").raw_arg(selected).spawn() {
        eprintln!("{}: opening the folder failed: {error}", product().name);
        beep();
    }
}

/// The editor is installed beside this helper.
pub fn open_editor() {
    let editor = std::env::current_exe().ok().map(|p| p.with_file_name("blankr.exe")).filter(|p| p.is_file());
    match editor {
        Some(path) => {
            if let Err(error) = Command::new(path).spawn() {
                eprintln!("{}: opening the editor failed: {error}", product().name);
                beep();
            }
        }
        None => beep(),
    }
}
