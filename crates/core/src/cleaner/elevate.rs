//! Removing what needs the administrator's password, on macOS.
//!
//! How, and why: the items are handed to **Finder**, which moves them to the user's Trash
//! with `delete` and asks macOS itself for the administrator's password where it is
//! needed. That is the system's own dialog (Touch ID and Apple Watch work), the items stay
//! recoverable ("Put Back" works), and none of this program's code runs with elevated
//! rights: there is no shell, no `sudo`, no helper tool and no `rm`. Paths travel as
//! separate arguments of `osascript`, never inside a command string.
//!
//! Before the request every path is checked again by [`Policy::authorize_elevated`]; only
//! what that approves is sent, in one batch (one prompt). Afterwards the disk, not Finder's
//! answer, decides what counts as removed.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::access::Reason;
use super::remove::{Done, Failure, Outcome, reason_for};
use super::safety::{Action, Policy};

/// Why the system did not do it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevationError {
    /// The user closed the password dialog. Not an error: nothing changed.
    Declined,
    /// macOS did not allow this program to ask Finder (Automation).
    AutomationDenied,
    Failed(String),
}

/// Moves items to the Trash with the administrator's rights. Faked in tests.
pub trait Elevator {
    fn trash_with_password(&self, paths: &[PathBuf]) -> Result<(), ElevationError>;
}

/// Most items sent in one request.
pub const MAX_BATCH: usize = 200;

/// The AppleScript, one line per `-e`. It is fixed: nothing from outside is ever put into it.
/// The paths arrive in `argv`.
pub const FINDER_SCRIPT: &[&str] = &[
    "on run argv",
    "set targets to {}",
    "repeat with p in argv",
    "set end of targets to (POSIX file (contents of p))",
    "end repeat",
    "with timeout of 3600 seconds",
    "tell application \"Finder\" to delete targets",
    "end timeout",
    "end run",
];

/// The arguments for `/usr/bin/osascript`: the fixed script, then `--`, then the paths, each
/// as its own argument. Refuses anything that is not a plain, full path.
pub fn finder_arguments(paths: &[PathBuf]) -> Result<Vec<OsString>, String> {
    if paths.is_empty() {
        return Err("There is nothing to remove.".to_owned());
    }
    if paths.len() > MAX_BATCH {
        return Err("Too many items for one request.".to_owned());
    }
    let mut seen: Vec<&Path> = Vec::new();
    let mut arguments: Vec<OsString> = Vec::new();
    for line in FINDER_SCRIPT {
        arguments.push("-e".into());
        arguments.push((*line).into());
    }
    arguments.push("--".into());
    for path in paths {
        let text = path.to_str().ok_or("A name can't be read as text.")?;
        if !path.is_absolute() || text.len() < 2 || text.contains('\0') {
            return Err("A path is not a plain, full path.".to_owned());
        }
        // (`Path::components` quietly drops a "." in the middle, so look at the text.)
        if text.split('/').any(|part| part == ".." || part == ".") || text.contains("//") {
            return Err("A path goes through \"..\" or \".\".".to_owned());
        }
        if !seen.contains(&path.as_path()) {
            seen.push(path);
            arguments.push(path.as_os_str().to_owned());
        }
    }
    Ok(arguments)
}

/// Reads what `osascript` said when it failed.
pub fn parse_failure(stderr: &str) -> ElevationError {
    let lower = stderr.to_lowercase();
    if lower.contains("(-128)") || lower.contains("user canceled") || lower.contains("user cancelled") {
        return ElevationError::Declined;
    }
    if lower.contains("(-1743)") || lower.contains("not authorized to send apple events") {
        return ElevationError::AutomationDenied;
    }
    let first = stderr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Finder could not do it.");
    ElevationError::Failed(first.chars().take(200).collect())
}

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Takes the items of `outcome` that failed for want of a password and, if the gate still
/// allows them, asks the system to remove them in one batch. `only_system_wide` limits this to
/// the items `allowed` names (the ones the confirmation said would need the password); with
/// `|_| true` every such item that failed is tried (after the user pressed the button for it).
pub fn escalate(
    policy: &Policy,
    mut outcome: Outcome,
    elevator: &dyn Elevator,
    cancel: &AtomicBool,
    allowed: &dyn Fn(&Path) -> bool,
) -> Outcome {
    let wanted = |f: &Failure| f.reason == Reason::NeedsAdmin && f.action == Action::Trash && allowed(&f.path);
    let (candidates, rest): (Vec<Failure>, Vec<Failure>) = outcome.failed.into_iter().partition(wanted);
    outcome.failed = rest;
    // The last look, immediately before asking.
    let mut approved: Vec<Failure> = Vec::new();
    for mut failure in candidates {
        match policy.authorize_elevated(&failure.path) {
            Ok(()) => approved.push(failure),
            Err(super::safety::Refusal::Gone) => outcome.gone.push(failure.path),
            Err(refusal) => {
                failure.reason = reason_for(refusal);
                outcome.failed.push(failure);
            }
        }
    }
    let (batch, extra) =
        if approved.len() > MAX_BATCH { approved.split_at(MAX_BATCH) } else { (&approved[..], &[][..]) };
    outcome.failed.extend(extra.iter().cloned());
    if batch.is_empty() {
        return outcome;
    }
    let paths: Vec<PathBuf> = batch.iter().map(|f| f.path.clone()).collect();
    let result = if cancel.load(Ordering::Relaxed) {
        outcome.cancelled = true;
        Err(ElevationError::Declined)
    } else {
        match finder_arguments(&paths) {
            Ok(_) => elevator.trash_with_password(&paths),
            Err(message) => Err(ElevationError::Failed(message)),
        }
    };
    if result == Err(ElevationError::Declined) && !outcome.cancelled {
        outcome.declined = true;
    }
    for failure in batch {
        if !present(&failure.path) {
            outcome.done.push(Done { path: failure.path.clone(), size: failure.size, action: Action::Trash });
            continue;
        }
        let reason = match &result {
            Ok(()) => Reason::Other("Finder did not remove it.".to_owned()),
            Err(ElevationError::Declined) => Reason::NeedsAdmin,
            Err(ElevationError::AutomationDenied) => Reason::Other(
                "macOS did not let this program ask Finder. Allow it in Privacy & Security, Automation, then try again."
                    .to_owned(),
            ),
            Err(ElevationError::Failed(message)) => Reason::Other(message.clone()),
        };
        outcome.failed.push(Failure { reason, ..failure.clone() });
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    #[cfg(unix)]
    fn text(arguments: &[OsString]) -> Vec<String> {
        arguments.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn arguments_are_the_fixed_script_then_each_path_on_its_own() {
        let nasty = [
            "/Library/Caches/with space",
            "/Library/Caches/it's \"quoted\" `x` $(rm -rf ~) ; & |",
            "/Library/Caches/two\nlines",
            "/Library/Caches/caf\u{e9} \u{65e5}\u{672c} \u{1f600}",
            "/Library/Caches/-rf",
            "/Library/Caches/--help",
            "/Library/Caches/\\backslash",
        ];
        let list = paths(&nasty);
        let args = finder_arguments(&list).unwrap();
        let t = text(&args);
        let script_len = FINDER_SCRIPT.len() * 2;
        for (i, line) in FINDER_SCRIPT.iter().enumerate() {
            assert_eq!(t[2 * i], "-e");
            assert_eq!(t[2 * i + 1], *line);
        }
        assert_eq!(t[script_len], "--");
        assert_eq!(&t[script_len + 1..], &nasty.map(String::from)[..]);
        // The script holds nothing of the paths.
        let script = FINDER_SCRIPT.join("\n");
        assert!(!script.contains("Library") && !script.contains("rm "));
        assert!(!script.contains("do shell script") && !script.contains("sudo"));
    }

    #[cfg(unix)]
    #[test]
    fn plain_paths_only() {
        for bad in ["relative/path", "-rf", "", "/", "/Library/Caches/../../etc/passwd", "/Library/./Caches/x"] {
            assert!(finder_arguments(&paths(&[bad])).is_err(), "{bad:?}");
        }
        assert!(finder_arguments(&[]).is_err());
        let many: Vec<PathBuf> = (0..=MAX_BATCH).map(|i| PathBuf::from(format!("/Library/Caches/x{i}"))).collect();
        assert!(finder_arguments(&many).is_err());
        // A path that is one bad item among good ones refuses the whole request.
        assert!(finder_arguments(&paths(&["/Library/Caches/ok", "../bad"])).is_err());
        // The same path twice is sent once.
        let args = finder_arguments(&paths(&["/Library/Caches/a", "/Library/Caches/a"])).unwrap();
        assert_eq!(args.len(), FINDER_SCRIPT.len() * 2 + 2);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let odd = PathBuf::from(OsString::from_vec(b"/Library/Caches/\xff".to_vec()));
            assert!(finder_arguments(&[odd]).is_err(), "names that are not text are not sent");
        }
    }

    #[test]
    fn what_osascript_says() {
        assert_eq!(parse_failure("execution error: User canceled. (-128)"), ElevationError::Declined);
        assert_eq!(
            parse_failure("execution error: Not authorized to send Apple events to Finder. (-1743)"),
            ElevationError::AutomationDenied
        );
        assert_eq!(
            parse_failure("\n  execution error: Finder got an error: Can\u{2019}t delete. (-10010)\nmore"),
            ElevationError::Failed("execution error: Finder got an error: Can\u{2019}t delete. (-10010)".into())
        );
        assert!(matches!(parse_failure(""), ElevationError::Failed(m) if !m.is_empty()));
    }

    /// Tests that need real files and Unix ownership.
    #[cfg(unix)]
    mod on_disk {
        use super::*;
        use crate::cleaner::testing::Tree;
        use crate::cleaner::{Request, current_uid, run};
        use std::cell::RefCell;

        /// Moves items into a folder of the test's own, as Finder would, unless told not to.
        struct FakeFinder {
            trash: PathBuf,
            answer: Result<(), ElevationError>,
            move_them: bool,
            calls: RefCell<Vec<Vec<PathBuf>>>,
        }

        impl Elevator for FakeFinder {
            fn trash_with_password(&self, paths: &[PathBuf]) -> Result<(), ElevationError> {
                self.calls.borrow_mut().push(paths.to_vec());
                if self.move_them {
                    fs::create_dir_all(&self.trash).unwrap();
                    for p in paths {
                        fs::rename(p, self.trash.join(p.file_name().unwrap())).unwrap();
                    }
                }
                self.answer.clone()
            }
        }

        fn finder(tree: &Tree, answer: Result<(), ElevationError>, move_them: bool) -> FakeFinder {
            FakeFinder { trash: tree.root().join("finder-trash"), answer, move_them, calls: RefCell::new(Vec::new()) }
        }

        /// A user-level policy that thinks the files belong to somebody else.
        fn policy(tree: &Tree) -> Policy {
            let p = Policy::mac(&tree.home(), None, &["Mine"]).unwrap();
            Policy::new(p.roots().to_vec(), &["Mine"], current_uid().map(|u| u.wrapping_add(1)))
        }

        struct Refuses;

        impl crate::cleaner::Remover for Refuses {
            fn trash(&self, _: &Path) -> Result<(), crate::cleaner::RemoveError> {
                panic!("an item that is not ours must not even be tried")
            }
        }

        fn failed_outcome(policy: &Policy, list: &[PathBuf]) -> Outcome {
            let requests: Vec<Request> =
                list.iter().map(|p| Request { path: p.clone(), size: 10, action: Action::Trash }).collect();
            let outcome = run(policy, &requests, &Refuses, &AtomicBool::new(false));
            assert_eq!(outcome.failed.len(), list.len(), "{outcome:?}");
            assert!(outcome.failed.iter().all(|f| f.reason == Reason::NeedsAdmin));
            outcome
        }

        #[test]
        fn one_request_for_the_whole_batch_and_the_disk_decides() {
            let tree = Tree::new("elevate-ok");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let b = tree.home_file("Library/Caches/com.foo.B/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, &[a.clone(), b.clone()]);
            let f = finder(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert_eq!(f.calls.borrow().len(), 1, "one prompt for the batch");
            assert_eq!(f.calls.borrow()[0].len(), 2);
            assert_eq!(outcome.done.len(), 2);
            assert!(outcome.failed.is_empty() && !outcome.declined);
            assert!(!a.exists() && !b.exists());
        }

        #[test]
        fn declining_changes_nothing_and_is_not_an_error() {
            let tree = Tree::new("elevate-decline");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, std::slice::from_ref(&a));
            let f = finder(&tree, Err(ElevationError::Declined), false);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert!(outcome.declined && outcome.done.is_empty());
            assert_eq!(outcome.failed.len(), 1);
            assert_eq!(outcome.failed[0].reason, Reason::NeedsAdmin, "state unchanged: still waiting for a password");
            assert!(a.exists());
        }

        #[test]
        fn a_finder_that_says_yes_but_did_nothing_is_not_believed() {
            let tree = Tree::new("elevate-liar");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, std::slice::from_ref(&a));
            let outcome = escalate(&p, outcome, &finder(&tree, Ok(()), false), &AtomicBool::new(false), &|_| true);
            assert!(outcome.done.is_empty());
            assert!(matches!(outcome.failed[0].reason, Reason::Other(_)));
        }

        #[test]
        fn automation_refused_is_explained() {
            let tree = Tree::new("elevate-automation");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, &[a]);
            let outcome = escalate(
                &p,
                outcome,
                &finder(&tree, Err(ElevationError::AutomationDenied), false),
                &AtomicBool::new(false),
                &|_| true,
            );
            assert!(!outcome.declined);
            let Reason::Other(text) = &outcome.failed[0].reason else { panic!() };
            assert!(text.contains("Automation"));
        }

        #[test]
        fn links_and_the_protected_are_never_sent() {
            use std::os::unix::fs::symlink;
            let tree = Tree::new("elevate-refuse");
            let p = policy(&tree);
            let target = tree.file("outside/precious/doc", b"keep");
            tree.dir("home/Library/Caches");
            let link = tree.home().join("Library/Caches/com.foo.Link");
            symlink(target.parent().unwrap(), &link).unwrap();
            let real = tree.home_file("Library/Caches/com.foo.Real/x", b"x").parent().unwrap().to_path_buf();
            let mut outcome = failed_outcome(&p, &[link.clone(), real.clone()]);
            // Something the gate would never allow, slipped into the list.
            outcome.failed.push(Failure {
                path: tree.home().join("Documents"),
                reason: Reason::NeedsAdmin,
                size: 1,
                action: Action::Trash,
            });
            outcome.failed.push(Failure {
                path: PathBuf::from("/System/Library"),
                reason: Reason::NeedsAdmin,
                size: 1,
                action: Action::Trash,
            });
            let f = finder(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            let sent = f.calls.borrow();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0], vec![real.clone()], "only the real folder, nothing else");
            assert!(target.exists() && link.exists());
            assert_eq!(outcome.failed.len(), 3);
            assert!(outcome.failed.iter().any(|x| x.path == link && matches!(x.reason, Reason::Kept(_))));
        }

        #[test]
        fn a_gone_item_counts_as_done_and_nothing_is_sent() {
            let tree = Tree::new("elevate-gone");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, std::slice::from_ref(&a));
            fs::remove_dir_all(&a).unwrap();
            let f = finder(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert!(f.calls.borrow().is_empty());
            assert_eq!(outcome.gone, vec![a]);
            assert!(outcome.failed.is_empty());
        }

        #[test]
        fn only_items_that_need_a_password_are_considered() {
            let tree = Tree::new("elevate-scope");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let mut outcome = failed_outcome(&p, std::slice::from_ref(&a));
            outcome.failed.push(Failure {
                path: tree.home().join("Library/Caches/com.foo.Busy"),
                reason: Reason::InUse,
                size: 1,
                action: Action::Trash,
            });
            let f = finder(&tree, Ok(()), true);
            // Only system-wide items: this one is in the user's folder, so it waits for its button.
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|p| p.starts_with("/Library"));
            assert!(f.calls.borrow().is_empty());
            assert_eq!(outcome.failed.len(), 2);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert_eq!(f.calls.borrow()[0], vec![a]);
            assert!(outcome.failed.iter().any(|x| x.reason == Reason::InUse), "an item in use is not sent");
        }

        #[test]
        fn permanent_deletes_are_never_elevated() {
            let tree = Tree::new("elevate-delete");
            let p = policy(&tree);
            let old = tree.home_file(".Trash/old.txt", b"x");
            let mut outcome = Outcome::default();
            outcome.failed.push(Failure {
                path: old.clone(),
                reason: Reason::NeedsAdmin,
                size: 1,
                action: Action::Delete,
            });
            let f = finder(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(false), &|_| true);
            assert!(f.calls.borrow().is_empty() && old.exists());
            assert_eq!(outcome.failed.len(), 1);
        }

        #[test]
        fn stopping_asks_nothing() {
            let tree = Tree::new("elevate-stop");
            let p = policy(&tree);
            let a = tree.home_file("Library/Caches/com.foo.A/x", b"x").parent().unwrap().to_path_buf();
            let outcome = failed_outcome(&p, std::slice::from_ref(&a));
            let f = finder(&tree, Ok(()), true);
            let outcome = escalate(&p, outcome, &f, &AtomicBool::new(true), &|_| true);
            assert!(f.calls.borrow().is_empty() && a.exists());
            assert!(outcome.cancelled && !outcome.declined);
        }
    }
}
