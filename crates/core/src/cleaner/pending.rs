//! The items that could not be removed and are still waiting: kept for the visit, and in a
//! small file of the product's own, so they survive a restart (needed for Full Disk
//! Access). Nothing in the file is trusted: every path is gated again when it is read back.
//!
//! The same file is the Cleaner's **memory**: what can never work (protected, or refused even
//! with the password) is kept too, not shown as waiting, and handed to the scan
//! ([`Pending::memory`]) so that it is not offered again.

use std::fs;
use std::path::{Path, PathBuf};

use super::access::{Fix, Os, Reason};
use super::remove::{Failure, Outcome, Request};
use super::safety::{Action, Policy};

/// The name of the file, inside the product's own data folder.
pub const FILE_NAME: &str = "cleaner-waiting.txt";

const HEADER: &str = "cleaner-waiting 1";
const MAX_ITEMS: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub path: PathBuf,
    pub size: u64,
    pub action: Action,
    pub reason: Reason,
}

impl Waiting {
    pub fn request(&self) -> Request {
        Request { path: self.path.clone(), size: self.size, action: self.action }
    }

    pub fn failure(&self) -> Failure {
        Failure { path: self.path.clone(), reason: self.reason.clone(), size: self.size, action: self.action }
    }
}

/// What is still waiting to be removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pending {
    items: Vec<Waiting>,
}

impl Pending {
    /// What a person may still do something about.
    fn waiting(&self) -> impl Iterator<Item = &Waiting> {
        self.items.iter().filter(|w| w.reason.retryable())
    }

    /// Whether nothing is waiting. (What is only remembered does not count.)
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn len(&self) -> usize {
        self.waiting().count()
    }

    pub fn items(&self) -> Vec<&Waiting> {
        self.waiting().collect()
    }

    /// Everything that failed and why, for the scan: see [`Policy::remembering`].
    pub fn memory(&self) -> Vec<(PathBuf, Reason)> {
        self.items.iter().map(|w| (w.path.clone(), w.reason.clone())).collect()
    }

    /// Notes what failed. The same path is kept once.
    pub fn record(&mut self, failures: &[Failure]) {
        for failure in failures.iter().filter(|f| f.reason != Reason::Gone) {
            let item = Waiting {
                path: failure.path.clone(),
                size: failure.size,
                action: failure.action,
                reason: failure.reason.clone(),
            };
            match self.items.iter_mut().find(|w| w.path == item.path) {
                Some(old) => *old = item,
                None => {
                    if self.items.len() >= MAX_ITEMS {
                        self.items.remove(0);
                    }
                    self.items.push(item);
                }
            }
        }
    }

    /// What a try at `attempted` did. Items that are gone (removed now or before) leave the
    /// list; items that failed again take their new reason; items that were not looked at
    /// (the job was stopped) and items that were not part of the try stay as they were.
    pub fn apply(&mut self, attempted: &[Request], outcome: &Outcome) {
        let tried = |p: &Path| attempted.iter().any(|r| r.path == p);
        let skipped = |p: &Path| outcome.skipped.iter().any(|r| r.path == p);
        self.items
            .retain(|w| !(tried(&w.path) && !skipped(&w.path) && !outcome.failed.iter().any(|f| f.path == w.path)));
        self.record(&outcome.failed);
    }

    /// The requests for every waiting item.
    pub fn requests(&self) -> Vec<Request> {
        self.waiting().map(Waiting::request).collect()
    }

    /// What "Try again" tries: not what needs the password, which has its own button and
    /// would only fail the same way.
    pub fn retry_requests(&self) -> Vec<Request> {
        self.waiting().filter(|w| w.reason != Reason::NeedsAdmin).map(Waiting::request).collect()
    }

    /// The requests for the items a fix would help.
    pub fn requests_for(&self, fix: Fix, os: Os) -> Vec<Request> {
        self.waiting().filter(|w| w.reason.fix(os) == Some(fix)).map(Waiting::request).collect()
    }

    pub fn failures(&self) -> Vec<Failure> {
        self.waiting().map(Waiting::failure).collect()
    }

    /// Keeps only what the gate still allows and that is still there, and corrects a saved
    /// "needs your password" where a password cannot help.
    pub fn regate(&mut self, policy: &Policy) {
        self.items.retain(|w| policy.check(&w.path, w.action).is_ok() && fs::symlink_metadata(&w.path).is_ok());
        for item in &mut self.items {
            item.reason = policy.refine(&item.path, item.reason.clone());
        }
    }

    /// "Dismiss": forgets what is waiting. What can never work stays remembered.
    pub fn clear(&mut self) {
        self.items.retain(|w| !w.reason.retryable());
    }

    // The file

    pub fn to_text(&self) -> String {
        let mut text = format!("{HEADER}\n");
        for w in &self.items {
            let action = if w.action == Action::Delete { "delete" } else { "trash" };
            text.push_str(&format!(
                "{}\t{action}\t{}\t{}\n",
                w.reason.key(),
                w.size,
                escape(&w.path.to_string_lossy())
            ));
        }
        text
    }

    /// Reads the file's text. Anything that does not fit is ignored, never guessed at.
    pub fn from_text(text: &str) -> Pending {
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) {
            return Pending::default();
        }
        let mut items = Vec::new();
        for line in lines.take(MAX_ITEMS) {
            let mut parts = line.splitn(4, '\t');
            let (Some(reason), Some(action), Some(size), Some(path)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Some(reason), Ok(size), Some(path)) = (Reason::from_key(reason), size.parse::<u64>(), unescape(path))
            else {
                continue;
            };
            let action = match action {
                "trash" => Action::Trash,
                "delete" => Action::Delete,
                _ => continue,
            };
            let path = PathBuf::from(path);
            if path.is_absolute() {
                items.push(Waiting { path, size, action, reason });
            }
        }
        Pending { items }
    }

    /// Reads the saved list and gates every path again.
    pub fn load(file: &Path, policy: &Policy) -> Pending {
        let mut pending = fs::read_to_string(file).map(|t| Pending::from_text(&t)).unwrap_or_default();
        pending.regate(policy);
        pending
    }

    /// Writes the list, or removes the file when there is nothing. Written beside, then renamed.
    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        if self.items.is_empty() {
            return match fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        let temporary = file.with_extension("tmp");
        fs::write(&temporary, self.to_text())?;
        fs::rename(&temporary, file)
    }
}

/// Backslash, tab, newline and carriage return are written as `\\`, `\t`, `\n`, `\r`.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match chars.next()? {
            '\\' => '\\',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            _ => return None,
        });
    }
    Some(out)
}

/// The words for the start of the next visit.
pub fn waiting_text(count: usize) -> String {
    if count == 1 {
        "1 item from your last cleanup is still waiting.".to_owned()
    } else {
        format!("{count} items from your last cleanup are still waiting.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::cleaner::testing::Tree;

    /// A path text that counts as absolute on this system (`/ok` here, `C:/ok` on Windows).
    fn abs(text: &str) -> String {
        if cfg!(windows) { format!("C:{text}") } else { text.to_owned() }
    }

    fn failure(path: &str, reason: Reason) -> Failure {
        Failure { path: PathBuf::from(path), reason, size: 100, action: Action::Trash }
    }

    fn req(path: &str) -> Request {
        Request { path: PathBuf::from(path), size: 100, action: Action::Trash }
    }

    #[test]
    fn what_can_never_work_is_remembered_but_not_waiting() {
        let mut p = Pending::default();
        p.record(&[
            failure("/a", Reason::Privacy),
            failure("/b", Reason::NeedsAdmin),
            failure("/c", Reason::SystemProtected),
            failure("/d", Reason::Kept("no".into())),
            failure("/e", Reason::InUse),
            failure("/a", Reason::NeedsAdmin),
        ]);
        let paths: Vec<_> = p.items().iter().map(|w| w.path.to_str().unwrap()).collect();
        assert_eq!(paths, ["/a", "/b", "/e"]);
        assert_eq!(p.items()[0].reason, Reason::NeedsAdmin, "the same path is kept once, newest reason");
        assert_eq!(p.memory().len(), 5);
        assert_eq!(p.retry_requests().len(), 1, "the password ones have their own button");
        // Dismiss does not forget what can never work.
        p.clear();
        assert_eq!((p.len(), p.memory().len()), (0, 2));
        // And that memory survives the file.
        let mut saved = Pending::default();
        saved.record(&[failure(&abs("/c"), Reason::SystemProtected), failure(&abs("/d"), Reason::Kept("no".into()))]);
        let back = Pending::from_text(&saved.to_text());
        assert_eq!((back.len(), back.memory().len()), (0, 2));
    }

    #[test]
    fn a_retry_looks_only_at_the_failed_items_and_updates_them() {
        let mut p = Pending::default();
        p.record(&[
            failure("/a", Reason::Privacy),
            failure("/b", Reason::Privacy),
            failure("/c", Reason::NeedsAdmin),
            failure("/d", Reason::InUse),
        ]);
        assert_eq!(p.requests().len(), 4);
        // Try the privacy ones only: /a goes, /b needs a password now.
        let attempted = p.requests_for(Fix::FullDiskAccess, Os::Mac);
        assert_eq!(attempted.len(), 2);
        let mut outcome = Outcome::default();
        outcome.done.push(crate::cleaner::Done { path: "/a".into(), size: 100, action: Action::Trash });
        outcome.failed.push(failure("/b", Reason::NeedsAdmin));
        p.apply(&attempted, &outcome);
        let left: Vec<_> = p.items().iter().map(|w| (w.path.to_str().unwrap(), w.reason.key())).collect();
        assert_eq!(left, [("/b", "admin"), ("/c", "admin"), ("/d", "inuse")]);
        // Something already gone counts as done.
        let mut outcome = Outcome::default();
        outcome.gone.push("/c".into());
        p.apply(&[req("/c")], &outcome);
        assert_eq!(p.len(), 2);
        // Found to be protected: remembered, not nagged about.
        let mut outcome = Outcome::default();
        outcome.failed.push(failure("/d", Reason::SystemProtected));
        p.apply(&[req("/d")], &outcome);
        assert_eq!(p.len(), 1);
        // A stopped job leaves what it did not reach.
        let mut outcome = Outcome { cancelled: true, ..Outcome::default() };
        outcome.skipped.push(req("/b"));
        p.apply(&[req("/b")], &outcome);
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn new_failures_join_the_list() {
        let mut p = Pending::default();
        p.record(&[failure("/a", Reason::Privacy)]);
        let mut outcome = Outcome::default();
        outcome.failed.push(failure("/z", Reason::NeedsAdmin));
        p.apply(&[], &outcome);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn text_survives_a_round_trip_with_awkward_names() {
        let mut p = Pending::default();
        let names = [
            "/Users/t/Library/Containers/com.foo.Bar",
            "/Users/t/Library/Caches/with space",
            "/Users/t/Library/Caches/two\nlines\tand tab\r",
            "/Users/t/Library/Caches/back\\slash\\n",
            "/Users/t/Library/Caches/caf\u{e9} \u{65e5}\u{672c}",
        ];
        for n in names {
            p.record(&[failure(&abs(n), Reason::Privacy)]);
        }
        p.record(&[Failure { action: Action::Delete, ..failure(&abs("/Users/t/.Trash/x"), Reason::NeedsAdmin) }]);
        let text = p.to_text();
        assert_eq!(text.lines().count(), 1 + names.len() + 1, "one line per item, whatever the names hold");
        assert_eq!(Pending::from_text(&text), p);
    }

    #[test]
    fn rubbish_in_the_file_is_ignored() {
        assert!(Pending::from_text("").is_empty());
        assert!(Pending::from_text("something else\nprivacy\ttrash\t1\t/a\n").is_empty());
        let (ok, bad, y) = (abs("/ok"), abs("/bad\\q"), abs("/y"));
        let x = abs("/x");
        let text = format!(
            "cleaner-waiting 1\nprivacy\ttrash\t5\t{ok}\nbogus\ttrash\t5\t{x}\nprivacy\tfly\t5\t{x}\nprivacy\ttrash\tmany\t{x}\nprivacy\ttrash\t5\trelative\nprivacy\ttrash\t5\t{bad}\nshort\ngone\ttrash\t1\t{y}\n"
        );
        let p = Pending::from_text(&text);
        assert_eq!(p.len(), 1);
        assert_eq!(p.items()[0].path, PathBuf::from(&ok));
        // Not an unbounded list.
        let mut big = String::from("cleaner-waiting 1\n");
        for i in 0..2000 {
            big.push_str(&format!("privacy\ttrash\t1\t{}\n", abs(&format!("/x{i}"))));
        }
        assert_eq!(Pending::from_text(&big).len(), MAX_ITEMS);
    }

    #[cfg(unix)]
    #[test]
    fn reading_back_gates_every_path_again() {
        let tree = Tree::new("pending-load");
        let policy = Policy::mac(&tree.home(), None, &["Mine"]).unwrap();
        let good = tree.home_file("Library/Containers/com.foo.Bar/x", b"x").parent().unwrap().to_path_buf();
        let gone = tree.home().join("Library/Caches/com.foo.Gone");
        let docs = tree.home_file("Documents/thesis.txt", b"precious");
        let own = tree.home_file("Library/Application Support/Mine/notes.db", b"mine");
        let own = own.parent().unwrap().to_path_buf();
        let sneaky = tree.home().join("Library/Caches/../Documents");
        let mut p = Pending::default();
        for path in [&good, &gone, &docs, &own, &sneaky, &PathBuf::from("/System/Library"), &tree.home()] {
            p.items.push(Waiting { path: path.clone(), size: 1, action: Action::Trash, reason: Reason::Privacy });
        }
        let file = tree.root().join("data/cleaner-waiting.txt");
        p.save(&file).unwrap();
        let loaded = Pending::load(&file, &policy);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.items()[0].path, good);
        assert!(docs.exists() && own.exists());
        // Nothing waiting: no file left behind. A missing file is an empty list.
        Pending::default().save(&file).unwrap();
        assert!(!file.exists());
        assert!(Pending::load(&file, &policy).is_empty());
        assert!(!file.with_extension("tmp").exists());
    }

    #[test]
    fn words() {
        assert_eq!(waiting_text(1), "1 item from your last cleanup is still waiting.");
        assert_eq!(waiting_text(3), "3 items from your last cleanup are still waiting.");
    }
}
