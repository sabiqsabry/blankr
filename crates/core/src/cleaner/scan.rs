//! Reading the disk: sizes, and finding what an app left behind. Read-only; nothing in
//! this file changes a file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use super::gate::Gate;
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

/// Folders that could not be read because the system keeps them private, and whether
/// something inside a folder that was read could not be looked into.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skipped {
    pub dirs: Vec<PathBuf>,
    pub inside: bool,
    /// Items found that nothing can remove from here. They are not listed.
    pub protected: usize,
}

impl Skipped {
    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty() && !self.inside
    }

    pub fn note(&mut self, dir: &Path) {
        if !self.dirs.iter().any(|d| d == dir) {
            self.dirs.push(dir.to_path_buf());
        }
    }

    /// Forgets the folders that were read this time, then adds what is still skipped.
    pub fn update(&mut self, rescanned: &[PathBuf], now: Skipped) {
        self.dirs.retain(|d| !rescanned.contains(d));
        for dir in &now.dirs {
            self.note(dir);
        }
        self.inside |= now.inside;
        self.protected = self.protected.max(now.protected);
    }

    /// "2 items are protected by the system and were left out."
    pub fn protected_text(&self, system: &str) -> Option<String> {
        match self.protected {
            0 => None,
            1 => Some(format!("1 item is protected by {system} and was left out.")),
            n => Some(format!("{n} items are protected by {system} and were left out.")),
        }
    }

    /// "3 folders were skipped because macOS keeps them private."
    pub fn text(&self, system: &str) -> Option<String> {
        if self.dirs.is_empty() {
            return self
                .inside
                .then(|| format!("Some things inside were skipped because {system} keeps them private."));
        }
        let n = self.dirs.len();
        let folders = if n == 1 { "1 folder was".to_owned() } else { format!("{n} folders were") };
        Some(format!("{folders} skipped because {system} keeps them private."))
    }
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
    /// Removing it needs the administrator's password.
    pub locked: bool,
    /// macOS keeps it private: without Full Disk Access it cannot be ticked, and a password
    /// does not help.
    pub private: bool,
}

impl Found {
    pub fn app(path: PathBuf, size: u64) -> Found {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Found {
            path,
            name,
            what: "Application",
            class: Class::App,
            size,
            selected: true,
            locked: false,
            private: false,
        }
    }
}

/// Adds what a second look found to what is already listed. Items already there keep
/// their ticks; new ones come with theirs. Safe ones stay first.
pub fn merge_found(existing: &mut Vec<Found>, more: Vec<Found>) {
    for item in more {
        if !existing.iter().any(|f| f.path == item.path) {
            existing.push(item);
        }
    }
    sort_found(existing);
}

fn sort_found(found: &mut [Found]) {
    found.sort_by(|a, b| {
        let rank = |c: Class| match c {
            Class::App => 0,
            Class::Safe => 1,
            Class::MayHoldData => 2,
            Class::Background => 3,
        };
        rank(a.class).cmp(&rank(b.class)).then(b.size.cmp(&a.size)).then_with(|| a.name.cmp(&b.name))
    });
}

/// What the app left in the given folders: each entry that is strictly the app's own,
/// that the policy allows, and that is not a link out of the place it is in. Entries come
/// back with "safe" ones first, and the folders that could not be read are listed.
pub fn find_leftovers(
    policy: &Policy,
    places: &[(Location, PathBuf)],
    app: &AppIdentity,
    cancel: &AtomicBool,
) -> (Vec<Found>, Skipped) {
    let mut found = Vec::new();
    let mut skipped = Skipped::default();
    for (location, dir) in places {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                if is_denied(&e) {
                    skipped.note(dir);
                }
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
            let gate = policy.gate(&path);
            if gate == Gate::Never {
                skipped.protected += 1;
                continue;
            }
            // Private data is not looked into, so its size is not known.
            let private = gate == Gate::FullDiskAccess;
            let size = if private { Size::default() } else { measure(&path, cancel) };
            skipped.inside |= size.denied;
            let class = location.class();
            let selected = class.selected_by_default() && !private && gate != Gate::Locked;
            found.push(Found {
                path,
                name,
                what: location.label(),
                class,
                size: size.bytes,
                selected,
                locked: gate == Gate::Password,
                private,
            });
        }
    }
    sort_found(&mut found);
    (found, skipped)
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
        let (found, skipped) = find_leftovers(&policy, &mac_places(&home), &app(), &AtomicBool::new(false));
        assert!(skipped.is_empty());
        // Containers are not offered without Full Disk Access (a rule of the Mac policy
        // built here, whichever system runs the test).
        let private = found.iter().filter(|f| f.private).count();
        assert!(found.iter().filter(|f| f.private).all(|f| !f.selected && f.size == 0));
        assert_eq!(private, 2);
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
            locked: false,
            private: false,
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
        let (found, skipped) = find_leftovers(&policy, &mac_places(&home), &app(), &AtomicBool::new(false));
        assert!(found.is_empty() && skipped.is_empty());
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

    #[test]
    fn skipped_folders_are_listed_once_and_worded() {
        let mut s = Skipped::default();
        assert!(s.is_empty() && s.text("macOS").is_none());
        s.note(Path::new("/a"));
        s.note(Path::new("/a"));
        assert_eq!(s.text("macOS").unwrap(), "1 folder was skipped because macOS keeps them private.");
        s.note(Path::new("/b"));
        assert_eq!(s.text("macOS").unwrap(), "2 folders were skipped because macOS keeps them private.");
        let inside = Skipped { inside: true, ..Skipped::default() };
        assert!(inside.text("Windows").unwrap().contains("inside were skipped because Windows"));
        // A second look at /a that works leaves only /b; one that fails again keeps it.
        s.update(&[PathBuf::from("/a")], Skipped::default());
        assert_eq!(s.dirs, vec![PathBuf::from("/b")]);
        s.update(&[PathBuf::from("/b")], Skipped { dirs: vec![PathBuf::from("/b")], ..Skipped::default() });
        assert_eq!(s.dirs, vec![PathBuf::from("/b")]);
    }

    #[test]
    fn a_second_look_merges_and_keeps_the_ticks() {
        let mk = |n: &str, size, class: Class, selected| Found {
            path: PathBuf::from(format!("/x/{n}")),
            name: n.into(),
            what: "Caches",
            class,
            size,
            selected,
            locked: false,
            private: false,
        };
        let mut list = vec![
            mk("app", 9, Class::App, true),
            mk("a", 100, Class::Safe, false),
            mk("b", 5, Class::MayHoldData, true),
        ];
        // "a" was unticked by the user; the new look finds it again, ticked, and one more.
        merge_found(
            &mut list,
            vec![
                mk("a", 100, Class::Safe, true),
                mk("c", 500, Class::Safe, true),
                mk("d", 1, Class::Background, false),
            ],
        );
        let names: Vec<&str> = list.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["app", "c", "a", "b", "d"]);
        assert!(!list.iter().find(|f| f.name == "a").unwrap().selected, "the user's choice stays");
        assert!(list.iter().find(|f| f.name == "b").unwrap().selected);
        assert_eq!(list.len(), 5, "nothing twice");
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_folders_are_recorded_and_a_second_look_finds_what_was_hidden() {
        use std::os::unix::fs::PermissionsExt;
        let tree = Tree::new("skipped-leftovers");
        let home = tree.home();
        let policy = Policy::mac(&home, None, &[]).unwrap();
        tree.home_file("Library/Caches/com.foo.Bar/blob", &[0; 100]);
        let hidden = tree.home_file("Library/Containers/com.foo.Bar/Data/x", &[0; 100]);
        let containers = home.join("Library/Containers");
        std::fs::set_permissions(&containers, std::fs::Permissions::from_mode(0o000)).unwrap();
        let cancel = AtomicBool::new(false);
        let (mut found, skipped) = find_leftovers(&policy, &mac_places(&home), &app(), &cancel);
        if std::fs::read_dir(&containers).is_ok() {
            // Running with rights that ignore permissions (as root): nothing to test.
            std::fs::set_permissions(&containers, std::fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        assert_eq!(skipped.dirs, vec![containers.clone()], "recorded, not silently ignored");
        assert_eq!(found.len(), 1);
        found[0].selected = false;
        // Access arrives. Only the skipped folders are read again.
        std::fs::set_permissions(&containers, std::fs::Permissions::from_mode(0o755)).unwrap();
        let again: Vec<_> = mac_places(&home).into_iter().filter(|(_, d)| skipped.dirs.contains(d)).collect();
        assert_eq!(again.len(), 1);
        let (more, still) = find_leftovers(&policy, &again, &app(), &cancel);
        assert!(still.is_empty() && more.len() == 1);
        merge_found(&mut found, more);
        assert_eq!(found.len(), 2);
        assert!(!found[0].selected || !found[1].selected, "the choice made before is kept");
        assert!(hidden.exists());
    }
}
