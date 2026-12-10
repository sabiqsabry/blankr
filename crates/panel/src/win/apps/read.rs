//! Reading Windows for the App Manager: processes (ToolHelp), their memory
//! (`GetProcessMemoryInfo`, private working set) and which of them own a window.

use std::collections::HashMap;

use blankr_core::apps::{Proc, Root, group, is_essential};
use blankr_ui::win::windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WPARAM};
use blankr_ui::win::windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use blankr_ui::win::windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use blankr_ui::win::windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use blankr_ui::win::windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess,
};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, WM_CLOSE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use blankr_ui::win::windows::core::{BOOL, PWSTR};

use crate::win::permissions::{Blocked, access_denied};

/// A window smaller than this either way is a helper, not something to look at.
const SMALLEST: i32 = 32;

/// An app with everything it started.
pub struct App {
    /// The program file, in lowercase: the same program is one app.
    pub key: String,
    pub name: String,
    /// The program file, as Windows spells it.
    pub path: String,
    /// Every process of the app.
    pub pids: Vec<u32>,
    /// The windows the app shows, to ask politely to close.
    pub windows: Vec<isize>,
    pub memory: u64,
}

pub fn total_memory() -> u64 {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: a structure of the size it declares.
    unsafe { if GlobalMemoryStatusEx(&mut status).is_ok() { status.ullTotalPhys } else { 0 } }
}

pub(super) fn processes() -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    // SAFETY: a snapshot used only inside this block and closed at its end.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let length = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..length]);
            out.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    out
}

pub(super) fn open(
    pid: u32,
    rights: blankr_ui::win::windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS,
) -> Option<HANDLE> {
    // SAFETY: opening a process by number; failure is an ordinary answer.
    unsafe { OpenProcess(rights, false, pid).ok() }
}

fn image_path(pid: u32) -> Option<String> {
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    // SAFETY: the buffer is as large as the size given.
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut size) };
    // SAFETY: a handle opened above.
    unsafe {
        let _ = CloseHandle(process);
    }
    ok.ok()?;
    Some(String::from_utf16_lossy(&buffer[..size as usize]))
}

/// What the process holds for itself, in bytes: its private working set, which leaves out
/// memory shared with other programs. 0 when it can't be read.
fn private_memory(pid: u32) -> u64 {
    let Some(process) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return 0 };
    let mut counters =
        PROCESS_MEMORY_COUNTERS_EX2 { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32, ..Default::default() };
    // SAFETY: the structure is at least as large as the size declared in `cb`.
    let memory = unsafe {
        let ok = GetProcessMemoryInfo(
            process,
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX2).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        );
        if ok.is_ok() { counters.PrivateWorkingSetSize as u64 } else { 0 }
    };
    // SAFETY: a handle opened above.
    unsafe {
        let _ = CloseHandle(process);
    }
    memory
}

/// Visible windows that belong to the app itself, by owner process.
fn windows() -> HashMap<u32, Vec<isize>> {
    let mut found: HashMap<u32, Vec<isize>> = HashMap::new();
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the map passed below, alive for the whole enumeration.
        let found = unsafe { &mut *(lparam.0 as *mut HashMap<u32, Vec<isize>>) };
        // SAFETY: plain queries about a window handed out by Windows.
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || GetWindow(hwnd, GW_OWNER).is_ok() {
                return true.into();
            }
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if style & WS_EX_TOOLWINDOW.0 != 0 && style & WS_EX_APPWINDOW.0 == 0 {
                return true.into();
            }
            let mut area = RECT::default();
            if GetWindowRect(hwnd, &mut area).is_err()
                || area.right - area.left < SMALLEST
                || area.bottom - area.top < SMALLEST
            {
                return true.into();
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 {
                found.entry(pid).or_default().push(hwnd.0 as isize);
            }
        }
        true.into()
    }
    // SAFETY: the map outlives the call, which runs the callback only before it returns.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
    }
    found
}

fn pretty(file: &str) -> String {
    let stem = file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file);
    let mut chars = stem.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// The apps that have a window, with their processes and memory. Not listed: this program,
/// and the ones that keep Windows running.
pub fn snapshot() -> Vec<App> {
    let own = std::process::id();
    let all: Vec<(u32, u32, String)> = processes().into_iter().filter(|(pid, _, _)| *pid != own && *pid != 0).collect();
    let shown = windows();
    let mut roots = Vec::new();
    let mut info: HashMap<String, (String, String, Vec<isize>)> = HashMap::new();
    for (pid, _, file) in &all {
        let Some(windows) = shown.get(pid) else { continue };
        let Some(path) = image_path(*pid) else { continue };
        let key = path.to_lowercase();
        let entry = info.entry(key.clone()).or_insert_with(|| (path, file.to_lowercase(), Vec::new()));
        entry.2.extend(windows);
        roots.push(Root { pid: *pid, key, bundle: String::new() });
    }
    let mut procs: Vec<Proc> =
        all.iter().map(|(pid, ppid, _)| Proc { pid: *pid, ppid: *ppid, path: String::new(), memory: 0 }).collect();
    // Only what an app started needs reading.
    let mut owned = blankr_core::apps::owners(&procs, &roots).into_iter();
    for p in procs.iter_mut() {
        if owned.next().flatten().is_some() {
            p.memory = private_memory(p.pid);
        }
    }
    group(&procs, &roots)
        .into_iter()
        .filter_map(|family| {
            let (path, id, windows) = info.remove(&family.key)?;
            (!is_essential(&id)).then(|| {
                let name = pretty(&id);
                App { key: family.key, name, path, pids: family.pids, windows, memory: family.memory }
            })
        })
        .collect()
}

/// A normal quit: asks each window to close, so the app can ask about unsaved work.
/// Fails if Windows refused every window, which is what an app run as administrator does.
pub fn quit(app: &App) -> Result<(), Blocked> {
    let mut refused = 0;
    for &hwnd in &app.windows {
        // SAFETY: posting a message to a window that may be gone, which is harmless.
        let posted = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        if posted.is_err_and(|error| access_denied(&error)) {
            refused += 1;
        }
    }
    if refused > 0 && refused == app.windows.len() { Err(Blocked::QuitRefused) } else { Ok(()) }
}

/// Ends every process of the app at once. Fails if Windows allowed none of them to be ended.
pub fn force_quit(app: &App) -> Result<(), Blocked> {
    let own = std::process::id();
    let (mut tried, mut ended) = (0, 0);
    for &pid in app.pids.iter().filter(|&&pid| pid != own) {
        tried += 1;
        if let Some(process) = open(pid, PROCESS_TERMINATE) {
            // SAFETY: a handle opened above, closed right after.
            unsafe {
                if TerminateProcess(process, 1).is_ok() {
                    ended += 1;
                }
                let _ = CloseHandle(process);
            }
        }
    }
    if tried > 0 && ended == 0 { Err(Blocked::QuitRefused) } else { Ok(()) }
}
