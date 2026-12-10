//! What stands between this program and an item, found out **before** anything is tried, by
//! looking only. It is what keeps the Cleaner from offering what can never work, and from
//! asking for a password where a password cannot help.
//!
//! On a Mac the system says which kind of "no" it is. Ordinary file permissions answer
//! `EACCES` (the administrator may pass them). macOS's own protections (privacy, data
//! vaults, System Integrity Protection) answer `EPERM`, and the administrator is refused
//! like anybody else.

use std::fs;
use std::io;
use std::path::Path;

use super::access::{
    Access, Os, Reason, is_app_bundle, is_os_protected, is_sip_path, is_user_locked, protection_flags,
};
use super::safety::{Policy, owner};

/// The two questions asked of the disk. Faked in tests, to stand in for macOS refusing.
pub trait Disk: Send + Sync {
    /// Reads a folder's names, and nothing else.
    fn list(&self, dir: &Path) -> io::Result<()>;
    /// Whether this user may change what is at `path`, as `access(2)` answers. Changes nothing.
    fn may_write(&self, path: &Path) -> io::Result<()>;
}

pub struct RealDisk;

impl Disk for RealDisk {
    fn list(&self, dir: &Path) -> io::Result<()> {
        fs::read_dir(dir).map(|_| ())
    }

    #[cfg(unix)]
    fn may_write(&self, path: &Path) -> io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        unsafe extern "C" {
            fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
        }
        const W_OK: i32 = 2;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the string is terminated and outlives the call, which only reads it.
        if unsafe { access(path.as_ptr(), W_OK) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    #[cfg(not(unix))]
    fn may_write(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// This program may move it by itself.
    Open,
    /// Only ownership or file permissions are in the way: the administrator may move it.
    Password,
    /// macOS keeps it private. Only Full Disk Access helps; a password does not.
    FullDiskAccess,
    /// A flag its owner set. It can be unlocked, one item at a time.
    Locked,
    /// Nothing here can remove it. It is not offered and not counted.
    Never,
}

const EPERM: i32 = 1;

fn refused_by_macos(result: io::Result<()>) -> bool {
    result.is_err_and(|e| e.raw_os_error() == Some(EPERM))
}

fn needs_permission(result: io::Result<()>) -> bool {
    result.is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied && e.raw_os_error() != Some(EPERM))
}

/// Folders of other apps' private data. macOS asks about them, or refuses, on any look
/// inside, so without Full Disk Access they are not even looked into.
pub fn is_app_data(path: &Path, home: &Path) -> bool {
    ["Containers", "Group Containers", "Application Scripts"].iter().any(|folder| {
        let folder = home.join("Library").join(folder);
        path.parent() == Some(folder.as_path())
    })
}

impl Policy {
    /// Looks at one item (never following a link) and says what it would take to move it to
    /// the Trash. What failed before (see [`Policy::remembering`]) is taken into account.
    pub fn gate(&self, path: &Path) -> Gate {
        let granted = self.access() == Access::Granted;
        match self.remembered(path) {
            Some(Reason::SystemProtected | Reason::Kept(_)) => return Gate::Never,
            Some(Reason::Privacy) if !granted => return Gate::FullDiskAccess,
            _ => {}
        }
        if self.os() != Os::Mac {
            return Gate::Open;
        }
        let Ok(meta) = fs::symlink_metadata(path) else { return Gate::Open };
        let flags = protection_flags(path);
        if is_sip_path(path) || is_os_protected(flags) {
            return Gate::Never;
        }
        if is_user_locked(flags) {
            return Gate::Locked;
        }
        if is_app_data(path, self.home()) && !granted {
            return Gate::FullDiskAccess;
        }
        let disk = self.disk();
        let private = if granted { Gate::Never } else { Gate::FullDiskAccess };
        let folder = meta.is_dir();
        // For an app, macOS's "App Management" is not something that can be asked about.
        if folder
            && !is_app_bundle(path, self.home())
            && (refused_by_macos(disk.list(path)) || refused_by_macos(disk.may_write(path)))
        {
            return private;
        }
        let Some(parent) = path.parent() else { return Gate::Never };
        if refused_by_macos(disk.may_write(parent)) {
            return private;
        }
        let theirs = self.uid().is_some_and(|me| owner(&meta).is_some_and(|o| o != me));
        // Moving a folder to another folder needs the right to change the folder itself.
        let blocked = needs_permission(disk.may_write(parent)) || (folder && needs_permission(disk.may_write(path)));
        if theirs || blocked || self.sticky(parent, &meta) {
            // A link is never moved with the administrator's rights.
            return if meta.file_type().is_symlink() { Gate::Never } else { Gate::Password };
        }
        Gate::Open
    }

    /// In a folder with the "sticky" bit, only the owner of an item (or of the folder) may
    /// move it.
    #[cfg(unix)]
    fn sticky(&self, parent: &Path, item: &fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Some(me) = self.uid() else { return false };
        fs::symlink_metadata(parent).is_ok_and(|p| p.mode() & 0o1000 != 0 && p.uid() != me && item.uid() != me)
    }

    #[cfg(not(unix))]
    fn sticky(&self, _parent: &Path, _item: &fs::Metadata) -> bool {
        false
    }

    /// "It needs the password" is said only where the password can help. Anything else is
    /// called what it is.
    pub fn refine(&self, path: &Path, reason: Reason) -> Reason {
        if reason != Reason::NeedsAdmin || self.os() != Os::Mac {
            return reason;
        }
        match self.gate(path) {
            Gate::Password | Gate::Open => Reason::NeedsAdmin,
            Gate::FullDiskAccess => Reason::Privacy,
            Gate::Locked => Reason::Locked,
            Gate::Never => self.remembered(path).cloned().unwrap_or(Reason::SystemProtected),
        }
    }
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use crate::cleaner::testing::Tree;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// macOS refusing the paths whose name contains "private", as a data vault does.
    pub(crate) struct Vault;

    impl Disk for Vault {
        fn list(&self, dir: &Path) -> io::Result<()> {
            if dir.to_string_lossy().contains("private-") {
                return Err(io::Error::from_raw_os_error(EPERM));
            }
            RealDisk.list(dir)
        }

        fn may_write(&self, path: &Path) -> io::Result<()> {
            if path.file_name().is_some_and(|n| n.to_string_lossy().contains("private-")) {
                return Err(io::Error::from_raw_os_error(EPERM));
            }
            RealDisk.may_write(path)
        }
    }

    fn folder(tree: &Tree, relative: &str) -> PathBuf {
        tree.home_file(&format!("{relative}/blob"), b"x").parent().unwrap().to_path_buf()
    }

    fn mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn ordinary_items_are_open_and_permissions_need_the_password() {
        let tree = Tree::new("gate-modes");
        let policy = Policy::mac(&tree.home(), None, &[]).unwrap();
        let plain = folder(&tree, "Library/Caches/com.foo.Plain");
        let read_only = folder(&tree, "Library/Caches/com.foo.ReadOnly");
        let inside = folder(&tree, "Library/Logs/inside");
        assert_eq!(policy.gate(&plain), Gate::Open);
        mode(&read_only, 0o555);
        mode(inside.parent().unwrap(), 0o555);
        assert_eq!(policy.gate(&read_only), Gate::Password, "a folder that may not be changed");
        assert_eq!(policy.gate(&inside), Gate::Password, "in a folder that may not be changed");
        mode(&read_only, 0o755);
        mode(inside.parent().unwrap(), 0o755);
        // Somebody else's.
        let strange = Policy::new(policy.roots().to_vec(), &[], policy.uid().map(|u| u + 1));
        assert_eq!(strange.gate(&plain), Gate::Password);
    }

    #[test]
    fn what_macos_keeps_private_never_asks_for_a_password() {
        let tree = Tree::new("gate-vault");
        let base = || Policy::mac(&tree.home(), None, &[]).unwrap().with_disk(Arc::new(Vault));
        let vault = folder(&tree, "Library/Caches/private-vault");
        let container = folder(&tree, "Library/Containers/com.foo.Bar");
        assert_eq!(base().gate(&vault), Gate::FullDiskAccess);
        assert_eq!(base().gate(&container), Gate::FullDiskAccess);
        // With Full Disk Access it still says no: then nothing will do it.
        let granted = base().with_access(Access::Granted);
        assert_eq!(granted.gate(&vault), Gate::Never);
        assert_eq!(granted.gate(&container), Gate::Open);
        assert_eq!(base().refine(&vault, Reason::NeedsAdmin), Reason::Privacy);
        assert_eq!(granted.refine(&vault, Reason::NeedsAdmin), Reason::SystemProtected);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_lock_the_owner_set_is_its_own_kind() {
        let tree = Tree::new("gate-uchg");
        let policy = Policy::mac(&tree.home(), None, &[]).unwrap();
        let file = tree.home_file("Library/Logs/locked.log", b"x");
        let chflags = |flag: &str| {
            assert!(std::process::Command::new("/usr/bin/chflags").arg(flag).arg(&file).status().unwrap().success())
        };
        chflags("uchg");
        let gate = policy.gate(&file);
        chflags("nouchg");
        assert_eq!(gate, Gate::Locked);
    }
}
