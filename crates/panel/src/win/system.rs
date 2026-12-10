//! Things the helper asks Windows for: starting with Windows, finding out what a program
//! is called, and opening the editor or Settings. Pasting is in `paste.rs`.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use blankr_ui::product;

use blankr_ui::win::windows::Win32::Foundation::{CloseHandle, HWND};
use blankr_ui::win::windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use blankr_ui::win::windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
    RegSetKeyValueW,
};
use blankr_ui::win::windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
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
