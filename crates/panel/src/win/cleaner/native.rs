//! What the Cleaner needs from Windows: the programs the registry lists, running a
//! program's own uninstaller, the Recycle Bin, and the folders it may look in. Nothing
//! here deletes by hand: removal is the program's own uninstaller, `IFileOperation`
//! (to the Recycle Bin, never permanent) or `SHEmptyRecycleBinW`.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use blankr_core::cleaner::{Policy, RemoveError, Remover, removal_arguments, split_command};
use blankr_ui::product;
use blankr_ui::win::wide;
use blankr_ui::win::windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use blankr_ui::win::windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use blankr_ui::win::windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_SAM_FLAGS,
    RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use blankr_ui::win::windows::Win32::System::Threading::WaitForSingleObject;
use blankr_ui::win::windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
    IShellItem, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHCreateItemFromParsingName, SHELLEXECUTEINFOW,
    SHERB_NOSOUND, SHEmptyRecycleBinW, SHQUERYRBINFO, SHQueryRecycleBinW, ShellExecuteExW,
};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use blankr_ui::win::windows::core::{PCWSTR, PWSTR, w};

/// A program the registry says is installed.
#[derive(Debug, Clone)]
pub struct Program {
    pub name: String,
    pub publisher: String,
    pub version: String,
    /// What the program's installer reported, in bytes. An estimate, not measured.
    pub size: Option<u64>,
    /// The command Windows runs to remove it.
    pub uninstall: String,
    /// Its install folder, if registered.
    pub location: String,
}

impl Program {
    /// The names its data folders may carry: its name and its install folder's name.
    pub fn names(&self) -> Vec<String> {
        let mut names = vec![self.name.clone()];
        let folder = Path::new(self.location.trim_end_matches(['\\', '/']))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty());
        names.extend(folder.filter(|n| !names.contains(n)));
        names
    }
}

fn read_string(key: HKEY, name: PCWSTR) -> Option<String> {
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let mut bytes = 0u32;
    // SAFETY: asking for the size of one value of an open key.
    let asked = unsafe { RegGetValueW(key, PCWSTR::null(), name, flags, None, None, Some(&mut bytes)) };
    if asked.is_err() || bytes < 2 {
        return None;
    }
    let mut buffer = vec![0u16; bytes as usize / 2 + 2];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: reading into a buffer of the size given.
    let read = unsafe {
        RegGetValueW(
            key,
            PCWSTR::null(),
            name,
            flags,
            None,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            Some(&mut size),
        )
    };
    if read.is_err() {
        return None;
    }
    let units = (size as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..units]);
    let text = text.trim_end_matches('\0').trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn read_number(key: HKEY, name: PCWSTR) -> Option<u32> {
    let (mut value, mut size) = (0u32, size_of::<u32>() as u32);
    // SAFETY: reading one number into a buffer of its size.
    let read = unsafe {
        RegGetValueW(
            key,
            PCWSTR::null(),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut value).cast::<c_void>()),
            Some(&mut size),
        )
    };
    read.is_ok().then_some(value)
}

/// The programs in the registry's Uninstall lists: machine-wide 64- and 32-bit, and this
/// user's. Updates, system components and entries with no way to uninstall are left out.
pub fn list_programs() -> Vec<Program> {
    let path = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall");
    let views: [(HKEY, REG_SAM_FLAGS); 4] = [
        (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_READ | KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, KEY_READ | KEY_WOW64_64KEY),
        (HKEY_CURRENT_USER, KEY_READ | KEY_WOW64_32KEY),
    ];
    let mut programs: Vec<Program> = Vec::new();
    for (hive, access) in views {
        let mut root = HKEY::default();
        // SAFETY: opening a key for reading; closed below.
        let opened = unsafe { RegOpenKeyExW(hive, path, None, access, &mut root) };
        if opened.is_err() {
            continue;
        }
        for index in 0.. {
            let mut name = [0u16; 256];
            let mut length = name.len() as u32;
            // SAFETY: the buffer and its length are valid for each other.
            let next = unsafe {
                RegEnumKeyExW(root, index, Some(PWSTR(name.as_mut_ptr())), &mut length, None, None, None, None)
            };
            if next.is_err() {
                break;
            }
            let mut entry = HKEY::default();
            // SAFETY: `name` was terminated by RegEnumKeyExW.
            let opened = unsafe { RegOpenKeyExW(root, PCWSTR(name.as_ptr()), None, access, &mut entry) };
            if opened.is_err() {
                continue;
            }
            if let Some(program) = read_program(entry)
                && !programs.iter().any(|p| p.name == program.name && p.version == program.version)
            {
                programs.push(program);
            }
            // SAFETY: a key opened above.
            let _ = unsafe { RegCloseKey(entry) };
        }
        // SAFETY: a key opened above.
        let _ = unsafe { RegCloseKey(root) };
    }
    programs
}

fn read_program(key: HKEY) -> Option<Program> {
    let name = read_string(key, w!("DisplayName"))?;
    let uninstall = read_string(key, w!("UninstallString"))?;
    // Windows updates, hidden components and parts of other programs.
    if read_number(key, w!("SystemComponent")) == Some(1)
        || read_string(key, w!("ParentKeyName")).is_some()
        || read_string(key, w!("ParentDisplayName")).is_some()
    {
        return None;
    }
    let publisher = read_string(key, w!("Publisher")).unwrap_or_default();
    let lower = name.to_lowercase();
    let part_of_windows = publisher.to_lowercase().starts_with("microsoft")
        && ["redistributable", "runtime", ".net", "windows ", "webview2", "visual c++"]
            .iter()
            .any(|k| lower.contains(k));
    if part_of_windows
        || lower.starts_with("update for ")
        || lower.starts_with("security update")
        || lower.starts_with("hotfix")
    {
        return None;
    }
    Some(Program {
        size: read_number(key, w!("EstimatedSize")).map(|kb| u64::from(kb) * 1024).filter(|b| *b > 0),
        version: read_string(key, w!("DisplayVersion")).unwrap_or_default(),
        location: read_string(key, w!("InstallLocation")).unwrap_or_default(),
        name,
        publisher,
        uninstall,
    })
}

/// Starts the program's own uninstaller the way Windows does for Settings, so the
/// uninstaller asks for any permission itself. Returns a handle to wait on, as a number.
pub fn start_uninstaller(command: &str) -> Result<isize, String> {
    let (program, arguments) = split_command(command).ok_or("This program has no usable uninstall command.")?;
    let arguments = removal_arguments(&program, &arguments);
    let (file, parameters) = (wide(&program), wide(&arguments));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: if arguments.is_empty() { PCWSTR::null() } else { PCWSTR(parameters.as_ptr()) },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| e.message())?;
    Ok(info.hProcess.0 as isize)
}

/// Waits for the process started by [`start_uninstaller`] (for at most `seconds`), then
/// lets go of it. Some uninstallers hand over to another process and end at once, so
/// "finished" does not always mean the program is gone.
pub fn wait_for(process: isize, seconds: u32) {
    if process == 0 {
        return;
    }
    let handle = HANDLE(process as *mut c_void);
    // SAFETY: a process handle returned by ShellExecuteExW, closed here once.
    unsafe {
        let _ = WaitForSingleObject(handle, seconds.saturating_mul(1000)) == WAIT_OBJECT_0;
        let _ = CloseHandle(handle);
    }
}

fn variable(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

pub fn roaming() -> Option<PathBuf> {
    variable("APPDATA")
}

pub fn local() -> Option<PathBuf> {
    variable("LOCALAPPDATA")
}

pub fn temp() -> Option<PathBuf> {
    Some(std::env::temp_dir()).filter(|p| p.is_absolute())
}

/// The gate for this user and this program.
pub fn policy() -> Option<Policy> {
    let mine = product();
    let own = [mine.folder, mine.name, mine.id, mine.companion.name, mine.companion.id];
    Policy::windows(&roaming()?, &local()?, temp().as_deref(), &own)
}

/// The size and number of items in the Recycle Bin, if Windows says.
pub fn recycle_bin() -> Option<(u64, u64)> {
    let mut info = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    // SAFETY: `info` is valid and sized as it says.
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }.ok()?;
    Some((info.i64Size.max(0) as u64, info.i64NumItems.max(0) as u64))
}

/// Empties the Recycle Bin for good. Windows shows its own confirmation too.
pub fn empty_recycle_bin() -> Result<(), String> {
    // SAFETY: no window and no particular drive: the whole bin.
    unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), SHERB_NOSOUND) }.map_err(|e| e.message())
}

/// Moves items to the Recycle Bin with `IFileOperation`. If Windows would delete
/// something for good instead (too big for the bin), it is not touched.
pub struct Recycler;

/// Holds COM open for the thread that makes it.
pub struct ComGuard(bool);

impl ComGuard {
    pub fn new() -> ComGuard {
        // SAFETY: initialising COM for this thread; undone in Drop if it worked.
        ComGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the call that worked in `new`.
            unsafe { CoUninitialize() };
        }
    }
}

/// The Windows error number inside an `HRESULT` that wraps one (`0x8007xxxx`).
fn win32_code(hresult: i32) -> Option<i32> {
    let code = hresult as u32;
    (code >> 16 == 0x8007).then_some((code & 0xFFFF) as i32)
}

fn failed(error: blankr_ui::win::windows::core::Error) -> RemoveError {
    RemoveError::with_errno(win32_code(error.code().0), error.message())
}

/// Why an item is still there after Windows said it moved it: asks for the item to be
/// opened with no sharing, which fails with "sharing violation" if something uses it, and
/// changes nothing. (Folders can't be asked this way.)
fn why_still_there(path: &Path) -> RemoveError {
    use std::os::windows::fs::OpenOptionsExt;
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        && let Err(e) = std::fs::OpenOptions::new().read(true).share_mode(0).open(path)
    {
        return RemoveError::with_errno(e.raw_os_error(), e.to_string());
    }
    RemoveError::new("Windows could not move it to the Recycle Bin (something may be using it).")
}

impl Remover for Recycler {
    fn trash(&self, path: &Path) -> Result<(), RemoveError> {
        let text = wide(&path.to_string_lossy());
        // SAFETY: COM is initialised on this thread by the caller's `ComGuard`; every
        // pointer passed lives for the call.
        unsafe {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(failed)?;
            operation
                .SetOperationFlags(
                    FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOFX_RECYCLEONDELETE,
                )
                .map_err(failed)?;
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(text.as_ptr()), None).map_err(failed)?;
            operation.DeleteItem(&item, None).map_err(failed)?;
            operation.PerformOperations().map_err(failed)?;
        }
        // Believe the disk, not the call.
        if std::fs::symlink_metadata(path).is_ok() {
            return Err(why_still_there(path));
        }
        Ok(())
    }
}
