//! Removing, with the policy checked again for every single item.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::access::{Reason, errno_of};
use super::safety::{Action, Policy, Refusal};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub path: PathBuf,
    /// As measured when it was found; only used for the report.
    pub size: u64,
    pub action: Action,
}

/// The one thing this crate cannot do by itself: put an item in the system's Trash.
/// Deleting what is already in the Trash is done here, with the standard library.
pub trait Remover {
    fn trash(&self, path: &Path) -> Result<(), RemoveError>;
}

/// What the system said when it would not remove something.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoveError {
    /// The error number, where the system gave one.
    pub errno: Option<i32>,
    pub message: String,
}

impl RemoveError {
    pub fn new(message: impl Into<String>) -> RemoveError {
        RemoveError { errno: None, message: message.into() }
    }

    pub fn with_errno(errno: Option<i32>, message: impl Into<String>) -> RemoveError {
        RemoveError { errno, message: message.into() }
    }
}

impl From<&str> for RemoveError {
    fn from(message: &str) -> RemoveError {
        RemoveError::new(message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    pub path: PathBuf,
    pub size: u64,
    pub action: Action,
}

/// One item that is still there, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub path: PathBuf,
    pub reason: Reason,
    /// As measured when it was found.
    pub size: u64,
    pub action: Action,
}

impl Failure {
    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub done: Vec<Done>,
    pub failed: Vec<Failure>,
    /// Items that were no longer there, which is not a failure (and counts as done).
    pub gone: Vec<PathBuf>,
    pub cancelled: bool,
    /// The administrator's password was asked for and the user said no.
    pub declined: bool,
    /// Items not looked at because the job was stopped.
    pub skipped: Vec<Request>,
}

impl Outcome {
    pub fn trashed_bytes(&self) -> u64 {
        self.sum(Action::Trash)
    }

    pub fn deleted_bytes(&self) -> u64 {
        self.sum(Action::Delete)
    }

    /// Everything that was asked for and is now gone: removed now, or already not there.
    pub fn resolved(&self) -> usize {
        self.done.len() + self.gone.len()
    }

    pub fn count(&self, action: Action) -> usize {
        self.done.iter().filter(|d| d.action == action).count()
    }

    fn sum(&self, action: Action) -> u64 {
        self.done.iter().filter(|d| d.action == action).map(|d| d.size).sum()
    }
}

/// Removes every request that passes [`Policy::authorize`] right now. A refused or failed
/// item never stops the others; `cancel` does (between items).
pub fn run(policy: &Policy, requests: &[Request], remover: &dyn Remover, cancel: &AtomicBool) -> Outcome {
    let mut outcome = Outcome::default();
    for (at, request) in requests.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            outcome.cancelled = true;
            outcome.skipped = requests[at..].to_vec();
            break;
        }
        let fail = |outcome: &mut Outcome, reason: Reason| {
            outcome.failed.push(Failure {
                path: request.path.clone(),
                reason,
                size: request.size,
                action: request.action,
            });
        };
        match policy.authorize(&request.path, request.action) {
            Ok(()) => {}
            Err(Refusal::Gone) => {
                outcome.gone.push(request.path.clone());
                continue;
            }
            Err(refusal) => {
                let reason = policy.refine(&request.path, reason_for(refusal));
                fail(&mut outcome, for_action(reason, request.action));
                continue;
            }
        }
        let result = match request.action {
            Action::Trash => remover.trash(&request.path),
            Action::Delete => delete(&request.path),
        };
        match result {
            // The disk is believed, not the call.
            Ok(()) if fs::symlink_metadata(&request.path).is_ok() => {
                let reason = Reason::Other("It is still there. The system did not say why.".to_owned());
                fail(&mut outcome, reason);
            }
            Ok(()) => {
                outcome.done.push(Done { path: request.path.clone(), size: request.size, action: request.action })
            }
            Err(error) => match policy.diagnose(&request.path, error.errno, &error.message) {
                Reason::Gone => outcome.gone.push(request.path.clone()),
                reason => fail(&mut outcome, for_action(reason, request.action)),
            },
        }
    }
    outcome
}

/// Emptying the Trash is never done with the administrator's rights, so for it "needs a
/// password" is a plain fact, not something that can be fixed with a button here.
fn for_action(reason: Reason, action: Action) -> Reason {
    match (reason, action) {
        (Reason::NeedsAdmin, Action::Delete) => Reason::Kept(
            "It belongs to another user or the administrator. Empty the Trash in Finder, which can ask for your password."
                .to_owned(),
        ),
        (reason, _) => reason,
    }
}

/// What a refusal by the gate is called in a report.
pub fn reason_for(refusal: Refusal) -> Reason {
    match refusal {
        Refusal::NotYours => Reason::NeedsAdmin,
        Refusal::SystemProtected => Reason::SystemProtected,
        Refusal::Locked => Reason::Locked,
        Refusal::Gone => Reason::Gone,
        other => Reason::Kept(other.text().to_owned()),
    }
}

/// Deletes a file, a link (not what it points to) or a folder with everything in it.
fn delete(path: &Path) -> Result<(), RemoveError> {
    let fail = |e: std::io::Error| RemoveError::with_errno(errno_of(&e), e.to_string());
    let meta = fs::symlink_metadata(path).map_err(fail)?;
    let result = if meta.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
    result.map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::testing::Tree;
    use std::cell::RefCell;

    /// Moves things into a folder of the test's own instead of the real Trash.
    struct FakeTrash(PathBuf, RefCell<Vec<PathBuf>>);

    impl Remover for FakeTrash {
        fn trash(&self, path: &Path) -> Result<(), RemoveError> {
            self.1.borrow_mut().push(path.to_path_buf());
            let fail = |e: std::io::Error| RemoveError::with_errno(e.raw_os_error(), e.to_string());
            fs::create_dir_all(&self.0).map_err(fail)?;
            fs::rename(path, self.0.join(path.file_name().unwrap())).map_err(fail)
        }
    }

    fn setup(name: &str) -> (Tree, Policy, FakeTrash) {
        let tree = Tree::new(name);
        let policy = Policy::mac(&tree.home(), Some(&tree.temp()), &["Mine"]).unwrap();
        let fake = FakeTrash(tree.root().join("fake-trash"), RefCell::new(Vec::new()));
        (tree, policy, fake)
    }

    fn request(path: PathBuf, action: Action) -> Request {
        Request { path, size: 1000, action }
    }

    #[test]
    fn moves_allowed_items_and_reports_them() {
        let (tree, policy, fake) = setup("remove-ok");
        let cache = tree.home_file("Library/Caches/com.foo.Bar/blob", b"x").parent().unwrap().to_path_buf();
        let plist = tree.home_file("Library/Preferences/com.foo.Bar.plist", b"x");
        let outcome = run(
            &policy,
            &[request(cache.clone(), Action::Trash), request(plist.clone(), Action::Trash)],
            &fake,
            &AtomicBool::new(false),
        );
        assert_eq!(outcome.done.len(), 2);
        assert!(outcome.failed.is_empty());
        assert_eq!(outcome.trashed_bytes(), 2000);
        assert!(!cache.exists() && !plist.exists());
    }

    #[test]
    fn protected_paths_are_refused_at_removal_time_even_when_requested() {
        let (tree, policy, fake) = setup("remove-refuse");
        let home = tree.home();
        let docs = tree.home_file("Documents/thesis.txt", b"precious");
        let own = tree.home_file("Library/Application Support/Mine/notes.db", b"mine");
        let apple = tree.home_file("Library/Caches/com.apple.Safari/x", b"x");
        let requests = [
            request(home.clone(), Action::Trash),
            request(home.join("Documents"), Action::Trash),
            request(docs.clone(), Action::Trash),
            request(own.parent().unwrap().to_path_buf(), Action::Trash),
            request(home.join("Library/Application Support"), Action::Trash),
            request(apple.parent().unwrap().to_path_buf(), Action::Trash),
            request(home.join("Library/Caches/../Documents"), Action::Trash),
            request(PathBuf::from("/"), Action::Trash),
            request(PathBuf::from("/System"), Action::Delete),
            request(PathBuf::from("/Applications"), Action::Trash),
        ];
        let outcome = run(&policy, &requests, &fake, &AtomicBool::new(false));
        assert!(outcome.done.is_empty());
        assert_eq!(outcome.failed.len(), requests.len());
        assert!(fake.1.borrow().is_empty(), "nothing may even reach the Trash mover");
        assert!(docs.exists() && own.exists() && apple.exists());
    }

    #[test]
    fn deleting_is_only_for_the_trash() {
        let (tree, policy, fake) = setup("remove-delete");
        let old = tree.home_file(".Trash/old.txt", b"x");
        let folder = tree.home_file(".Trash/folder/inner.txt", b"x").parent().unwrap().to_path_buf();
        let cache = tree.home_file("Library/Caches/com.foo.Bar/blob", b"x").parent().unwrap().to_path_buf();
        let outcome = run(
            &policy,
            &[
                request(old.clone(), Action::Delete),
                request(folder.clone(), Action::Delete),
                request(cache.clone(), Action::Delete),
                request(old.clone(), Action::Delete),
            ],
            &fake,
            &AtomicBool::new(false),
        );
        assert_eq!(outcome.count(Action::Delete), 2);
        assert_eq!(outcome.deleted_bytes(), 2000);
        assert_eq!(outcome.failed.len(), 1, "the cache may not be deleted, only trashed");
        assert_eq!(outcome.gone.len(), 1, "the second request for the same file finds it gone");
        assert!(!old.exists() && !folder.exists() && cache.exists());
    }

    #[test]
    fn one_failure_does_not_stop_the_rest() {
        let (tree, policy, fake) = setup("remove-partial");
        let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
        let b = tree.home_file("Library/Caches/com.foo.B/x", b"x").parent().unwrap().to_path_buf();
        let bad = tree.home().join("Library/Caches/com.apple.X");
        let outcome = run(
            &policy,
            &[request(a, Action::Trash), request(bad, Action::Trash), request(b, Action::Trash)],
            &fake,
            &AtomicBool::new(false),
        );
        assert_eq!(outcome.done.len(), 2);
        assert_eq!(outcome.failed.len(), 1);
    }

    #[test]
    fn cancel_stops_between_items() {
        let (tree, policy, fake) = setup("remove-cancel");
        let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
        let outcome = run(&policy, &[request(a.clone(), Action::Trash)], &fake, &AtomicBool::new(true));
        assert!(outcome.cancelled && outcome.done.is_empty() && a.exists());
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_link_leaves_its_target() {
        let (tree, policy, fake) = setup("remove-link");
        let target = tree.file("outside/keep.txt", b"keep");
        let link = tree.home().join(".Trash/link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let folder_link = tree.home().join(".Trash/dirlink");
        std::os::unix::fs::symlink(tree.root().join("outside"), &folder_link).unwrap();
        let outcome = run(
            &policy,
            &[request(link.clone(), Action::Delete), request(folder_link.clone(), Action::Delete)],
            &fake,
            &AtomicBool::new(false),
        );
        assert_eq!(outcome.done.len(), 2, "{:?}", outcome.failed);
        assert!(target.exists(), "what a link pointed at must survive");
        assert!(fs::symlink_metadata(&link).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_swapped_in_link_is_caught_by_the_last_check() {
        // The folder is a link by the time of removal: the item is gone from the allowed
        // place, and the real folder behind the link is not touched.
        let (tree, policy, fake) = setup("remove-swap");
        let victim = tree.file("elsewhere/Caches/com.foo.A/x", b"keep");
        let cache_root = tree.home().join("Library/Caches");
        std::os::unix::fs::symlink(tree.root().join("elsewhere/Caches"), &cache_root).unwrap();
        let outcome =
            run(&policy, &[request(cache_root.join("com.foo.A"), Action::Trash)], &fake, &AtomicBool::new(false));
        assert_eq!(outcome.failed.len(), 1);
        assert!(victim.exists());
    }

    /// Fails every request in a way the test chooses.
    #[cfg(unix)]
    struct Failing(RemoveError);

    #[cfg(unix)]
    impl Remover for Failing {
        fn trash(&self, _: &Path) -> Result<(), RemoveError> {
            Err(self.0.clone())
        }
    }

    // The error numbers and the macOS rules it checks exist only on Unix.
    #[cfg(unix)]
    #[test]
    fn failures_carry_their_class_size_and_action() {
        let (tree, policy, _) = setup("remove-classes");
        let container = tree.home_file("Library/Containers/com.foo.Bar/x", b"x").parent().unwrap().to_path_buf();
        let cache = tree.home_file("Library/Caches/com.foo.Bar/x", b"x").parent().unwrap().to_path_buf();
        let go = |error: RemoveError, path: &PathBuf| {
            run(&policy, &[request(path.clone(), Action::Trash)], &Failing(error), &AtomicBool::new(false))
        };
        let o = go(RemoveError::with_errno(Some(1), "Operation not permitted"), &container);
        assert_eq!(o.failed[0].reason, Reason::Privacy);
        assert_eq!((o.failed[0].size, o.failed[0].action), (1000, Action::Trash));
        // The user's own folder with nothing in the way: the password is not offered.
        let o = go(RemoveError::with_errno(Some(13), "Permission denied"), &cache);
        assert!(matches!(o.failed[0].reason, Reason::Other(_)));
        let o = go(RemoveError::with_errno(Some(16), "Resource busy"), &cache);
        assert_eq!(o.failed[0].reason, Reason::InUse);
        let o = go(RemoveError::new("The disk is on fire."), &cache);
        assert_eq!(o.failed[0].reason, Reason::Other("The disk is on fire.".into()));
        // Gone by the time it was tried: done, not failed.
        let o = go(RemoveError::with_errno(Some(2), "No such file"), &cache);
        assert!(o.failed.is_empty() && o.gone == vec![cache.clone()]);
        // What the gate refuses is "kept", and what is not the user's needs a password.
        let o = run(
            &policy,
            &[request(tree.home().join("Documents"), Action::Trash)],
            &Failing(RemoveError::new("x")),
            &AtomicBool::new(false),
        );
        assert!(matches!(o.failed[0].reason, Reason::Kept(_)));
    }

    #[test]
    fn a_stopped_run_lists_what_it_did_not_reach() {
        let (tree, policy, fake) = setup("remove-unreached");
        let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
        let b = tree.home_file("Library/Caches/com.foo.B/x", b"x").parent().unwrap().to_path_buf();
        let o = run(
            &policy,
            &[request(a, Action::Trash), request(b.clone(), Action::Trash)],
            &fake,
            &AtomicBool::new(true),
        );
        assert!(o.cancelled && o.skipped.len() == 2 && o.done.is_empty() && b.exists());
    }

    #[cfg(unix)]
    #[test]
    fn items_owned_by_someone_else_are_reported_as_needing_a_password() {
        let (tree, policy, fake) = setup("remove-theirs");
        let cache = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
        let strange =
            Policy::new(policy.roots().to_vec(), &[], Some(crate::cleaner::current_uid().unwrap().wrapping_add(1)));
        let o = run(&strange, &[request(cache.clone(), Action::Trash)], &fake, &AtomicBool::new(false));
        assert_eq!(o.failed[0].reason, Reason::NeedsAdmin);
        assert!(fake.1.borrow().is_empty() && cache.exists(), "not even tried without the password");
    }
}
