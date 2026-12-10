//! The whole cleanup as one flow, with at most one password prompt.
//!
//! 1. **Removing**: everything that can be moved to the Trash without extra rights is moved.
//! 2. **Needs the password**: of what failed, the items that need the administrator (and that
//!    the confirmation announced) are collected.
//! 3. **Authenticating**: if there are any and the user has not stopped the job, the system
//!    is asked once for all of them (its own dialog; this program never sees the password).
//!    What it removes is added to the same [`Outcome`], so there is one merged report.
//!
//! Declining the dialog leaves those items "still here", waiting for a password, with the
//! retry offered. Stopping the job asks nothing.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::access::Reason;
use super::access::clear_user_lock;
use super::elevate::{Elevator, escalate, send};
use super::remove::{Done, Failure, Outcome, Remover, Request, reason_for, run};
use super::safety::{Action, Policy};

/// Where the flow is, for the screen to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Moving what needs no password.
    Removing,
    /// About to ask the system for the password for this many items.
    Authenticating(usize),
}

/// Runs the flow described above. `announced` says which items the confirmation told the
/// user would need the password; only those are ever sent (the rest wait for their button).
pub fn clean(
    policy: &Policy,
    requests: &[Request],
    remover: &dyn Remover,
    elevator: &dyn Elevator,
    cancel: &AtomicBool,
    announced: &dyn Fn(&Path) -> bool,
    on_phase: &mut dyn FnMut(Phase),
) -> Outcome {
    on_phase(Phase::Removing);
    let outcome = run(policy, requests, remover, cancel);
    let waiting = outcome.failed.iter().filter(|f| asks_for_password(f) && announced(&f.path)).count();
    if waiting == 0 || outcome.cancelled {
        return outcome;
    }
    on_phase(Phase::Authenticating(waiting));
    escalate(policy, outcome, elevator, cancel, announced)
}

/// The user pressed "Remove with password": only these items, all of them, in one prompt.
pub fn authenticate(
    policy: &Policy,
    failed: Vec<Failure>,
    elevator: &dyn Elevator,
    cancel: &AtomicBool,
    on_phase: &mut dyn FnMut(Phase),
) -> Outcome {
    let waiting = failed.iter().filter(|f| asks_for_password(f)).count();
    if waiting > 0 {
        on_phase(Phase::Authenticating(waiting));
    }
    escalate(policy, Outcome { failed, ..Outcome::default() }, elevator, cancel, &|_| true)
}

/// "Unlock and remove": for the items the user confirmed one by one (all `Reason::Locked`),
/// clears the flags **the owner** set (`uchg`, `uappnd`; never a system flag) and
/// moves the item to the Trash. The user's own items need no password; items of another owner
/// go through the one password step with the unlock switched on for exactly those. Anything
/// else in `failed` is returned untouched, and every item is gated again first.
pub fn unlock_and_clean(
    policy: &Policy,
    failed: Vec<Failure>,
    remover: &dyn Remover,
    elevator: &dyn Elevator,
    cancel: &AtomicBool,
) -> Outcome {
    let (locked, rest): (Vec<Failure>, Vec<Failure>) =
        failed.into_iter().partition(|f| f.reason == Reason::Locked && f.action == Action::Trash);
    let mut outcome = Outcome { failed: rest, ..Outcome::default() };
    let mut for_admin: Vec<(Failure, bool)> = Vec::new();
    for mut failure in locked {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            outcome.cancelled = true;
            outcome.failed.push(failure);
            continue;
        }
        match policy.authorize_unlock(&failure.path) {
            Err(super::safety::Refusal::Gone) => outcome.gone.push(failure.path),
            Err(refusal) => {
                failure.reason = reason_for(refusal);
                outcome.failed.push(failure);
            }
            Ok(false) => for_admin.push((failure, true)),
            Ok(true) => {
                let result = clear_user_lock(&failure.path).map_err(super::remove::RemoveError::new).and_then(|()| {
                    // The flags are cleared: a plain move, gated once more.
                    policy
                        .authorize(&failure.path, Action::Trash)
                        .map_err(|r| super::remove::RemoveError::new(r.text()))
                        .and_then(|()| remover.trash(&failure.path))
                });
                match result {
                    Ok(()) => outcome.done.push(Done { path: failure.path, size: failure.size, action: Action::Trash }),
                    Err(error) => match policy.diagnose(&failure.path, error.errno, &error.message) {
                        Reason::Gone => outcome.gone.push(failure.path),
                        reason => {
                            failure.reason = reason;
                            outcome.failed.push(failure);
                        }
                    },
                }
            }
        }
    }
    if for_admin.is_empty() || outcome.cancelled {
        outcome.failed.extend(for_admin.into_iter().map(|(f, _)| f));
        return outcome;
    }
    send(policy, outcome, for_admin, elevator, cancel)
}

/// Whether the item failed for want of the password and may be sent for it.
fn asks_for_password(failure: &Failure) -> bool {
    failure.reason == Reason::NeedsAdmin && failure.action == Action::Trash
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::cleaner::elevate::{ElevationError, Refused};
    use crate::cleaner::remove::{RemoveError, Request};
    use crate::cleaner::safety::current_uid;
    use crate::cleaner::testing::Tree;
    use std::cell::RefCell;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    /// Moves into a folder of the test's own.
    struct Trash(PathBuf);

    impl Remover for Trash {
        fn trash(&self, path: &Path) -> Result<(), RemoveError> {
            let fail = |e: std::io::Error| RemoveError::with_errno(e.raw_os_error(), e.to_string());
            fs::create_dir_all(&self.0).map_err(fail)?;
            fs::rename(path, self.0.join(path.file_name().unwrap())).map_err(fail)
        }
    }

    struct Prompt {
        trash: PathBuf,
        answer: Result<(), ElevationError>,
        asked: RefCell<Vec<Vec<PathBuf>>>,
    }

    impl Elevator for Prompt {
        fn trash_with_password(&self, paths: &[PathBuf]) -> Result<Refused, ElevationError> {
            self.asked.borrow_mut().push(paths.to_vec());
            if self.answer.is_ok() {
                fs::create_dir_all(&self.trash).unwrap();
                for p in paths {
                    fs::rename(p, self.trash.join(p.file_name().unwrap())).unwrap();
                }
            }
            self.answer.clone().map(|()| Refused::new())
        }
    }

    /// Items named "root-*" belong to somebody else, as far as this policy is concerned.
    struct World {
        tree: Tree,
        policy: Policy,
        mine: PathBuf,
        theirs: PathBuf,
        also_theirs: PathBuf,
    }

    fn world(name: &str) -> World {
        let tree = Tree::new(name);
        let base = Policy::mac(&tree.home(), None, &["Mine"]).unwrap();
        let mine = tree.home_file("Library/Caches/com.foo.Mine/x", b"x").parent().unwrap().to_path_buf();
        let theirs = tree.home_file("Library/Caches/com.foo.Theirs/x", b"x").parent().unwrap().to_path_buf();
        let also_theirs = tree.home_file("Library/Logs/old.log", b"x");
        // Everything is ours on disk; make the policy believe the "Theirs" items are not by
        // asking for a different owner for the whole policy and then trashing "Mine" by hand.
        let policy = Policy::new(base.roots().to_vec(), &["Mine"], current_uid().map(|u| u.wrapping_add(1)));
        World { tree, policy, mine, theirs, also_theirs }
    }

    fn requests(list: &[&PathBuf]) -> Vec<Request> {
        list.iter().map(|p| Request { path: (*p).clone(), size: 100, action: Action::Trash }).collect()
    }

    fn prompt(w: &World, answer: Result<(), ElevationError>) -> Prompt {
        Prompt { trash: w.tree.root().join("admin-trash"), answer, asked: RefCell::new(Vec::new()) }
    }

    #[test]
    fn first_pass_then_one_prompt_then_one_merged_report() {
        let w = world("flow-merged");
        let (fake, admin) = (Trash(w.tree.root().join("trash")), prompt(&w, Ok(())));
        let mut phases = Vec::new();
        // The policy thinks every item is somebody else's, so all of them fail the first pass.
        let outcome = clean(
            &w.policy,
            &requests(&[&w.mine, &w.theirs, &w.also_theirs]),
            &fake,
            &admin,
            &AtomicBool::new(false),
            &|_| true,
            &mut |p| phases.push(p),
        );
        assert_eq!(phases, vec![Phase::Removing, Phase::Authenticating(3)]);
        assert_eq!(admin.asked.borrow().len(), 1, "one prompt for everything");
        assert_eq!(admin.asked.borrow()[0].len(), 3);
        assert_eq!(outcome.done.len(), 3);
        assert!(outcome.failed.is_empty() && !outcome.declined && !outcome.cancelled);
        assert!(!w.mine.exists() && !w.theirs.exists() && !w.also_theirs.exists());
    }

    #[test]
    fn nothing_is_asked_when_nothing_needs_it() {
        let w = world("flow-quiet");
        // Our own policy (right owner): everything goes in the first pass.
        let policy = Policy::mac(&w.tree.home(), None, &["Mine"]).unwrap();
        let (fake, admin) = (Trash(w.tree.root().join("trash")), prompt(&w, Ok(())));
        let mut phases = Vec::new();
        let outcome = clean(
            &policy,
            &requests(&[&w.mine, &w.theirs]),
            &fake,
            &admin,
            &AtomicBool::new(false),
            &|_| true,
            &mut |p| phases.push(p),
        );
        assert_eq!(phases, vec![Phase::Removing]);
        assert!(admin.asked.borrow().is_empty());
        assert_eq!(outcome.done.len(), 2);
    }

    #[test]
    fn only_what_the_confirmation_announced_is_sent() {
        let w = world("flow-announced");
        let (fake, admin) = (Trash(w.tree.root().join("trash")), prompt(&w, Ok(())));
        let theirs = w.theirs.clone();
        let outcome = clean(
            &w.policy,
            &requests(&[&w.mine, &w.theirs]),
            &fake,
            &admin,
            &AtomicBool::new(false),
            &|p| p == theirs,
            &mut |_| {},
        );
        assert_eq!(admin.asked.borrow()[0], vec![w.theirs.clone()]);
        assert_eq!(outcome.done.len(), 1);
        assert_eq!(outcome.failed.len(), 1, "the unannounced one waits for its own button");
        assert_eq!(outcome.failed[0].reason, Reason::NeedsAdmin);
        assert!(w.mine.exists());
    }

    #[test]
    fn cancelling_the_prompt_keeps_the_items_waiting_with_the_retry_open() {
        let w = world("flow-declined");
        let (fake, admin) = (Trash(w.tree.root().join("trash")), prompt(&w, Err(ElevationError::Declined)));
        let outcome = clean(
            &w.policy,
            &requests(&[&w.mine, &w.theirs]),
            &fake,
            &admin,
            &AtomicBool::new(false),
            &|_| true,
            &mut |_| {},
        );
        assert!(outcome.declined && outcome.done.is_empty());
        assert_eq!(outcome.failed.len(), 2);
        assert!(outcome.failed.iter().all(|f| f.reason == Reason::NeedsAdmin));
        assert!(w.mine.exists() && w.theirs.exists());
        // Pressing "Remove with password" later asks again, once, for exactly these.
        let again = prompt(&w, Ok(()));
        let outcome = authenticate(&w.policy, outcome.failed, &again, &AtomicBool::new(false), &mut |_| {});
        assert_eq!(again.asked.borrow()[0].len(), 2);
        assert_eq!(outcome.done.len(), 2);
        assert!(outcome.failed.is_empty() && !outcome.declined);
    }

    #[test]
    fn stopping_the_job_asks_nothing() {
        let w = world("flow-stopped");
        let (fake, admin) = (Trash(w.tree.root().join("trash")), prompt(&w, Ok(())));
        let stop = AtomicBool::new(false);
        stop.store(true, Ordering::Relaxed);
        let mut phases = Vec::new();
        let outcome = clean(&w.policy, &requests(&[&w.mine]), &fake, &admin, &stop, &|_| true, &mut |p| phases.push(p));
        assert!(outcome.cancelled);
        assert!(admin.asked.borrow().is_empty());
        assert_eq!(phases, vec![Phase::Removing]);
        assert!(w.mine.exists());
    }

    #[test]
    fn a_wrong_answer_from_the_system_is_not_believed() {
        let w = world("flow-liar");
        struct Liar;
        impl Elevator for Liar {
            fn trash_with_password(&self, _: &[PathBuf]) -> Result<Refused, ElevationError> {
                Ok(Refused::new())
            }
        }
        let fake = Trash(w.tree.root().join("trash"));
        let outcome =
            clean(&w.policy, &requests(&[&w.mine]), &fake, &Liar, &AtomicBool::new(false), &|_| true, &mut |_| {});
        assert!(outcome.done.is_empty());
        assert_eq!(outcome.failed.len(), 1);
        assert!(matches!(outcome.failed[0].reason, Reason::Other(_)), "{:?}", outcome.failed[0].reason);
    }

    #[test]
    fn emptying_the_trash_never_asks_for_a_password() {
        let w = world("flow-delete");
        let old = w.tree.home_file(".Trash/old.txt", b"x");
        let admin = prompt(&w, Ok(()));
        let request = [Request { path: old.clone(), size: 5, action: Action::Delete }];
        let outcome = clean(
            &w.policy,
            &request,
            &Trash(w.tree.root().join("trash")),
            &admin,
            &AtomicBool::new(false),
            &|_| true,
            &mut |_| {},
        );
        assert!(admin.asked.borrow().is_empty() && old.exists());
        assert!(matches!(outcome.failed[0].reason, Reason::Kept(_)), "a plain fact, not a button");
    }

    // "Unlock and remove" runs the user's own `chflags` on a real file: Mac only.
    #[cfg(target_os = "macos")]
    mod unlock {
        use super::*;
        use crate::cleaner::elevate::{ElevatedItem, ItemReport, Verdict};
        use std::process::Command;

        fn chflags(flag: &str, path: &Path) {
            assert!(Command::new("/usr/bin/chflags").arg(flag).arg(path).status().unwrap().success());
        }

        fn locked(path: &Path) -> Failure {
            Failure { path: path.to_path_buf(), reason: Reason::Locked, size: 10, action: Action::Trash }
        }

        struct Spy(RefCell<Vec<Vec<ElevatedItem>>>);

        impl Elevator for Spy {
            fn trash_with_password(&self, _: &[PathBuf]) -> Result<Refused, ElevationError> {
                panic!("the plain call is not used for unlocking")
            }

            fn trash_items(&self, items: &[ElevatedItem]) -> Result<Vec<ItemReport>, ElevationError> {
                self.0.borrow_mut().push(items.to_vec());
                for i in items {
                    chflags("nouchg", &i.path);
                    fs::rename(&i.path, i.path.with_extension("moved")).unwrap();
                }
                Ok(items
                    .iter()
                    .map(|i| ItemReport { path: i.path.clone(), verdict: Verdict::Moved { note: None } })
                    .collect())
            }
        }

        #[test]
        fn the_users_own_locked_item_is_unlocked_and_moved_without_a_password() {
            let w = world("flow-unlock-mine");
            let policy = Policy::mac(&w.tree.home(), None, &["Mine"]).unwrap();
            let item = w.tree.home_file("Library/Caches/com.foo.Locked/x", b"x").parent().unwrap().to_path_buf();
            let plain = w.tree.home_file("Library/Caches/com.foo.Other/x", b"x").parent().unwrap().to_path_buf();
            chflags("uchg", &item);
            let spy = Spy(RefCell::new(Vec::new()));
            let waiting = Failure { reason: Reason::InUse, ..locked(&plain) };
            let outcome = unlock_and_clean(
                &policy,
                vec![locked(&item), waiting.clone()],
                &Trash(w.tree.root().join("trash")),
                &spy,
                &AtomicBool::new(false),
            );
            assert!(spy.0.borrow().is_empty(), "no password for the user's own item");
            assert_eq!(outcome.done.len(), 1);
            assert!(!item.exists() && w.tree.root().join("trash/com.foo.Locked").exists());
            assert_eq!(outcome.failed, vec![waiting], "what was not locked is returned as it was");
        }

        #[test]
        fn another_owners_locked_item_goes_through_the_password_step_with_the_unlock_switched_on() {
            let w = world("flow-unlock-theirs");
            // This policy believes everything belongs to somebody else.
            let item = w.tree.home_file("Library/Caches/com.foo.Locked/x", b"x").parent().unwrap().to_path_buf();
            let other = w.tree.home_file("Library/Caches/com.foo.Plain/x", b"x").parent().unwrap().to_path_buf();
            chflags("uchg", &item);
            let spy = Spy(RefCell::new(Vec::new()));
            let outcome = unlock_and_clean(
                &w.policy,
                vec![locked(&item), locked(&other)],
                &Trash(w.tree.root().join("trash")),
                &spy,
                &AtomicBool::new(false),
            );
            let asked = spy.0.borrow();
            assert_eq!(asked.len(), 1, "one prompt");
            assert_eq!(asked[0][0], ElevatedItem::unlock(&item));
            // The second item is not locked at all: refused by the gate, never sent.
            assert_eq!(asked[0].len(), 1);
            assert_eq!(outcome.done.len(), 1);
            assert_eq!(outcome.failed.len(), 1);
            assert!(other.exists());
        }

        #[test]
        fn a_declined_password_leaves_the_lock_as_it_was() {
            let w = world("flow-unlock-declined");
            let item = w.tree.home_file("Library/Caches/com.foo.Locked/x", b"x").parent().unwrap().to_path_buf();
            chflags("uchg", &item);
            struct No;
            impl Elevator for No {
                fn trash_with_password(&self, _: &[PathBuf]) -> Result<Refused, ElevationError> {
                    Err(ElevationError::Declined)
                }
            }
            let outcome = unlock_and_clean(
                &w.policy,
                vec![locked(&item)],
                &Trash(w.tree.root().join("trash")),
                &No,
                &AtomicBool::new(false),
            );
            let still_locked = crate::cleaner::access::protection_flags(&item);
            chflags("nouchg", &item);
            assert!(outcome.declined && item.exists());
            assert_eq!(outcome.failed[0].reason, Reason::Locked);
            assert_ne!(still_locked & crate::cleaner::access::UF_IMMUTABLE, 0, "nothing was cleared");
        }
    }
}
