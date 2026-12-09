//! Fake `Library`-shaped trees for tests, kept inside the project's `target` folder.

// Some helpers are used only by tests that run on Unix.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT: AtomicU32 = AtomicU32::new(0);

pub struct Tree(PathBuf);

impl Tree {
    pub fn new(name: &str) -> Tree {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/cleaner-tests").join(format!(
            "{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home/Library")).unwrap();
        fs::create_dir_all(root.join("home/.Trash")).unwrap();
        fs::create_dir_all(root.join("home/tmp/T")).unwrap();
        Tree(root.canonicalize().unwrap())
    }

    pub fn root(&self) -> &Path {
        &self.0
    }

    pub fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    pub fn temp(&self) -> PathBuf {
        self.0.join("home/tmp/T")
    }

    pub fn dir(&self, relative: &str) -> PathBuf {
        let path = self.0.join(native(relative));
        fs::create_dir_all(&path).unwrap();
        path
    }

    /// A file under the tree (made with its folders), `relative` to the tree's root.
    pub fn file(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(native(relative));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    /// A file under the fake home.
    pub fn home_file(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        self.file(&format!("home/{relative}"), bytes)
    }

    /// Sets a file's or folder's modification time to `days` ago (not what is inside it).
    pub fn age(&self, path: &Path, days: u64) {
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86_400 + 60);
        open_for_times(path).set_modified(when).unwrap();
    }
}

/// `relative` written with `/` (as the tests do) in the system's own separator, so that
/// every path built from it compares equal to the ones the program builds with `join`.
fn native(relative: &str) -> PathBuf {
    relative.split('/').collect()
}

/// A handle that can change the times of a file or a folder. Windows refuses to open a
/// folder without the backup-semantics flag, and changing times needs write access.
#[cfg(windows)]
fn open_for_times(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).unwrap()
}

#[cfg(not(windows))]
fn open_for_times(path: &Path) -> fs::File {
    fs::File::open(path).unwrap()
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
