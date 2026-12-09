//! Reading the disk: sizes, and finding what an app left behind. Read-only; nothing in
//! this file changes a file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use super::places::{AppIdentity, Class, Location};
use super::remove::Request;
use super::safety::{Action, Policy};

/// How big something is on disk, and when anything inside it last changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Size {
    pub bytes: u64,
    pub newest: Option<SystemTime>,
    /// Something inside could not be read because the system keeps it private.
    pub denied: bool,
}

#[cfg(unix)]
fn disk_bytes(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

#[cfg(not(unix))]
fn disk_bytes(meta: &fs::Metadata) -> u64 {
    meta.len()
}

pub(crate) fn is_denied(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
}

/// Adds up a file or folder. Links count as themselves and are never followed. Stops
/// early (with what it has) when `cancel` is set.
pub fn measure(path: &Path, cancel: &AtomicBool) -> Size {
    let mut size = Size::default();
    let note = |size: &mut Size, meta: &fs::Metadata| {
        size.bytes += disk_bytes(meta);
        if let Ok(modified) = meta.modified() {
            size.newest = Some(size.newest.map_or(modified, |n| n.max(modified)));
        }
    };
    let Ok(meta) = fs::symlink_metadata(path) else { return size };
    note(&mut size, &meta);
    if !meta.is_dir() {
        return size;
    }
    let mut folders = vec![path.to_path_buf()];
    while let Some(folder) = folders.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) => {
                size.denied |= is_denied(&e);
                continue;
            }
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            note(&mut size, &meta);
            if meta.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    size
}

/// One thing that could be removed along with an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    /// The file or folder's name.
    pub name: String,
    /// What kind of place it was in ("Caches", "Application"...).
    pub what: &'static str,
    pub class: Class,
    pub size: u64,
    pub selected: bool,
}

impl Found {
    pub fn app(path: PathBuf, size: u64) -> Found {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Found { path, name, what: "Application", class: Class::App, size, selected: true }
    }
}

/// What the app left in the given folders: each entry that is strictly the app's own,
/// that the policy allows, and that is not a link out of the place it is in. Entries come
/// back with "safe" ones first. The flag says some folder could not be read.
pub fn find_leftovers(
    policy: &Policy,
    places: &[(Location, PathBuf)],
    app: &AppIdentity,
    cancel: &AtomicBool,
) -> (Vec<Found>, bool) {
    let mut found = Vec::new();
    let mut denied = false;
    for (location, dir) in places {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                denied |= is_denied(&e);
                continue;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !location.matches(&name, app) {
                continue;
            }
            let path = entry.path();
            if policy.check(&path, Action::Trash).is_err() {
                continue;
            }
            let size = measure(&path, cancel);
            denied |= size.denied;
            let class = location.class();
            found.push(Found {
                path,
                name,
                what: location.label(),
                class,
                size: size.bytes,
                selected: class.selected_by_default(),
            });
        }
    }
    found.sort_by(|a, b| {
        let rank = |c: Class| match c {
            Class::App => 0,
            Class::Safe => 1,
            Class::MayHoldData => 2,
        };
        rank(a.class).cmp(&rank(b.class)).then(b.size.cmp(&a.size)).then_with(|| a.name.cmp(&b.name))
    });
    (found, denied)
}

/// The ticked items as removal requests.
pub fn review_requests(found: &[Found]) -> Vec<Request> {
    found
        .iter()
        .filter(|f| f.selected)
        .map(|f| Request { path: f.path.clone(), size: f.size, action: Action::Trash })
        .collect()
}

pub fn selected_bytes(found: &[Found]) -> u64 {
    found.iter().filter(|f| f.selected).map(|f| f.size).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::places::mac_places;
    use crate::cleaner::testing::Tree;

    fn app() -> AppIdentity {
        AppIdentity { bundle_id: Some("com.foo.Bar".into()), names: vec!["Bar Studio".into()], other_ids: vec![] }
    }

    #[test]
    fn measures_files_and_folders() {
        let tree = Tree::new("measure");
        let a = tree.home_file("x/a", &[1; 10_000]);
        tree.home_file("x/sub/b", &[2; 20_000]);
        let none = AtomicBool::new(false);
        let one = measure(&a, &none);
        assert!(one.bytes >= 10_000 && one.bytes < 20_000 + 8192, "{}", one.bytes);
        let all = measure(&tree.home().join("x"), &none);
        assert!(all.bytes >= 30_000);
        assert!(all.newest.is_some());
        assert_eq!(measure(&tree.home().join("nothing"), &none), Size::default());
    }

    #[test]
    fn cancel_stops_the_walk() {
        let tree = Tree::new("cancel");
        tree.home_file("x/sub/b", &[2; 20_000]);
        let stop = AtomicBool::new(true);
        let size = measure(&tree.home().join("x"), &stop);
        assert!(size.bytes < 20_000);
    }

    #[cfg(unix)]
    #[test]
    fn measuring_does_not_follow_links() {
        let tree = Tree::new("measure-link");
        tree.file("outside/big", &[0; 200_000]);
        tree.dir("home/x");
        std::os::unix::fs::symlink(tree.root().join("outside"), tree.home().join("x/link")).unwrap();
        let size = measure(&tree.home().join("x"), &AtomicBool::new(false));
        assert!(size.bytes < 100_000, "{}", size.bytes);
    }

    fn fake_library(tree: &Tree) {
        // The app's.
        tree.home_file("Library/Caches/com.foo.Bar/blob", &[0; 5000]);
        tree.home_file("Library/Logs/Bar Studio/log.txt", &[0; 100]);
        tree.home_file("Library/Application Support/Bar Studio/doc.db", &[0; 3000]);
        tree.home_file("Library/Preferences/com.foo.Bar.plist", b"p");
        tree.home_file("Library/Saved Application State/com.foo.Bar.savedState/x", b"s");
        tree.home_file("Library/Containers/com.foo.Bar/Data/doc", b"c");
        tree.home_file("Library/Group Containers/ABCDE12345.com.foo.Bar/x", b"g");
        tree.home_file("Library/HTTPStorages/com.foo.Bar/x", b"h");
        tree.home_file("Library/LaunchAgents/com.foo.Bar.helper.plist", b"l");
        // Not the app's.
        tree.home_file("Library/Caches/com.foo.Barn/blob", &[0; 5000]);
        tree.home_file("Library/Caches/com.other.App/blob", &[0; 5000]);
        tree.home_file("Library/Application Support/Bar Studio Extras/x", b"x");
        tree.home_file("Library/Application Support/Bar/x", b"x");
        tree.home_file("Library/Preferences/com.apple.finder.plist", b"x");
        tree.home_file("Library/Preferences/com.foo.Barn.plist", b"x");
        tree.home_file("Documents/Bar Studio/my work.txt", b"precious");
        tree.home_file("Desktop/com.foo.Bar", b"precious");
    }

    #[test]
    fn finds_only_what_strictly_belongs_to_the_app() {
        let tree = Tree::new("leftovers");
        fake_library(&tree);
        let home = tree.home();
        let policy = Policy::mac(&home, None, &["Mine"]).unwrap();
        let (found, denied) = find_leftovers(&policy, &mac_places(&home), &app(), &AtomicBool::new(false));
        assert!(!denied);
        let names: Vec<(&str, Class)> = found.iter().map(|f| (f.name.as_str(), f.class)).collect();
        let has = |n: &str| names.iter().any(|(name, _)| *name == n);
        for expected in [
            "com.foo.Bar",
            "Bar Studio",
            "com.foo.Bar.plist",
            "com.foo.Bar.savedState",
            "ABCDE12345.com.foo.Bar",
            "com.foo.Bar.helper.plist",
        ] {
            assert!(has(expected), "{expected} missing from {names:?}");
        }
        assert_eq!(found.len(), 9, "{names:?}");
        for unexpected in ["com.foo.Barn", "com.other.App", "Bar Studio Extras", "Bar", "com.apple.finder.plist"] {
            assert!(!has(unexpected), "{unexpected}");
        }
        // The safe ones come first, and only those are ticked.
        let first_data = found.iter().position(|f| f.class == Class::MayHoldData).unwrap();
        assert!(found[..first_data].iter().all(|f| f.class == Class::Safe && f.selected));
        assert!(found[first_data..].iter().all(|f| f.class == Class::MayHoldData && !f.selected));
        assert!(found.iter().all(|f| f.path.starts_with(&home)));
        assert!(found.iter().all(|f| policy.check(&f.path, Action::Trash).is_ok()));
    }

    #[test]
    fn selection_totals_and_requests() {
        let mk = |n: &str, size, class: Class, selected| Found {
            path: PathBuf::from(format!("/x/{n}")),
            name: n.into(),
            what: "Caches",
            class,
            size,
            selected,
        };
        let mut list = vec![mk("a", 100, Class::Safe, true), mk("b", 50, Class::MayHoldData, false)];
        assert_eq!(selected_bytes(&list), 100);
        assert_eq!(review_requests(&list).len(), 1);
        list[1].selected = true;
        assert_eq!(selected_bytes(&list), 150);
        let requests = review_requests(&list);
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|r| r.action == Action::Trash));
        assert_eq!(selected_bytes(&[]), 0);
    }

    #[test]
    fn unreadable_folders_are_reported_not_fatal() {
        let tree = Tree::new("denied");
        let home = tree.home();
        let policy = Policy::mac(&home, None, &[]).unwrap();
        // Folders that don't exist are simply empty.
        let (found, denied) = find_leftovers(&policy, &mac_places(&home), &app(), &AtomicBool::new(false));
        assert!(found.is_empty() && !denied);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_elsewhere_is_listed_as_the_link_only() {
        let tree = Tree::new("link-leftover");
        let home = tree.home();
        tree.file("outside/precious/doc", b"keep me");
        tree.dir("home/Library/Caches");
        std::os::unix::fs::symlink(tree.root().join("outside/precious"), home.join("Library/Caches/com.foo.Bar"))
            .unwrap();
        let policy = Policy::mac(&home, None, &[]).unwrap();
        let (found, _) = find_leftovers(&policy, &mac_places(&home), &app(), &AtomicBool::new(false));
        assert_eq!(found.len(), 1);
        assert!(found[0].size < 100, "the target's size must not be counted: {}", found[0].size);
    }
}
