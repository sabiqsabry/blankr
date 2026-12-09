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
        let path = self.0.join(relative);
        fs::create_dir_all(&path).unwrap();
        path
    }

    /// A file under the tree (made with its folders), `relative` to the tree's root.
    pub fn file(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(relative);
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
        fs::File::open(path).unwrap().set_modified(when).unwrap();
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
