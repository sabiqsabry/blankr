//! What the Cleaner needs from macOS: the apps that are installed, the ones running,
//! the user's temporary folder, and the Trash. Everything here is read-only except
//! [`Trasher`], which only ever receives paths that `Policy::authorize` has just approved.

use std::ffi::{CStr, c_char};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use blankr_core::cleaner::{AppIdentity, Policy, Remover, RunningApp, plausible_mac_temp};
use blankr_ui::mac::{app_id, bundle_id, ns};
use blankr_ui::product;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_foundation::{NSArray, NSBundle, NSFileManager, NSHomeDirectory, NSString, NSURL};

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
    Policy::mac(&home(), user_temp().as_deref(), &own)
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
    for root in [PathBuf::from("/Applications"), home.join("Applications")] {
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

/// Moves items to the Trash with `NSFileManager`, so they can be put back.
pub struct Trasher(Retained<NSFileManager>);

impl Trasher {
    /// Makes its own file manager, for use on whichever thread it is made.
    pub fn new() -> Trasher {
        Trasher(NSFileManager::new())
    }
}

impl Remover for Trasher {
    fn trash(&self, path: &Path) -> Result<(), String> {
        let text = path.to_str().ok_or("The name can't be read.")?;
        let url = NSURL::fileURLWithPath(&ns(text));
        self.0.trashItemAtURL_resultingItemURL_error(&url, None).map_err(|e| e.localizedDescription().to_string())
    }
}
