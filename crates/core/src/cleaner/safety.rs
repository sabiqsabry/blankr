//! The gate. Nothing is listed or removed unless [`Policy::check`] (and, just before
//! removal, [`Policy::authorize`]) says yes.
//!
//! The rule is deliberately narrow: a path is acceptable only when it is a direct child
//! of one of a short list of folders ("roots"), has a name that is not protected, and
//! belongs to the current user. Everything else, including every folder that merely
//! contains a root, is refused. Nothing here follows a symbolic link.

use std::fs;
use std::path::{Component, Path, PathBuf};

use std::sync::Arc;

use super::access::{
    Access, Os, Reason, classify, facts_for, is_os_protected, is_sip_path, is_user_locked, protection_flags,
};
use super::gate::{Disk, RealDisk};

/// What is done to an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Moved to the Trash or Recycle Bin, so it can be put back.
    Trash,
    /// Removed for good. Only ever for what is already in the Trash.
    Delete,
}

/// What the direct children of a root may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Any file or folder: moved to the Trash.
    Items,
    /// Only application bundles (`*.app`): moved to the Trash.
    Apps,
    /// Only property lists (`*.plist`): moved to the Trash.
    Plists,
    /// The Trash itself: its contents may be deleted, and nothing else may.
    Bin,
}

#[derive(Debug, Clone)]
pub struct Root {
    pub dir: PathBuf,
    pub shape: Shape,
}

impl Root {
    pub fn new(dir: impl Into<PathBuf>, shape: Shape) -> Root {
        Root { dir: dir.into(), shape }
    }
}

/// Why a path was refused, in words a person can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    NotAbsolute,
    ParentReference,
    /// Not in a place the Cleaner is allowed to touch.
    OutsideAllowList,
    /// A folder that holds what the Cleaner may touch, or a place people keep their things.
    ProtectedLocation,
    /// System items, other people's accounts, or this program's own data.
    ProtectedName,
    OwnData,
    /// Not the right kind of file for that place, or the wrong action.
    WrongKind,
    NotYours,
    /// A link stands where a real folder should.
    SymlinkedParent,
    /// It is no longer there.
    Gone,
    /// System Integrity Protection or a lock flag guards it. Never touched, never bypassed.
    SystemProtected,
    /// A link itself is never removed with the administrator's rights.
    IsLink,
    /// A flag its owner set (such as `uchg`) locks it. The owner may clear it.
    Locked,
}

impl Refusal {
    pub fn text(self) -> &'static str {
        match self {
            Refusal::NotAbsolute | Refusal::ParentReference => "The path isn't a plain, full path.",
            Refusal::OutsideAllowList => "It is outside the folders the Cleaner may touch.",
            Refusal::ProtectedLocation => "It is a folder that is never touched.",
            Refusal::ProtectedName => "It belongs to the system or to another account, so it is kept.",
            Refusal::OwnData => "It holds this program's own notes and settings, so it is kept.",
            Refusal::WrongKind => "It is not the kind of item that may be removed from there.",
            Refusal::NotYours => "It belongs to another user or the administrator, so removing it needs a password.",
            Refusal::SymlinkedParent => "A link stands in place of its folder, so it is left alone.",
            Refusal::Gone => "It was already gone.",
            Refusal::SystemProtected => {
                "macOS protects it (System Integrity Protection or a lock). It can't be removed from here."
            }
            Refusal::IsLink => "It is a link, so it is left for you to remove in Finder.",
            Refusal::Locked => {
                "It is locked with a flag its owner set. It can be unlocked and removed, one item at a time."
            }
        }
    }
}

/// Names that are never removed from any root, in lowercase. They are the places people
/// keep things, and the folders that hold everything else.
const PROTECTED: &[&str] = &[
    "desktop",
    "documents",
    "downloads",
    "movies",
    "music",
    "pictures",
    "public",
    "library",
    "applications",
    "keychains",
    "mobile documents",
    "mail",
    "messages",
    "photos",
    "photos library",
    "photos library.photoslibrary",
    "addressbook",
    "mobilesync",
    "cloudstorage",
    "icloud",
    "calendars",
    "safari",
    "knowledge",
    "apple",
    "dock",
    "syncservices",
    "callhistorydb",
    "diagnosticreports",
    "crashreporter",
    "byhost",
    "application support",
    "caches",
    "logs",
    "preferences",
    "containers",
    "group containers",
    "saved application state",
    "httpstorages",
    "webkit",
    "cookies",
    "launchagents",
    "application scripts",
    "system",
    "microsoft",
    "windows",
    "packages",
    "temp",
    "programs",
    "low",
    "locallow",
    "roaming",
    "local",
    "appdata",
    "d3dscache",
    "publishers",
    "virtualstore",
    "comms",
    "connecteddevices",
    "crashdumps",
    "wer",
    // Apple's own caches that are not named "com.apple.": macOS guards some of them even
    // from their owner and from the administrator, and the system looks after all of them.
    "cloudkit",
    "familycircle",
    "familycircled",
    "geoservices",
    "passkit",
];

const SUFFIXES: &[&str] = &[".plist", ".app", ".savedstate", ".binarycookies"];

pub struct Policy {
    roots: Vec<Root>,
    /// Lowercase names, without a trailing full stop, of data that is never touched.
    own: Vec<String>,
    /// Only items owned by this user may go. `None` where the system has no such idea.
    uid: Option<u32>,
    /// The home folder (or the Windows application-data folder), for classifying failures.
    home: PathBuf,
    os: Os,
    /// Folders shared by every user (`/Library/...`): what is in them needs a password.
    system: Vec<PathBuf>,
    /// Whether this program has Full Disk Access now.
    access: Access,
    /// What failed before, and why, so that it is not offered the same way again.
    memory: Vec<(PathBuf, Reason)>,
    disk: Arc<dyn Disk>,
}

impl Policy {
    pub fn new(roots: Vec<Root>, own: &[&str], uid: Option<u32>) -> Policy {
        let own = own.iter().map(|n| n.trim_end_matches('.').to_lowercase()).filter(|n| !n.is_empty()).collect();
        Policy {
            roots,
            own,
            uid,
            home: PathBuf::new(),
            os: Os::current(),
            system: Vec::new(),
            access: Access::Unknown,
            memory: Vec::new(),
            disk: Arc::new(RealDisk),
        }
    }

    /// Whether Full Disk Access is on for this program, as just checked.
    pub fn with_access(mut self, access: Access) -> Policy {
        self.access = access;
        self
    }

    /// What failed before (path and reason).
    pub fn remembering(mut self, memory: Vec<(PathBuf, Reason)>) -> Policy {
        self.memory = memory;
        self
    }

    /// Another way of asking the disk, for tests.
    pub fn with_disk(mut self, disk: Arc<dyn Disk>) -> Policy {
        self.disk = disk;
        self
    }

    pub fn access(&self) -> Access {
        self.access
    }

    pub fn uid(&self) -> Option<u32> {
        self.uid
    }

    pub(crate) fn disk(&self) -> &dyn Disk {
        &*self.disk
    }

    pub fn remembered(&self, path: &Path) -> Option<&Reason> {
        self.memory.iter().find(|(p, _)| p == path).map(|(_, r)| r)
    }

    /// [`mac`](Self::mac), and also the system-wide folders under `/Library`, for exact
    /// matches only (the caller's matching decides). What is found there needs the
    /// administrator's password.
    pub fn mac_with_system(home: &Path, user_temp: Option<&Path>, own: &[&str]) -> Option<Policy> {
        let mut policy = Policy::mac(home, user_temp, own)?;
        for (dir, shape) in SYSTEM_ROOTS {
            policy.roots.push(Root::new(format!("/Library/{dir}"), *shape));
            policy.system.push(PathBuf::from(format!("/Library/{dir}")));
        }
        Some(policy)
    }

    /// Whether the path is directly inside a system-wide folder.
    pub fn is_system_wide(&self, path: &Path) -> bool {
        path.parent().is_some_and(|parent| self.system.iter().any(|s| same(s, parent)))
    }

    /// What system this policy is for, and its home folder.
    pub fn os(&self) -> Os {
        self.os
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Reads the disk to say why a removal that was allowed still failed.
    pub fn diagnose(&self, path: &Path, errno: Option<i32>, message: &str) -> Reason {
        let facts = self.facts(path, errno, message);
        classify(self.os, path, &self.home, &facts)
    }

    /// What the disk says about an item that could not be removed.
    pub(crate) fn facts(&self, path: &Path, errno: Option<i32>, message: &str) -> super::access::Facts {
        let mut facts = facts_for(path, errno, message, self.uid);
        facts.full_access = self.access == Access::Granted;
        if self.os == Os::Mac {
            let folder = fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
            let answers = [
                path.parent().map(|p| self.disk.may_write(p)),
                folder.then(|| self.disk.may_write(path)),
                folder.then(|| self.disk.list(path)),
            ];
            for error in answers.into_iter().flatten().filter_map(Result::err) {
                match error.raw_os_error() {
                    Some(1) => facts.private = true,
                    Some(13) => facts.blocked = true,
                    _ => {}
                }
            }
        }
        facts
    }

    /// The macOS rules for this home folder. `own` lists the names of this program's own
    /// data (its folder, its bundle identifiers and its name). `None` if the home folder
    /// does not look like one.
    pub fn mac(home: &Path, user_temp: Option<&Path>, own: &[&str]) -> Option<Policy> {
        if !sane(home) {
            return None;
        }
        let lib = home.join("Library");
        let items = |p: &str| Root::new(lib.join(p), Shape::Items);
        let mut roots = vec![
            items("Application Support"),
            items("Caches"),
            items("Logs"),
            items("Logs/DiagnosticReports"),
            items("Logs/CrashReporter"),
            items("Saved Application State"),
            items("Containers"),
            items("Group Containers"),
            items("HTTPStorages"),
            items("WebKit"),
            items("Cookies"),
            items("Application Scripts"),
            Root::new(lib.join("Preferences"), Shape::Plists),
            Root::new(lib.join("Preferences/ByHost"), Shape::Plists),
            Root::new(lib.join("LaunchAgents"), Shape::Plists),
            Root::new("/Applications", Shape::Apps),
            Root::new(home.join("Applications"), Shape::Apps),
            Root::new(home.join(".Trash"), Shape::Bin),
        ];
        if let Some(temp) = user_temp.filter(|t| sane(t)) {
            roots.push(Root::new(temp, Shape::Items));
        }
        let mut policy = Policy::new(roots, own, current_uid());
        policy.home = home.to_path_buf();
        policy.os = Os::Mac;
        Some(policy)
    }

    /// The Windows rules. `local` is `%LOCALAPPDATA%`; `roaming` is `%APPDATA%`.
    pub fn windows(roaming: &Path, local: &Path, temp: Option<&Path>, own: &[&str]) -> Option<Policy> {
        if !sane(roaming) || !sane(local) {
            return None;
        }
        let items = |p: PathBuf| Root::new(p, Shape::Items);
        let mut roots = vec![
            items(roaming.to_path_buf()),
            items(local.to_path_buf()),
            items(local.join("CrashDumps")),
            items(local.join("Microsoft").join("Windows").join("WER").join("ReportArchive")),
            items(local.join("Microsoft").join("Windows").join("WER").join("ReportQueue")),
        ];
        if let Some(temp) = temp.filter(|t| sane(t)) {
            roots.push(items(temp.to_path_buf()));
        }
        let mut policy = Policy::new(roots, own, None);
        policy.home = local.to_path_buf();
        policy.os = Os::Windows;
        Some(policy)
    }

    pub fn roots(&self) -> &[Root] {
        &self.roots
    }

    /// Whether the Cleaner must never act on this path, whatever the action.
    pub fn is_protected(&self, path: &Path) -> bool {
        self.check(path, Action::Trash).is_err() && self.check(path, Action::Delete).is_err()
    }

    /// Looks only at the path's text. The answer is the shape of the root it sits in.
    pub fn classify(&self, path: &Path) -> Result<Shape, Refusal> {
        if !path.is_absolute() {
            return Err(Refusal::NotAbsolute);
        }
        let text = path.to_string_lossy();
        if text.split(['/', '\\']).any(|part| part == ".." || part == ".") {
            return Err(Refusal::ParentReference);
        }
        let Some(parent) = path.parent() else { return Err(Refusal::ProtectedLocation) };
        let Some(root) = self.roots.iter().find(|r| same(&r.dir, parent)) else {
            // A root itself, or a folder that holds one, is a place that is never touched.
            let holds_a_root = self.roots.iter().any(|r| same(&r.dir, path) || starts_with(&r.dir, path));
            return Err(if holds_a_root { Refusal::ProtectedLocation } else { Refusal::OutsideAllowList });
        };
        let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if name.is_empty() || name.starts_with('.') || name.contains("com.apple.") {
            return Err(Refusal::ProtectedName);
        }
        let stem = SUFFIXES.iter().find_map(|s| name.strip_suffix(s)).unwrap_or(&name);
        if PROTECTED.contains(&name.as_str()) || PROTECTED.contains(&stem) {
            return Err(Refusal::ProtectedName);
        }
        let names = [name.as_str(), stem];
        if self.own.iter().any(|o| {
            names.iter().any(|n| *n == o.as_str() || n.starts_with(&format!("{o}.")) || n.starts_with(&format!("{o} ")))
        }) {
            return Err(Refusal::OwnData);
        }
        let right_kind = match root.shape {
            Shape::Apps => name.ends_with(".app"),
            Shape::Plists => name.ends_with(".plist"),
            Shape::Items | Shape::Bin => true,
        };
        if right_kind { Ok(root.shape) } else { Err(Refusal::WrongKind) }
    }

    /// [`classify`](Self::classify), and the action must suit the root: only what is in
    /// the Trash is ever deleted, and what is in the Trash is never "moved to the Trash".
    pub fn check(&self, path: &Path, action: Action) -> Result<(), Refusal> {
        let shape = self.classify(path)?;
        match (shape, action) {
            (Shape::Bin, Action::Delete) => Ok(()),
            (Shape::Bin, Action::Trash) | (_, Action::Delete) => Err(Refusal::WrongKind),
            _ => Ok(()),
        }
    }

    /// Whether the item belongs to somebody else (another user or the administrator), so
    /// that moving it to the Trash will need the administrator's password. Looks at the disk,
    /// never follows a link. `false` where the system has no such idea, or the item is gone.
    pub fn owned_by_other(&self, path: &Path) -> bool {
        let Some(uid) = self.uid else { return false };
        fs::symlink_metadata(path).ok().and_then(|m| owner(&m)).is_some_and(|o| o != uid)
    }

    /// The last gate, run immediately before removal: the path's text, then the disk. The
    /// root must be a real folder, the item must exist and belong to this user. The item
    /// itself may be a link (which is then all that goes); nothing is followed.
    pub fn authorize(&self, path: &Path, action: Action) -> Result<(), Refusal> {
        self.check(path, action)?;
        let parent = path.parent().ok_or(Refusal::ProtectedLocation)?;
        match fs::symlink_metadata(parent) {
            Ok(m) if m.file_type().is_symlink() => return Err(Refusal::SymlinkedParent),
            Ok(m) if !m.is_dir() => return Err(Refusal::SymlinkedParent),
            Ok(_) => {}
            Err(_) => return Err(Refusal::Gone),
        }
        let meta = fs::symlink_metadata(path).map_err(|_| Refusal::Gone)?;
        if let Some(uid) = self.uid
            && owner(&meta) != Some(uid)
        {
            return Err(Refusal::NotYours);
        }
        Ok(())
    }

    /// The gate for removal with the administrator's rights, run immediately before asking
    /// for the password. Stricter than [`authorize`](Self::authorize): the item must be a real
    /// file or folder (never a link) directly inside one of the allowed folders, whoever owns
    /// it, and System Integrity Protection or a lock flag must not guard it. Only moving to
    /// the Trash is ever done this way.
    pub fn authorize_elevated(&self, path: &Path) -> Result<(), Refusal> {
        self.check(path, Action::Trash)?;
        if is_sip_path(path) {
            return Err(Refusal::SystemProtected);
        }
        let parent = path.parent().ok_or(Refusal::ProtectedLocation)?;
        match fs::symlink_metadata(parent) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => return Err(Refusal::SymlinkedParent),
            Ok(_) => {}
            Err(_) => return Err(Refusal::Gone),
        }
        let meta = fs::symlink_metadata(path).map_err(|_| Refusal::Gone)?;
        if meta.file_type().is_symlink() {
            return Err(Refusal::IsLink);
        }
        let flags = protection_flags(path);
        if is_os_protected(flags) {
            return Err(Refusal::SystemProtected);
        }
        if is_user_locked(flags) {
            return Err(Refusal::Locked);
        }
        Ok(())
    }

    /// The gate for "Unlock and remove": like [`authorize_elevated`](Self::authorize_elevated),
    /// but the item must carry a lock its owner set, and no lock the system set. Says whether
    /// the item is the current user's (who may clear the flag without a password).
    pub fn authorize_unlock(&self, path: &Path) -> Result<bool, Refusal> {
        match self.authorize_elevated(path) {
            Err(Refusal::Locked) => {}
            Err(other) => return Err(other),
            Ok(()) => return Err(Refusal::WrongKind),
        }
        let meta = fs::symlink_metadata(path).map_err(|_| Refusal::Gone)?;
        Ok(self.uid.is_some() && owner(&meta) == self.uid)
    }
}

/// The system-wide folders, under `/Library`, that leftovers are looked for in.
const SYSTEM_ROOTS: &[(&str, Shape)] = &[
    ("Application Support", Shape::Items),
    ("Caches", Shape::Items),
    ("Logs", Shape::Items),
    ("Preferences", Shape::Plists),
    ("LaunchAgents", Shape::Plists),
    ("LaunchDaemons", Shape::Plists),
    ("PrivilegedHelperTools", Shape::Items),
];

/// A folder deep enough to be a real home or application-data folder.
fn sane(path: &Path) -> bool {
    path.is_absolute()
        && path.components().filter(|c| matches!(c, Component::Normal(_))).count() >= 2
        && !path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().trim_end_matches(['/', '\\']).to_lowercase()
}

fn same(a: &Path, b: &Path) -> bool {
    lower(a) == lower(b)
}

/// Whether `inner` lies below `outer`.
fn starts_with(inner: &Path, outer: &Path) -> bool {
    let (inner, outer) = (lower(inner), lower(outer));
    inner.len() > outer.len() && inner.starts_with(&outer) && matches!(inner.as_bytes()[outer.len()], b'/' | b'\\')
}

#[cfg(unix)]
pub(crate) fn owner(meta: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.uid())
}

#[cfg(not(unix))]
pub(crate) fn owner(_meta: &fs::Metadata) -> Option<u32> {
    None
}

/// The user running this program, where the system has such a thing.
#[cfg(unix)]
pub fn current_uid() -> Option<u32> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid takes no arguments, cannot fail and touches no memory.
    Some(unsafe { geteuid() })
}

#[cfg(not(unix))]
pub fn current_uid() -> Option<u32> {
    None
}

/// Whether a path looks like a macOS per-user temporary folder (`confstr` gives
/// `/var/folders/xx/yyyy/T/`). Anything else is not trusted as the temp root.
pub fn plausible_mac_temp(path: &Path) -> bool {
    let text = lower(path);
    (text.starts_with("/var/folders/") || text.starts_with("/private/var/folders/")) && text.ends_with("/t")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::cleaner::testing::Tree;

    #[cfg(unix)]
    fn policy(home: &Path) -> Policy {
        Policy::mac(home, Some(&home.join("tmp/T")), &["Mine", "sibling", "com.mine", "com.sibling", "mine."]).unwrap()
    }

    #[cfg(unix)]
    fn home() -> PathBuf {
        PathBuf::from("/Users/test")
    }

    #[cfg(unix)]
    fn ok(p: &Policy, path: &str) -> bool {
        p.check(Path::new(path), Action::Trash).is_ok()
    }

    #[cfg(unix)]
    #[test]
    fn allows_exact_children_of_the_roots() {
        let p = policy(&home());
        assert!(ok(&p, "/Users/test/Library/Caches/com.foo.Bar"));
        assert!(ok(&p, "/Users/test/Library/Application Support/Foo"));
        assert!(ok(&p, "/Users/test/Library/Preferences/com.foo.Bar.plist"));
        assert!(ok(&p, "/Users/test/Library/Preferences/ByHost/com.foo.Bar.1234.plist"));
        assert!(ok(&p, "/Applications/Foo.app"));
        assert!(ok(&p, "/Users/test/Applications/Foo.app"));
        assert!(ok(&p, "/Users/test/tmp/T/old-file"));
        assert!(ok(&p, "/Users/test/Library/Logs/DiagnosticReports/x.ips"));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_roots_and_their_parents() {
        let p = policy(&home());
        for path in [
            "/",
            "/System",
            "/System/Applications/Safari.app",
            "/Library",
            "/Library/Caches/foo",
            "/usr",
            "/usr/local/bin",
            "/bin",
            "/private",
            "/private/etc",
            "/Applications",
            "/Users/test",
            "/Users/test/Desktop",
            "/Users/test/Documents",
            "/Users/test/Downloads",
            "/Users/test/Movies",
            "/Users/test/Music",
            "/Users/test/Pictures",
            "/Users/test/Library",
            "/Users/test/Library/Mobile Documents",
            "/Users/test/Library/Keychains",
            "/Users/test/Library/Application Support",
            "/Users/test/Library/Preferences",
            "/Users/test/Library/Caches",
            "/Users/test/Library/Messages",
            "/Users/test/Library/Mail",
            "/Users/test/Library/Group Containers",
            "/Users/test/.Trash",
            "/Users/test/tmp/T",
            "/Users/test/Documents/report.txt",
            "/Users/test/Desktop/x",
            "/Users/test/Library/Mobile Documents/com~apple~CloudDocs",
            "/Users/test/Library/Keychains/login.keychain-db",
        ] {
            assert!(!ok(&p, path), "{path} must be refused");
            assert!(p.is_protected(Path::new(path)), "{path} must be protected");
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_deeper_paths() {
        let p = policy(&home());
        assert!(!ok(&p, "/Users/test/Library/Caches/com.foo.Bar/data"));
        assert!(!ok(&p, "/Users/test/Library/Application Support/Foo/notes.db"));
        assert!(!ok(&p, "/Applications/Foo.app/Contents"));
        assert!(!ok(&p, "/Users/test/Library/Logs/DiagnosticReports"));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_apple_items() {
        let p = policy(&home());
        assert!(!ok(&p, "/Users/test/Library/Caches/com.apple.Safari"));
        assert!(!ok(&p, "/Users/test/Library/Preferences/com.apple.finder.plist"));
        assert!(!ok(&p, "/Users/test/Library/Group Containers/group.com.apple.notes"));
        assert!(!ok(&p, "/Users/test/Library/Containers/com.apple.mail"));
        assert!(!ok(&p, "/Users/test/Library/Caches/COM.APPLE.thing"));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_own_data() {
        let p = policy(&home());
        for path in [
            "/Users/test/Library/Application Support/Mine",
            "/Users/test/Library/Application Support/sibling",
            "/Users/test/Library/Application Support/mine",
            "/Users/test/Library/Caches/com.mine.app",
            "/Users/test/Library/Caches/com.mine.app.panel",
            "/Users/test/Library/Preferences/com.mine.app.plist",
            "/Users/test/Library/Preferences/com.sibling.app.plist",
            "/Users/test/Library/Containers/com.mine.test",
            "/Applications/mine..app",
            "/Applications/sibling.app",
            "/Applications/mine. panel.app",
        ] {
            assert_eq!(p.classify(Path::new(path)), Err(Refusal::OwnData), "{path}");
        }
        // Names that merely start the same way are someone else's.
        assert!(ok(&p, "/Users/test/Library/Caches/minefoo"));
        assert!(ok(&p, "/Users/test/Library/Caches/siblings"));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_odd_paths() {
        let p = policy(&home());
        assert_eq!(p.classify(Path::new("Library/Caches/x")), Err(Refusal::NotAbsolute));
        assert_eq!(p.classify(Path::new("/Users/test/Library/Caches/../Documents")), Err(Refusal::ParentReference));
        assert_eq!(p.classify(Path::new("/Users/test/Library/Caches/./foo")), Err(Refusal::ParentReference));
        assert_eq!(p.classify(Path::new("/Users/test/Library/Caches/.hidden")), Err(Refusal::ProtectedName));
        assert_eq!(p.classify(Path::new("/Users/test/Library/Caches/.DS_Store")), Err(Refusal::ProtectedName));
        assert_eq!(p.classify(Path::new("")), Err(Refusal::NotAbsolute));
        assert_eq!(p.classify(Path::new("/Users/test/Library/Preferences/notaplist")), Err(Refusal::WrongKind));
        assert_eq!(p.classify(Path::new("/Applications/Utility")), Err(Refusal::WrongKind));
        assert_eq!(p.classify(Path::new("/Users/test2/Library/Caches/foo")), Err(Refusal::OutsideAllowList));
        assert_eq!(p.classify(Path::new("/Users/other/Library/Caches/foo")), Err(Refusal::OutsideAllowList));
    }

    #[cfg(unix)]
    #[test]
    fn actions_suit_their_roots() {
        let p = policy(&home());
        let bin = Path::new("/Users/test/.Trash/old.txt");
        assert_eq!(p.check(bin, Action::Delete), Ok(()));
        assert_eq!(p.check(bin, Action::Trash), Err(Refusal::WrongKind));
        let cache = Path::new("/Users/test/Library/Caches/com.foo.Bar");
        assert_eq!(p.check(cache, Action::Delete), Err(Refusal::WrongKind));
        assert_eq!(p.check(cache, Action::Trash), Ok(()));
        let app = Path::new("/Applications/Foo.app");
        assert_eq!(p.check(app, Action::Delete), Err(Refusal::WrongKind));
    }

    #[cfg(unix)]
    #[test]
    fn case_does_not_get_around_protection() {
        let p = policy(&home());
        assert!(!ok(&p, "/Users/test/library/caches/../x"));
        assert!(!ok(&p, "/Users/test/Library/Preferences/COM.APPLE.x.plist"));
        assert!(!ok(&p, "/USERS/TEST/DOCUMENTS"));
        assert!(!ok(&p, "/Users/test/Library/Application Support/MOBILE DOCUMENTS"));
    }

    #[cfg(unix)]
    #[test]
    fn a_silly_home_gives_no_policy() {
        assert!(Policy::mac(Path::new("/"), None, &[]).is_none());
        assert!(Policy::mac(Path::new("/Users"), None, &[]).is_none());
        assert!(Policy::mac(Path::new("relative/home"), None, &[]).is_none());
        assert!(Policy::mac(Path::new("/Users/x/../y"), None, &[]).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_temp_is_not_a_root() {
        let p = Policy::mac(&home(), Some(Path::new("/tmp")), &[]).unwrap();
        assert!(!ok(&p, "/tmp/foo"));
        assert!(plausible_mac_temp(Path::new("/var/folders/ab/cdef123/T/")));
        assert!(plausible_mac_temp(Path::new("/private/var/folders/ab/cdef123/T")));
        assert!(!plausible_mac_temp(Path::new("/var/folders/ab/cdef123/C")));
        assert!(!plausible_mac_temp(Path::new("/private")));
        assert!(!plausible_mac_temp(Path::new("/tmp")));
    }

    #[test]
    fn windows_rules() {
        // Paths as this system writes them: `/C/Users/...` here, `C:\Users\...` on Windows.
        fn native(s: &str) -> PathBuf {
            if cfg!(windows) {
                let rest = s.trim_start_matches('/');
                let (drive, tail) = rest.split_once('/').unwrap_or((rest, ""));
                PathBuf::from(format!("{drive}:\\{}", tail.replace('/', "\\")))
            } else {
                PathBuf::from(s)
            }
        }
        let p = Policy::windows(
            &native("/C/Users/t/AppData/Roaming"),
            &native("/C/Users/t/AppData/Local"),
            Some(&native("/C/Users/t/AppData/Local/Temp")),
            &["Mine", "sibling"],
        )
        .unwrap();
        let ok = |s: &str| p.check(&native(s), Action::Trash).is_ok();
        assert!(ok("/C/Users/t/AppData/Roaming/Slack"));
        assert!(ok("/C/Users/t/AppData/Local/Slack"));
        assert!(ok("/C/Users/t/AppData/Local/Temp/old.tmp"));
        assert!(ok("/C/Users/t/AppData/Local/CrashDumps/app.dmp"));
        assert!(ok("/C/Users/t/AppData/Local/Microsoft/Windows/WER/ReportArchive/x"));
        assert!(!ok("/C/Users/t/AppData/Local/Temp"));
        assert!(!ok("/C/Users/t/AppData/Local/Microsoft"));
        assert!(!ok("/C/Users/t/AppData/Roaming/Microsoft"));
        assert!(!ok("/C/Users/t/AppData/Local/Packages"));
        assert!(!ok("/C/Users/t/AppData/Local/MINE"));
        assert!(!ok("/C/Users/t/AppData/Roaming/sibling"));
        assert!(!ok("/C/Users/t/AppData"));
        assert!(!ok("/C/Users/t/Documents"));
        assert!(!ok("/C/Windows/Temp/x"));
        assert!(!ok("/C/Program Files/Slack"));
        assert!(!ok("/C/Users/t/AppData/Roaming/Slack/../../Documents"));
    }

    #[cfg(unix)]
    #[test]
    fn authorize_checks_the_disk() {
        let tree = Tree::new("authorize");
        let home = tree.home();
        let p = Policy::mac(&home, None, &[]).unwrap();
        let cache = tree.home_file("Library/Caches/com.foo.Bar/data", b"x");
        let cache = cache.parent().unwrap().to_path_buf();
        assert_eq!(p.authorize(&cache, Action::Trash), Ok(()));
        assert_eq!(p.authorize(&home.join("Library/Caches/com.gone.App"), Action::Trash), Err(Refusal::Gone));
        // Somebody else's.
        let strange = Policy::new(p.roots().to_vec(), &[], Some(current_uid().unwrap().wrapping_add(1)));
        assert_eq!(strange.authorize(&cache, Action::Trash), Err(Refusal::NotYours));
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        use std::os::unix::fs::symlink;
        let tree = Tree::new("links");
        let home = tree.home();
        let p = Policy::mac(&home, None, &[]).unwrap();
        let outside = tree.dir("outside/precious");
        tree.dir("home/Library/Caches");
        // A link inside a root may itself go; what it points at is not touched.
        let link = home.join("Library/Caches/com.foo.Link");
        symlink(&outside, &link).unwrap();
        assert_eq!(p.authorize(&link, Action::Trash), Ok(()));
        // A path through a link is not a direct child of any root.
        assert!(p.check(&link.join("precious"), Action::Trash).is_err());
        // A root that is really a link is refused.
        let real = tree.dir("elsewhere/Logs");
        std::fs::remove_dir_all(home.join("Library/Logs")).ok();
        symlink(&real, home.join("Library/Logs")).unwrap();
        tree.file("elsewhere/Logs/thing.log", b"x");
        assert_eq!(p.authorize(&home.join("Library/Logs/thing.log"), Action::Trash), Err(Refusal::SymlinkedParent));
    }

    #[cfg(unix)]
    fn system_policy(home: &Path) -> Policy {
        Policy::mac_with_system(home, None, &["Mine", "com.mine"]).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn system_folders_are_roots_only_with_the_system_policy() {
        let plain = policy(&home());
        let p = system_policy(&home());
        for path in [
            "/Library/Application Support/Foo",
            "/Library/Caches/com.foo.Bar",
            "/Library/Logs/Foo",
            "/Library/Preferences/com.foo.Bar.plist",
            "/Library/LaunchAgents/com.foo.Bar.plist",
            "/Library/LaunchDaemons/com.foo.Bar.helper.plist",
            "/Library/PrivilegedHelperTools/com.foo.Bar.helper",
        ] {
            assert!(!ok(&plain, path), "{path} is not allowed without the system policy");
            assert!(ok(&p, path), "{path}");
            assert!(p.is_system_wide(Path::new(path)));
        }
        assert!(!p.is_system_wide(Path::new("/Users/test/Library/Caches/foo")));
    }

    #[cfg(unix)]
    #[test]
    fn the_system_policy_keeps_everything_else_out() {
        let p = system_policy(&home());
        for path in [
            "/Library",
            "/Library/Application Support",
            "/Library/LaunchDaemons",
            "/Library/PrivilegedHelperTools",
            "/Library/Apple/foo",
            "/Library/Apple",
            "/Library/Extensions/Foo.kext",
            "/Library/Frameworks/Foo.framework",
            "/Library/Keychains/System.keychain",
            "/Library/Application Support/Foo/deeper",
            "/Library/Caches/com.apple.Safari",
            "/Library/LaunchDaemons/com.apple.foo.plist",
            "/Library/LaunchDaemons/notaplist",
            "/Library/Preferences/SystemConfiguration",
            "/Library/Application Support/Mine",
            "/Library/Caches/com.mine.app",
            "/Library/Caches/.hidden",
            "/Library/Caches/../Extensions/x",
            "/Library/Application Support/Apple",
            "/System/Library/Caches/x",
            "/usr/local/Caches/x",
        ] {
            assert!(!ok(&p, path), "{path} must be refused");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_last_gate_before_elevation_checks_the_disk() {
        let tree = Tree::new("elevated-gate");
        let home = tree.home();
        let p = Policy::mac(&home, None, &["Mine"]).unwrap();
        let cache = tree.home_file("Library/Caches/com.foo.Bar/data", b"x");
        let cache = cache.parent().unwrap().to_path_buf();
        assert_eq!(p.authorize_elevated(&cache), Ok(()));
        assert_eq!(p.authorize_elevated(&home.join("Library/Caches/com.gone.App")), Err(Refusal::Gone));
        // The text rules apply as before.
        assert!(p.authorize_elevated(&home.join("Documents")).is_err());
        assert!(p.authorize_elevated(&home.join("Library/Caches/com.apple.Safari")).is_err());
        assert_eq!(
            p.authorize_elevated(&cache.join("data")),
            Err(Refusal::OutsideAllowList),
            "only direct children, never what is inside"
        );
        assert!(p.authorize_elevated(Path::new("/System/Library/CoreServices")).is_err());
        assert_eq!(p.authorize_elevated(Path::new("/usr/bin/true")), Err(Refusal::OutsideAllowList));
    }

    #[cfg(unix)]
    #[test]
    fn elevation_refuses_links_and_swapped_folders() {
        use std::os::unix::fs::symlink;
        let tree = Tree::new("elevated-links");
        let home = tree.home();
        let p = Policy::mac(&home, None, &[]).unwrap();
        let outside = tree.dir("outside/precious");
        tree.dir("home/Library/Caches");
        let link = home.join("Library/Caches/com.foo.Link");
        symlink(&outside, &link).unwrap();
        assert_eq!(p.authorize_elevated(&link), Err(Refusal::IsLink));
        // The folder that should hold it is a link.
        tree.file("elsewhere/Logs/thing.log", b"x");
        std::fs::remove_dir_all(home.join("Library/Logs")).ok();
        symlink(tree.root().join("elsewhere/Logs"), home.join("Library/Logs")).unwrap();
        assert_eq!(p.authorize_elevated(&home.join("Library/Logs/thing.log")), Err(Refusal::SymlinkedParent));
    }

    #[cfg(unix)]
    #[test]
    fn failures_are_classified_from_the_disk() {
        let tree = Tree::new("diagnose");
        let p = Policy::mac(&tree.home(), None, &[]).unwrap();
        let file = tree.home_file("Library/Containers/com.foo.Bar/x", b"x");
        let container = file.parent().unwrap().to_path_buf();
        assert_eq!(p.diagnose(&container, Some(1), "Operation not permitted"), Reason::Privacy);
        assert_eq!(p.diagnose(&container, Some(2), "No such file"), Reason::Gone);
        assert_eq!(p.diagnose(&container, Some(16), "busy"), Reason::InUse);
        let cache = tree.home_file("Library/Caches/com.foo.Bar/x", b"x").parent().unwrap().to_path_buf();
        // The user's own, with nothing in the way on the disk: a password would not help.
        assert!(matches!(p.diagnose(&cache, Some(13), "Permission denied"), Reason::Other(_)));
        assert!(matches!(p.diagnose(&cache, None, "mystery"), Reason::Other(m) if m == "mystery"));
        // Somebody else's, whatever the number says.
        let theirs = Policy::new(p.roots().to_vec(), &[], current_uid().map(|u| u.wrapping_add(1)));
        assert_eq!(theirs.diagnose(&cache, None, "mystery"), Reason::NeedsAdmin);
    }
}
