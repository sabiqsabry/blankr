//! What the Cleaner needs from macOS: the apps that are installed, the ones running,
//! the user's temporary folder, and the Trash. Everything here is read-only except
//! [`Trasher`], which only ever receives paths that `Policy::authorize` has just approved.

use std::ffi::{CStr, c_char};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use blankr_core::cleaner::{
    Access, AdminElevator, AppIdentity, DiskReader, ElevatedItem, ElevationError, Elevator, ItemReport, PENDING_FILE,
    Pending, Policy, Refused, RemoveError, Remover, RunningApp, current_uid, full_disk_access, plausible_mac_temp,
};
use blankr_ui::mac::{app_id, bundle_id, ns};
use blankr_ui::product;
use objc2::Message;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_foundation::{
    NSArray, NSBundle, NSError, NSFileManager, NSHomeDirectory, NSString, NSURL, NSUnderlyingErrorKey,
};

/// An application found in /Applications or ~/Applications.
#[derive(Debug, Clone)]
pub struct AppInfo {
    pub path: PathBuf,
    /// As shown in the list.
    pub name: String,
    pub bundle_id: Option<String>,
    /// Every name its folders could carry.
    pub names: Vec<String>,
    /// Bought from the Mac App Store.
    pub from_store: bool,
    pub version: Option<String>,
}

impl AppInfo {
    pub fn identity(&self, others: &[String]) -> AppIdentity {
        AppIdentity { bundle_id: self.bundle_id.clone(), names: self.names.clone(), other_ids: others.to_vec() }
    }
}

pub fn home() -> PathBuf {
    PathBuf::from(NSHomeDirectory().to_string())
}

/// The per-user temporary folder (`confstr(_CS_DARWIN_USER_TEMP_DIR)`), if it is the
/// kind of place that is safe to look in.
pub fn user_temp() -> Option<PathBuf> {
    // Test builds look in a made-up folder, never in the real one.
    #[cfg(feature = "test-hooks")]
    if let Ok(folder) = std::env::var("BLANKR_TEST_TEMP") {
        return Some(PathBuf::from(folder));
    }
    unsafe extern "C" {
        fn confstr(name: i32, buffer: *mut c_char, length: usize) -> usize;
    }
    const DARWIN_USER_TEMP_DIR: i32 = 65537;
    let mut buffer = [0 as c_char; 1024];
    // SAFETY: the buffer is valid for the length given; confstr writes a terminated string.
    let written = unsafe { confstr(DARWIN_USER_TEMP_DIR, buffer.as_mut_ptr(), buffer.len()) };
    if written == 0 || written > buffer.len() {
        return None;
    }
    // SAFETY: confstr terminated the string within the buffer.
    let text = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_str().ok()?;
    let path = PathBuf::from(text.trim_end_matches('/'));
    plausible_mac_temp(&path).then_some(path)
}

/// The gate for this user and this program: never touches this program's own data.
pub fn policy() -> Option<Policy> {
    let mine = product();
    let (id, bundle) = (app_id(), bundle_id());
    let own = [
        mine.folder,
        mine.name,
        mine.id,
        mine.companion.name,
        mine.companion.id,
        mine.companion.mac_panel,
        id.as_str(),
        bundle.as_str(),
    ];
    let policy = Policy::mac_with_system(&home(), user_temp().as_deref(), &own)?.with_access(disk_access());
    // What failed before is not offered the same way again.
    let memory = Pending::load(&pending_file(), &policy).memory();
    Some(policy.remembering(memory))
}

fn string_for(bundle: &NSBundle, key: &str) -> Option<String> {
    let value: Retained<AnyObject> = bundle.infoDictionary()?.objectForKey(&ns(key))?;
    value.downcast::<NSString>().ok().map(|s| s.to_string()).filter(|s| !s.trim().is_empty())
}

/// Reads an application bundle's name and identifier. `None` for anything that is not one.
pub fn read_app(path: &Path) -> Option<AppInfo> {
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let bundle = NSBundle::bundleWithPath(&ns(path.to_str()?))?;
    let bundle_id = bundle.bundleIdentifier().map(|s| s.to_string());
    let display = string_for(&bundle, "CFBundleDisplayName");
    let short = string_for(&bundle, "CFBundleName");
    let mut names = vec![stem.clone()];
    for extra in [short.clone(), display.clone()].into_iter().flatten() {
        if !names.contains(&extra) {
            names.push(extra);
        }
    }
    Some(AppInfo {
        path: path.to_path_buf(),
        name: display.or(short).unwrap_or(stem),
        bundle_id,
        names,
        from_store: path.join("Contents/_MASReceipt").exists(),
        version: string_for(&bundle, "CFBundleShortVersionString"),
    })
}

fn is_app(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

/// The apps that may be listed, and the identifiers of every app that is installed.
/// Apple's own apps (`com.apple.*`) are never listed. Only direct children of the
/// application folders are listed, as only those may be removed.
pub fn list_apps(home: &Path, cancel: &AtomicBool) -> (Vec<AppInfo>, Vec<String>) {
    let mut apps = Vec::new();
    let mut ids = Vec::new();
    #[cfg_attr(not(feature = "test-hooks"), allow(unused_mut))]
    let mut roots = vec![PathBuf::from("/Applications"), home.join("Applications")];
    // Test builds list only the made-up home's apps, never the real /Applications.
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("BLANKR_TEST_HOME_APPS_ONLY").is_some() {
        roots.remove(0);
    }
    for root in roots {
        let Ok(entries) = fs::read_dir(&root) else { continue };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return (apps, ids);
            }
            let path = entry.path();
            if is_app(&path) {
                let Some(info) = read_app(&path) else { continue };
                ids.extend(info.bundle_id.clone());
                let apple = info.bundle_id.as_deref().is_some_and(|id| id.to_lowercase().starts_with("com.apple."));
                if !apple {
                    apps.push(info);
                }
            } else if entry.file_type().is_ok_and(|t| t.is_dir()) {
                // Apps kept in a folder (such as a suite) are installed, though not listed.
                let Ok(inner) = fs::read_dir(&path) else { continue };
                for app in inner.flatten().map(|e| e.path()).filter(|p| is_app(p)) {
                    ids.extend(read_app(&app).and_then(|a| a.bundle_id));
                }
            }
        }
    }
    (apps, ids)
}

/// Applications that are open now. Main thread.
pub fn running() -> Vec<Retained<NSRunningApplication>> {
    NSWorkspace::sharedWorkspace().runningApplications().iter().collect()
}

pub fn running_summary() -> Vec<RunningApp> {
    running()
        .iter()
        .map(|app| RunningApp {
            bundle_id: app.bundleIdentifier().map(|s| s.to_string()),
            name: app.localizedName().map(|s| s.to_string()).unwrap_or_default(),
        })
        .collect()
}

/// The open application that is this app, if any.
pub fn running_copy(app: &AppInfo) -> Option<Retained<NSRunningApplication>> {
    running().into_iter().find(|r| {
        let same_path = r.bundleURL().and_then(|u| u.path()).is_some_and(|p| Path::new(&p.to_string()) == app.path);
        let same_id = match (r.bundleIdentifier(), &app.bundle_id) {
            (Some(a), Some(b)) => a.to_string().eq_ignore_ascii_case(b),
            _ => false,
        };
        same_path || same_id
    })
}

/// Shows items in Finder.
pub fn reveal(path: &Path) {
    let Some(text) = path.to_str() else { return };
    let url = NSURL::fileURLWithPath(&ns(text));
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
}

/// The POSIX error number inside a Cocoa error, if it carries one.
fn errno_of(error: &NSError) -> Option<i32> {
    let mut error: Retained<NSError> = error.retain();
    for _ in 0..4 {
        if error.domain().to_string() == "NSPOSIXErrorDomain" {
            return i32::try_from(error.code()).ok();
        }
        // SAFETY: a constant key of Foundation's.
        let key = unsafe { NSUnderlyingErrorKey };
        let under: Retained<AnyObject> = error.userInfo().objectForKey(key)?;
        error = under.downcast::<NSError>().ok()?;
    }
    None
}

/// Moves items to the Trash with `NSFileManager`, so they can be put back.
pub struct Trasher(Retained<NSFileManager>);

impl Trasher {
    /// Makes its own file manager, for use on whichever thread it is made.
    pub fn new() -> Trasher {
        Trasher(NSFileManager::new())
    }
}

impl Remover for Trasher {
    fn trash(&self, path: &Path) -> Result<(), RemoveError> {
        #[cfg(feature = "test-hooks")]
        if let Some(error) = test_failure(path) {
            return Err(error);
        }
        // Test builds move into a folder of their own instead of the real Trash.
        #[cfg(feature = "test-hooks")]
        if let Ok(folder) = std::env::var("BLANKR_TEST_TRASH") {
            let mut target = Path::new(&folder).join(path.file_name().unwrap_or_default());
            while target.exists() {
                target.as_mut_os_string().push("-again");
            }
            let _ = fs::create_dir_all(&folder);
            return fs::rename(path, target).map_err(|e| RemoveError::with_errno(e.raw_os_error(), e.to_string()));
        }
        let text = path.to_str().ok_or("The name can't be read.")?;
        let url = NSURL::fileURLWithPath(&ns(text));
        self.0
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|e| RemoveError::with_errno(errno_of(&e), e.localizedDescription().to_string()))
    }
}

/// Test builds only: `BLANKR_TEST_TRASH=folder` stands in for the Trash, and `BLANKR_TEST_REMOVE_ERRNO=1` makes every item in a "Containers" folder
/// fail with that error number, as macOS does without Full Disk Access (until the file
/// named by `BLANKR_TEST_FDA_FILE` exists, which stands for access having been granted).
#[cfg(feature = "test-hooks")]
fn test_failure(path: &Path) -> Option<RemoveError> {
    // `BLANKR_TEST_APPMGMT`: apps are refused as macOS does without App Management.
    if std::env::var_os("BLANKR_TEST_APPMGMT").is_some() && path.extension().is_some_and(|e| e == "app") {
        return Some(RemoveError::with_errno(Some(1), "Operation not permitted"));
    }
    let errno: i32 = std::env::var("BLANKR_TEST_REMOVE_ERRNO").ok()?.parse().ok()?;
    let granted = std::env::var("BLANKR_TEST_FDA_FILE").is_ok_and(|f| Path::new(&f).exists());
    (!granted && path.to_string_lossy().contains("/Containers/"))
        .then(|| RemoveError::with_errno(Some(errno), "Operation not permitted"))
}

// Full Disk Access

/// Whether this program may look into what macOS keeps private. A quiet read of a folder
/// that macOS refuses without asking anybody.
pub fn disk_access() -> Access {
    #[cfg(feature = "test-hooks")]
    if let Ok(file) = std::env::var("BLANKR_TEST_FDA_FILE") {
        return if Path::new(&file).exists() { Access::Granted } else { Access::Denied };
    }
    full_disk_access(&home(), &DiskReader)
}

/// Opens System Settings at Full Disk Access, or at Privacy & Security if that address is
/// not understood.
pub fn open_full_disk_access() {
    #[cfg(feature = "test-hooks")]
    {
        eprintln!("test: would open Full Disk Access settings");
    }
    #[cfg(not(feature = "test-hooks"))]
    super::super::system::open_full_disk_access();
}

/// Opens one of System Settings' pages. A test build that is off screen only says so.
pub fn open_settings(address: &str) {
    if blankr_ui::mac::offscreen() {
        eprintln!("test: would open {address}");
        return;
    }
    if let Some(url) = NSURL::URLWithString(&ns(address)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// The name System Settings lists for Full Disk Access and App Management. macOS counts
/// what the panel does as done by the **outermost** app around it, so this is the product's
/// own name, also where the panel is a helper inside the app.
pub fn program_name() -> &'static str {
    product().name
}

/// Shows in Finder the app to add to those lists: the outermost one around this program.
pub fn reveal_program() {
    #[cfg(feature = "test-hooks")]
    {
        eprintln!("test: would show {} in Finder", outer_app().display());
    }
    #[cfg(not(feature = "test-hooks"))]
    reveal(&outer_app());
}

fn outer_app() -> PathBuf {
    let bundle = PathBuf::from(NSBundle::mainBundle().bundlePath().to_string());
    let outer = bundle.ancestors().filter(|p| p.extension().is_some_and(|e| e == "app")).last();
    outer.map(Path::to_path_buf).unwrap_or(bundle)
}

/// Starts this same program again once this one has quit: a small waiter (the fixed
/// `/bin/sh` script below, which gets the process number and the program's path as
/// arguments) that waits for this process to end, so that two never run at once.
pub fn relaunch() -> bool {
    #[cfg(feature = "test-hooks")]
    {
        eprintln!("test: would restart");
        false
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        use std::process::{Command, Stdio};
        let bundle = NSBundle::mainBundle().bundlePath().to_string();
        let script = "n=0; while kill -0 \"$1\" 2>/dev/null && [ $n -lt 100 ]; do sleep 0.2; n=$((n+1)); done; exec /usr/bin/open \"$2\"";
        Command::new("/bin/sh")
            .args(["-c", script, "sh", &std::process::id().to_string(), &bundle])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    }
}

/// The saved list of what is still waiting, inside the product's own data folder.
pub fn pending_file() -> PathBuf {
    blankr_ui::mac::data_directory().join(PENDING_FILE)
}

// The administrator's password, through the system's own dialog

/// Asks macOS (through `osascript`, `do shell script ... with administrator privileges`) to
/// move items to the Trash with the administrator's rights. The dialog is the system's: this
/// program never sees the password. What runs with the rights is the fixed script in
/// `blankr_core::cleaner::ROOT_SCRIPT`.
pub struct AdminPrompt;

impl AdminPrompt {
    pub fn new() -> AdminPrompt {
        AdminPrompt
    }
}

impl Elevator for AdminPrompt {
    fn trash_with_password(&self, paths: &[PathBuf]) -> Result<Refused, ElevationError> {
        #[cfg(feature = "test-hooks")]
        if let Ok(answer) = std::env::var("BLANKR_TEST_ELEVATE") {
            return test_elevation(&answer, paths);
        }
        let uid = current_uid().ok_or_else(|| ElevationError::Failed("The user can't be found.".to_owned()))?;
        // SAFETY: getegid takes no arguments, cannot fail and touches no memory.
        let gid = unsafe { libc::getegid() };
        let sentence = format!(
            "{} wants to move items that belong to another user or the administrator to the Trash.",
            program_name()
        );
        AdminElevator::new(&home(), (uid, gid), &sentence).with_temp(user_temp().as_deref()).trash_with_password(paths)
    }

    fn trash_items(&self, items: &[ElevatedItem]) -> Result<Vec<ItemReport>, ElevationError> {
        #[cfg(feature = "test-hooks")]
        if std::env::var_os("BLANKR_TEST_ELEVATE").is_some() {
            let paths: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
            return self
                .trash_with_password(&paths)
                .map(|refused| blankr_core::cleaner::reports_from_refused(items, &refused));
        }
        let uid = current_uid().ok_or_else(|| ElevationError::Failed("The user can't be found.".to_owned()))?;
        // SAFETY: getegid takes no arguments, cannot fail and touches no memory.
        let gid = unsafe { libc::getegid() };
        let sentence = format!(
            "{} wants to move items that belong to another user or the administrator to the Trash.",
            program_name()
        );
        AdminElevator::new(&home(), (uid, gid), &sentence).with_temp(user_temp().as_deref()).trash_items(items)
    }
}

/// Test builds only: `BLANKR_TEST_ELEVATE=decline|fail|move` stands in for the system's
/// dialog. `move` moves the items into the folder named by `BLANKR_TEST_TRASH`, as the real
/// thing would.
#[cfg(feature = "test-hooks")]
fn test_elevation(answer: &str, paths: &[PathBuf]) -> Result<Refused, ElevationError> {
    eprintln!("test: would ask for the password for {} item(s)", paths.len());
    if std::env::var_os("BLANKR_TEST_SLOW").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
    match answer {
        "decline" => Err(ElevationError::Declined),
        "move" => {
            let trash = PathBuf::from(std::env::var("BLANKR_TEST_TRASH").unwrap_or_default());
            let _ = fs::create_dir_all(&trash);
            for path in paths {
                if let Some(name) = path.file_name() {
                    let mut target = trash.join(name);
                    while target.exists() {
                        target.as_mut_os_string().push("-again");
                    }
                    // Root may move a folder its owner may not change; the stand-in has
                    // to be allowed to first.
                    if let Ok(meta) = fs::symlink_metadata(path)
                        && meta.is_dir()
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = meta.permissions().mode() | 0o200;
                        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
                    }
                    let _ = fs::rename(path, target);
                }
            }
            Ok(Refused::new())
        }
        _ => Err(ElevationError::Failed("Test failure.".to_owned())),
    }
}
