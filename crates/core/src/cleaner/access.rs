//! Why something could not be removed or read, in classes a person can act on, and the
//! plain-English words for each.
//!
//! The classes are decided here, from the system's error number and what the disk says
//! about the item, with no platform code. The panel only reports what the system said.
//! Nothing here tries to get around a protection: macOS privacy protection and System
//! Integrity Protection are named, explained and respected.

use std::fs;
use std::io;
use std::path::Path;

/// Which system the error numbers come from. (The same number means different things.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) { Os::Windows } else { Os::Mac }
    }
}

/// Why an item is still there (or could not be looked into).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// macOS keeps it private (EPERM in a privacy-protected place). Needs Full Disk Access.
    Privacy,
    /// Belongs to another user or to the administrator, or sits in a folder only an
    /// administrator can change. Needs the administrator's password.
    NeedsAdmin,
    /// Protected by System Integrity Protection or by a "restricted" or "locked" flag.
    /// It cannot be removed from here, and nothing tries.
    SystemProtected,
    /// Open in a program, or the program is still running.
    InUse,
    /// A flag its owner set (`uchg` and the like) stops it being moved. The owner may
    /// clear it, so this is not "protected by macOS": see `unlock_and_clean` in `flow.rs`.
    Locked,
    /// macOS "App Management" privacy protection: only an app that was allowed it in
    /// System Settings may change or remove another developer's app. Even the administrator
    /// is refused.
    AppManagement,
    /// It was no longer there. That counts as done.
    Gone,
    /// Read-only (a read-only drive, or the read-only attribute on Windows).
    ReadOnly,
    /// The Cleaner's own rules keep it (a protected folder, its own data...).
    Kept(String),
    /// Anything else, with what the system said.
    Other(String),
}

/// What can be done about a reason, when something can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fix {
    FullDiskAccess,
    Password,
    /// System Settings > Privacy & Security > App Management.
    AppManagement,
    /// Clear the lock the owner set, for one item at a time, after a confirmation.
    Unlock,
}

impl Fix {
    /// The System Settings address that opens the page for this fix, where there is one.
    pub fn settings_url(self) -> Option<&'static str> {
        match self {
            Fix::FullDiskAccess => Some("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"),
            Fix::AppManagement => Some("x-apple.systempreferences:com.apple.preference.security?Privacy_AppBundles"),
            Fix::Password | Fix::Unlock => None,
        }
    }
}

impl Reason {
    /// A short key that is saved to disk. (Messages are not saved.)
    pub fn key(&self) -> &'static str {
        match self {
            Reason::Privacy => "privacy",
            Reason::NeedsAdmin => "admin",
            Reason::SystemProtected => "system",
            Reason::InUse => "inuse",
            Reason::Locked => "locked",
            Reason::AppManagement => "appmgmt",
            Reason::Gone => "gone",
            Reason::ReadOnly => "readonly",
            Reason::Kept(_) => "kept",
            Reason::Other(_) => "other",
        }
    }

    pub fn from_key(key: &str) -> Option<Reason> {
        Some(match key {
            "privacy" => Reason::Privacy,
            "admin" => Reason::NeedsAdmin,
            "system" => Reason::SystemProtected,
            "inuse" => Reason::InUse,
            "locked" => Reason::Locked,
            "appmgmt" => Reason::AppManagement,
            "readonly" => Reason::ReadOnly,
            "other" => Reason::Other("It could not be removed.".to_owned()),
            "kept" => Reason::Kept("It could not be removed the last time it was tried.".to_owned()),
            _ => return None,
        })
    }

    /// Only these are worth trying again later.
    pub fn retryable(&self) -> bool {
        !matches!(self, Reason::SystemProtected | Reason::Gone | Reason::Kept(_))
    }

    /// The thing the user can do to make it work, where there is one on this system.
    pub fn fix(&self, os: Os) -> Option<Fix> {
        match (self, os) {
            (Reason::Privacy, Os::Mac) => Some(Fix::FullDiskAccess),
            (Reason::NeedsAdmin, Os::Mac) => Some(Fix::Password),
            (Reason::AppManagement, Os::Mac) => Some(Fix::AppManagement),
            (Reason::Locked, Os::Mac) => Some(Fix::Unlock),
            _ => None,
        }
    }

    /// One plain sentence for the line under the item.
    pub fn text(&self, os: Os) -> String {
        match (self, os) {
            (Reason::Privacy, _) => "macOS keeps it private. It needs Full Disk Access.".to_owned(),
            (Reason::NeedsAdmin, Os::Mac) => {
                "It belongs to another user or the administrator. It needs your password.".to_owned()
            }
            (Reason::NeedsAdmin, Os::Windows) => {
                "Windows needs administrator rights for it. Use the program's own uninstaller, or run as administrator."
                    .to_owned()
            }
            (Reason::SystemProtected, Os::Mac) => {
                "macOS protects it. It can't be removed from here.".to_owned()
            }
            (Reason::SystemProtected, Os::Windows) => {
                "Windows protects it, or a program is using it. It can't be removed from here.".to_owned()
            }
            (Reason::InUse, _) => "It is in use. Quit the app that uses it, then try again.".to_owned(),
            (Reason::Locked, _) => {
                "It is locked (a flag its owner set). You can unlock it and remove it, one item at a time.".to_owned()
            }
            (Reason::AppManagement, _) => {
                "macOS only lets apps you allow change other apps, even with your password. Turn on App Management for this program in System Settings, then try again."
                    .to_owned()
            }
            (Reason::Gone, _) => "It was already gone.".to_owned(),
            (Reason::ReadOnly, Os::Mac) => "It is on a read-only disk.".to_owned(),
            (Reason::ReadOnly, Os::Windows) => "It is marked read-only.".to_owned(),
            (Reason::Kept(text), _) => text.clone(),
            (Reason::Other(message), _) => {
                let message = message.trim();
                if message.is_empty() { "It could not be removed.".to_owned() } else { message.to_owned() }
            }
        }
    }
}

// Error numbers.
const ENOENT: i32 = 2;
const EPERM: i32 = 1;
const EACCES: i32 = 13;
const EBUSY: i32 = 16;
const EROFS: i32 = 30;
const ETXTBSY: i32 = 26;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PATH_NOT_FOUND: i32 = 3;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_WRITE_PROTECT: i32 = 19;
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_LOCK_VIOLATION: i32 = 33;

/// macOS file flags that mean "do not remove": user immutable, system immutable and
/// restricted (the flag System Integrity Protection puts on what it guards).
pub const UF_IMMUTABLE: u32 = 0x0000_0002;
pub const SF_IMMUTABLE: u32 = 0x0002_0000;
pub const SF_RESTRICTED: u32 = 0x0008_0000;
/// Append-only and "may not be unlinked or renamed": the user's flags and the system's.
pub const UF_APPEND: u32 = 0x0000_0004;
pub const UF_NOUNLINK: u32 = 0x0000_0010;
pub const SF_APPEND: u32 = 0x0004_0000;
pub const SF_NOUNLINK: u32 = 0x0010_0000;

/// What is known about a failure.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// The system's error number (`errno`, or the Windows error), if it gave one.
    pub errno: Option<i32>,
    /// macOS `st_flags` of the item, 0 if unknown.
    pub flags: u32,
    /// The item is owned by someone else (another user, or root).
    pub other_owner: bool,
    /// The read-only attribute (Windows).
    pub read_only: bool,
    /// What the system said, for the "other" case.
    pub message: String,
    /// The item carries `com.apple.macl`: another app's data that macOS keeps private.
    pub macl: bool,
    /// An access control list stands on the item or its folder.
    pub acl: bool,
    /// macOS itself refuses a look or a change here (`EPERM` from asking, with no flag).
    pub private: bool,
    /// Ownership or file permissions are in the way (`EACCES` from asking).
    pub blocked: bool,
    /// This program has Full Disk Access.
    pub full_access: bool,
}

/// Flags only the system sets (and `UF_NOUNLINK`, which `chflags` has no name for), and that
/// not even the administrator may clear with SIP on.
pub fn is_os_protected(flags: u32) -> bool {
    flags & (SF_IMMUTABLE | SF_RESTRICTED | SF_APPEND | SF_NOUNLINK | UF_NOUNLINK) != 0
}

/// Flags the item's owner set, and may clear.
pub fn is_user_locked(flags: u32) -> bool {
    flags & (UF_IMMUTABLE | UF_APPEND) != 0
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().trim_end_matches(['/', '\\']).to_lowercase()
}

/// Folders inside `~/Library` that macOS keeps behind its privacy protection.
const PRIVATE_IN_LIBRARY: &[&str] = &[
    "containers",
    "group containers",
    "safari",
    "mail",
    "messages",
    "calendars",
    "cookies",
    "suggestions",
    "identityservices",
    "homekit",
    "metadata/corespotlight",
    "application support/addressbook",
    "application support/callhistorydb",
    "application support/callhistorytransactions",
    "application support/knowledge",
    "application support/com.apple.tcc",
];

/// Whether the path is in a place macOS protects with its privacy system (TCC).
pub fn is_privacy_protected(path: &Path, home: &Path) -> bool {
    let (path, library) = (lower(path), format!("{}/library/", lower(home)));
    let Some(rest) = path.strip_prefix(&library) else { return false };
    PRIVATE_IN_LIBRARY.iter().any(|p| rest == *p || rest.strip_prefix(*p).is_some_and(|r| r.starts_with('/')))
}

/// Whether the path is an application in an applications folder. Changing another app's
/// bundle needs "App Management" or Full Disk Access.
pub fn is_app_bundle(path: &Path, home: &Path) -> bool {
    let (text, home) = (lower(path), lower(home));
    text.ends_with(".app") && (text.starts_with("/applications/") || text.starts_with(&format!("{home}/applications/")))
}

/// Places System Integrity Protection guards (by name; the disk's flags are checked too).
pub fn is_sip_path(path: &Path) -> bool {
    let text = lower(path);
    let under = |p: &str| text == p || text.strip_prefix(p).is_some_and(|r| r.starts_with('/'));
    ["/system", "/bin", "/sbin", "/usr", "/library/apple", "/private/etc", "/private/var/db"].iter().any(|p| under(p))
        && !under("/usr/local")
}

fn looks_like_permission(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("permission") || m.contains("not permitted") || m.contains("access is denied")
}

/// Decides which class a failure belongs to. Pure: everything it needs is in the
/// arguments, so it can be tested with made-up facts.
pub fn classify(os: Os, path: &Path, home: &Path, facts: &Facts) -> Reason {
    let message = facts.message.trim().to_owned();
    match os {
        Os::Mac => {
            if is_os_protected(facts.flags) || (facts.errno.is_some() && is_sip_path(path)) {
                return Reason::SystemProtected;
            }
            if is_user_locked(facts.flags) {
                return Reason::Locked;
            }
            let errno = match facts.errno {
                Some(e) => Some(e),
                // Cocoa reports "no permission" without a number.
                None if looks_like_permission(&message) => Some(EPERM),
                None => None,
            };
            let admin = facts.other_owner || facts.blocked;
            match errno {
                Some(ENOENT) => Reason::Gone,
                Some(EBUSY | ETXTBSY) => Reason::InUse,
                Some(EROFS) => Reason::ReadOnly,
                Some(EPERM | EACCES) => {
                    // What macOS itself refuses, no password changes. With Full Disk Access
                    // already on, nothing does.
                    let refused = if facts.full_access { Reason::SystemProtected } else { Reason::Privacy };
                    let bundle = is_app_bundle(path, home);
                    if admin && !facts.private {
                        Reason::NeedsAdmin
                    } else if bundle && errno == Some(EPERM) {
                        Reason::AppManagement
                    } else if facts.private || errno == Some(EPERM) || is_privacy_protected(path, home) || facts.macl {
                        refused
                    } else {
                        Reason::Other(message)
                    }
                }
                _ if admin => Reason::NeedsAdmin,
                _ => Reason::Other(message),
            }
        }
        Os::Windows => match facts.errno {
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Reason::Gone,
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) => Reason::InUse,
            Some(ERROR_WRITE_PROTECT) => Reason::ReadOnly,
            Some(ERROR_ACCESS_DENIED) => {
                if facts.read_only {
                    Reason::ReadOnly
                } else {
                    Reason::NeedsAdmin
                }
            }
            _ if looks_like_permission(&message) => Reason::NeedsAdmin,
            _ => Reason::Other(message),
        },
    }
}

/// Looks at the disk for the facts [`classify`] needs. Read-only, and does not follow links.
pub fn facts_for(path: &Path, errno: Option<i32>, message: &str, uid: Option<u32>) -> Facts {
    let mut facts = Facts { errno, message: message.to_owned(), ..Facts::default() };
    if let Ok(meta) = fs::symlink_metadata(path) {
        facts.flags = flags_of(&meta);
        facts.read_only = meta.permissions().readonly();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            facts.other_owner = uid.is_some_and(|u| meta.uid() != u);
        }
    }
    let _ = uid;
    facts.macl = has_macl(path);
    facts
}

/// Whether the item has the `com.apple.macl` attribute: data an app made, which macOS keeps
/// from other apps (even the owner's) unless the user allows it. Read-only. `false` where the
/// system has no such thing.
#[cfg(target_os = "macos")]
pub fn has_macl(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn getxattr(
            path: *const std::ffi::c_char,
            name: *const std::ffi::c_char,
            value: *mut u8,
            size: usize,
            position: u32,
            options: i32,
        ) -> isize;
    }
    const XATTR_NOFOLLOW: i32 = 1;
    let (Ok(path), Ok(name)) = (CString::new(path.as_os_str().as_bytes()), CString::new("com.apple.macl")) else {
        return false;
    };
    // SAFETY: both strings are terminated and outlive the call; a null buffer of size 0 only
    // asks how long the value is.
    unsafe { getxattr(path.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0, 0, XATTR_NOFOLLOW) >= 0 }
}

#[cfg(not(target_os = "macos"))]
pub fn has_macl(_path: &Path) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn flags_of(meta: &fs::Metadata) -> u32 {
    use std::os::macos::fs::MetadataExt;
    meta.st_flags()
}

#[cfg(not(target_os = "macos"))]
fn flags_of(_meta: &fs::Metadata) -> u32 {
    0
}

/// The macOS flags of an item, 0 where there is no such thing.
pub fn protection_flags(path: &Path) -> u32 {
    fs::symlink_metadata(path).map(|m| flags_of(&m)).unwrap_or(0)
}

/// Clears the flags an item's owner set on it (`uchg`, `uappnd`), and only those:
/// the system's flags are never touched. Only for an item the user owns and has confirmed.
#[cfg(target_os = "macos")]
pub fn clear_user_lock(path: &Path) -> Result<(), String> {
    let output = std::process::Command::new("/usr/bin/chflags")
        // (`chflags` takes no `--`; the path is a full path, so it cannot look like an option.)
        .arg("nouchg,nouappnd")
        .arg(path)
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()) }
}

#[cfg(not(target_os = "macos"))]
pub fn clear_user_lock(_path: &Path) -> Result<(), String> {
    Err("Unlocking is only possible on a Mac.".to_owned())
}

/// The error number inside an `io::Error`, if it has one.
pub fn errno_of(error: &io::Error) -> Option<i32> {
    error.raw_os_error()
}

// Full Disk Access

/// Whether this program may look into the places macOS keeps private.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Granted,
    Denied,
    /// None of the test folders exist, so nothing can be said.
    Unknown,
}

/// What the probe needs: to try to list a folder. Faked in tests.
pub trait DirReader {
    fn list(&self, dir: &Path) -> io::Result<()>;
}

/// The real thing: reads the folder's names and nothing else.
pub struct DiskReader;

impl DirReader for DiskReader {
    fn list(&self, dir: &Path) -> io::Result<()> {
        fs::read_dir(dir).map(|_| ())
    }
}

/// Folders that macOS refuses without Full Disk Access, silently (no question is put to
/// the user), and that do not hold what people keep. Desktop, Documents, Downloads,
/// Photos and the like are never used: reading them can make macOS ask.
pub fn probe_folders(home: &Path) -> Vec<std::path::PathBuf> {
    ["Library/Safari", "Library/Mail", "Library/Messages", "Library/Suggestions"].iter().map(|p| home.join(p)).collect()
}

/// Tries each test folder in turn: the first that exists decides.
pub fn full_disk_access(home: &Path, reader: &dyn DirReader) -> Access {
    for folder in probe_folders(home) {
        match reader.list(&folder) {
            Ok(()) => return Access::Granted,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Access::Denied,
            Err(_) => {}
        }
    }
    Access::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;

    const HOME: &str = "/Users/t";

    fn mac(path: &str, facts: Facts) -> Reason {
        classify(Os::Mac, Path::new(path), Path::new(HOME), &facts)
    }

    fn errno(e: i32) -> Facts {
        Facts { errno: Some(e), message: "boom".into(), ..Facts::default() }
    }

    #[test]
    fn privacy_protected_places_with_eperm() {
        for path in [
            "/Users/t/Library/Containers/com.foo.Bar",
            "/Users/t/Library/Group Containers/ABCDE12345.com.foo.Bar",
            "/Users/t/Library/Safari/History.db",
            "/Users/t/Library/Mail",
            "/Users/t/Library/Application Support/Knowledge",
            "/Users/t/LIBRARY/CONTAINERS/com.foo.Bar",
        ] {
            assert_eq!(mac(path, errno(EPERM)), Reason::Privacy, "{path}");
        }
    }

    #[test]
    fn app_bundles_need_app_management() {
        assert_eq!(mac("/Applications/Foo.app", errno(EPERM)), Reason::AppManagement);
        assert_eq!(mac("/Users/t/Applications/Foo.app", errno(EPERM)), Reason::AppManagement);
        assert_eq!(Reason::AppManagement.fix(Os::Mac), Some(Fix::AppManagement));
        assert!(Fix::AppManagement.settings_url().unwrap().ends_with("Privacy_AppBundles"));
        assert!(Fix::FullDiskAccess.settings_url().unwrap().ends_with("Privacy_AllFiles"));
        assert!(Fix::Password.settings_url().is_none());
        // Another owner's app is for the password first; the refusal that follows is
        // reclassified after the password step.
        let theirs = Facts { other_owner: true, ..errno(EPERM) };
        assert_eq!(mac("/Applications/Foo.app", theirs), Reason::NeedsAdmin);
    }

    #[test]
    fn another_apps_private_data_is_privacy_even_when_it_is_yours() {
        // `com.apple.macl` marks data macOS keeps from other apps; EPERM even for the owner.
        let marked = Facts { macl: true, ..errno(EPERM) };
        assert_eq!(mac("/Users/t/Library/Application Support/discord", marked), Reason::Privacy);
        // macOS refusing the user's own item is never an administrator matter.
        let private = Facts { private: true, ..errno(EACCES) };
        assert_eq!(mac("/Users/t/Library/Caches/CloudKit", private.clone()), Reason::Privacy);
        let granted = Facts { full_access: true, ..private };
        assert_eq!(mac("/Users/t/Library/Caches/CloudKit", granted), Reason::SystemProtected);
        assert_eq!(mac("/Users/t/Library/Caches/x", errno(EPERM)), Reason::Privacy);
    }

    #[test]
    fn locks_the_owner_set_can_be_cleared_and_the_systems_cannot() {
        for flags in [UF_IMMUTABLE, UF_APPEND] {
            let facts = Facts { flags, ..errno(EPERM) };
            assert_eq!(mac("/Users/t/Library/Caches/com.foo.Bar", facts), Reason::Locked, "{flags:#x}");
            assert!(is_user_locked(flags) && !is_os_protected(flags));
        }
        for flags in [SF_IMMUTABLE, SF_RESTRICTED, SF_APPEND, SF_NOUNLINK, UF_NOUNLINK, SF_NOUNLINK | UF_IMMUTABLE] {
            let facts = Facts { flags, ..errno(EPERM) };
            assert_eq!(mac("/Users/t/Library/Caches/com.foo.Bar", facts), Reason::SystemProtected, "{flags:#x}");
        }
        assert_eq!(Reason::Locked.fix(Os::Mac), Some(Fix::Unlock));
        assert!(Reason::Locked.retryable() && Reason::from_key("locked") == Some(Reason::Locked));
        assert_eq!(Reason::from_key("appmgmt"), Some(Reason::AppManagement));
    }

    #[test]
    fn only_ownership_or_permissions_need_the_password() {
        let blocked = Facts { blocked: true, ..errno(EACCES) };
        assert_eq!(mac("/Users/t/Library/Caches/com.foo.Bar", blocked), Reason::NeedsAdmin);
        assert!(matches!(mac("/Users/t/Library/Caches/com.foo.Bar", errno(EACCES)), Reason::Other(_)));
        let owned = Facts { other_owner: true, ..errno(EPERM) };
        assert_eq!(mac("/Users/t/Library/Containers/x", owned.clone()), Reason::NeedsAdmin);
        assert_eq!(mac("/Library/Application Support/Foo", owned), Reason::NeedsAdmin);
        let no_number = Facts { other_owner: true, message: "oops".into(), ..Facts::default() };
        assert_eq!(mac("/Library/Caches/Foo", no_number), Reason::NeedsAdmin);
    }

    #[test]
    fn locked_items_are_never_something_to_fix() {
        for flags in [SF_IMMUTABLE, SF_RESTRICTED, SF_RESTRICTED | 0x20, SF_NOUNLINK] {
            let facts = Facts { flags, ..errno(EPERM) };
            assert_eq!(mac("/Users/t/Library/Caches/com.foo.Bar", facts), Reason::SystemProtected);
        }
        assert_eq!(mac("/System/Library/Foo", errno(EPERM)), Reason::SystemProtected);
        assert_eq!(mac("/usr/bin/thing", errno(EACCES)), Reason::SystemProtected);
        assert_eq!(mac("/usr/local/foo", Facts { blocked: true, ..errno(EACCES) }), Reason::NeedsAdmin);
        assert!(Reason::SystemProtected.fix(Os::Mac).is_none() && !Reason::SystemProtected.retryable());
    }

    #[test]
    fn busy_gone_and_read_only() {
        assert_eq!(mac("/Users/t/Library/Caches/x", errno(EBUSY)), Reason::InUse);
        assert_eq!(mac("/Users/t/Library/Caches/x", errno(ETXTBSY)), Reason::InUse);
        assert_eq!(mac("/Users/t/Library/Caches/x", errno(ENOENT)), Reason::Gone);
        assert_eq!(mac("/Users/t/Library/Caches/x", errno(EROFS)), Reason::ReadOnly);
    }

    #[test]
    fn cocoa_words_without_a_number() {
        let words = |m: &str| Facts { message: m.into(), ..Facts::default() };
        let m = "You don\u{2019}t have permission to access it.";
        assert_eq!(mac("/Users/t/Library/Containers/com.foo", words(m)), Reason::Privacy);
        assert_eq!(mac("/Users/t/Library/Caches/com.foo", words(m)), Reason::Privacy);
        let theirs = Facts { other_owner: true, ..words("Operation not permitted") };
        assert_eq!(mac("/Users/t/Library/Caches/com.foo", theirs), Reason::NeedsAdmin);
    }

    #[test]
    fn anything_else_keeps_the_message() {
        let facts = Facts { message: " Disk exploded ".into(), ..errno(5) };
        assert_eq!(mac("/Users/t/Library/Caches/x", facts), Reason::Other("Disk exploded".into()));
    }

    #[test]
    fn windows_codes() {
        let win = |facts: Facts| classify(Os::Windows, Path::new("C:/x"), Path::new("C:/Users/t"), &facts);
        assert_eq!(win(errno(ERROR_ACCESS_DENIED)), Reason::NeedsAdmin);
        assert_eq!(win(Facts { read_only: true, ..errno(ERROR_ACCESS_DENIED) }), Reason::ReadOnly);
        assert_eq!(win(errno(ERROR_SHARING_VIOLATION)), Reason::InUse);
        assert_eq!(win(errno(ERROR_LOCK_VIOLATION)), Reason::InUse);
        assert_eq!(win(errno(ERROR_FILE_NOT_FOUND)), Reason::Gone);
        assert_eq!(win(errno(ERROR_PATH_NOT_FOUND)), Reason::Gone);
        assert_eq!(win(errno(ERROR_WRITE_PROTECT)), Reason::ReadOnly);
        assert_eq!(win(errno(1117)), Reason::Other("boom".into()));
        // The same number means something else on a Mac.
        assert_eq!(mac("/Users/t/Library/Caches/x", errno(ERROR_ACCESS_DENIED)), Reason::Other("boom".into()));
    }

    #[test]
    fn every_reason_has_words_and_a_stable_key() {
        let all = [
            Reason::Privacy,
            Reason::NeedsAdmin,
            Reason::SystemProtected,
            Reason::InUse,
            Reason::Locked,
            Reason::AppManagement,
            Reason::Gone,
            Reason::ReadOnly,
            Reason::Kept("kept".into()),
            Reason::Other("".into()),
        ];
        for reason in all {
            for os in [Os::Mac, Os::Windows] {
                assert!(!reason.text(os).is_empty());
            }
            if let Some(back) = Reason::from_key(reason.key()) {
                assert_eq!(back.key(), reason.key());
            }
        }
        assert!(Reason::from_key("gone").is_none() && Reason::from_key("kept").is_some());
        assert!(Reason::Privacy.text(Os::Mac).contains("Full Disk Access"));
        assert!(Reason::NeedsAdmin.text(Os::Mac).contains("password"));
        assert!(Reason::SystemProtected.text(Os::Mac).contains("can't be removed"));
        assert!(Reason::NeedsAdmin.text(Os::Windows).contains("administrator"));
    }

    #[test]
    fn fixes_depend_on_the_system() {
        assert_eq!(Reason::Privacy.fix(Os::Mac), Some(Fix::FullDiskAccess));
        assert_eq!(Reason::NeedsAdmin.fix(Os::Mac), Some(Fix::Password));
        assert_eq!(Reason::NeedsAdmin.fix(Os::Windows), None);
        assert_eq!(Reason::InUse.fix(Os::Mac), None);
        assert!(Reason::InUse.retryable() && Reason::Other("x".into()).retryable());
        assert!(!Reason::Gone.retryable() && !Reason::Kept("x".into()).retryable());
    }

    #[test]
    fn sip_paths() {
        for p in ["/System", "/System/Library", "/bin/sh", "/usr/bin/x", "/sbin", "/Library/Apple/x"] {
            assert!(is_sip_path(Path::new(p)), "{p}");
        }
        for p in ["/usr/local/bin", "/Library/Caches/x", "/Applications/Foo.app", "/Users/t/Library"] {
            assert!(!is_sip_path(Path::new(p)), "{p}");
        }
    }

    struct Fake(RefCell<Vec<(PathBuf, io::ErrorKind)>>, Vec<(&'static str, io::ErrorKind)>);

    impl DirReader for Fake {
        fn list(&self, dir: &Path) -> io::Result<()> {
            let name = dir.file_name().unwrap().to_string_lossy().into_owned();
            self.0.borrow_mut().push((dir.to_path_buf(), io::ErrorKind::Other));
            match self.1.iter().find(|(n, _)| *n == name) {
                Some((_, kind)) if *kind == io::ErrorKind::Other => Ok(()),
                Some((_, kind)) => Err(io::Error::from(*kind)),
                None => Err(io::Error::from(io::ErrorKind::NotFound)),
            }
        }
    }

    #[test]
    fn the_probe_reads_only_quiet_folders() {
        use io::ErrorKind::{NotFound, Other, PermissionDenied};
        let fake = |rules| Fake(RefCell::new(Vec::new()), rules);
        let denied = fake(vec![("Safari", PermissionDenied)]);
        assert_eq!(full_disk_access(Path::new(HOME), &denied), Access::Denied);
        let granted = fake(vec![("Safari", Other)]);
        assert_eq!(full_disk_access(Path::new(HOME), &granted), Access::Granted);
        // The first folder is missing: the next decides.
        let second = fake(vec![("Safari", NotFound), ("Mail", PermissionDenied)]);
        assert_eq!(full_disk_access(Path::new(HOME), &second), Access::Denied);
        let none = fake(vec![]);
        assert_eq!(full_disk_access(Path::new(HOME), &none), Access::Unknown);
        // Only folders that are refused without a question are ever touched.
        for (dir, _) in none.0.borrow().iter() {
            let text = dir.to_string_lossy();
            for noisy in ["Desktop", "Documents", "Downloads", "Photos", "Pictures", "Movies", "Music", "Containers"] {
                assert!(!text.contains(noisy), "{text}");
            }
        }
    }

    #[test]
    fn facts_come_from_the_disk() {
        use crate::cleaner::testing::Tree;
        let tree = Tree::new("facts");
        let file = tree.home_file("Library/Caches/x", b"x");
        #[cfg(unix)]
        {
            let me = crate::cleaner::current_uid();
            assert!(!facts_for(&file, Some(EPERM), "m", me).other_owner);
            assert!(facts_for(&file, Some(EPERM), "m", me.map(|u| u.wrapping_add(1))).other_owner);
        }
        assert_eq!(facts_for(&tree.home().join("none"), None, "m", None).flags, 0);
        assert_eq!(protection_flags(&file) & (SF_RESTRICTED | SF_IMMUTABLE), 0);
    }
}
