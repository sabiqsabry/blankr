//! The rules behind the macOS Accessibility permission, with no operating system in them
//! so they can be tested: when macOS may be asked, when a listed-but-dead entry is the
//! likely problem, and when anyone needs to keep checking.
//!
//! The "identity" is a text that changes exactly when macOS would treat the program as a
//! different app (its designated requirement: a hash of one exact build when the build is
//! signed ad hoc, a fixed rule when it is signed with the project's own certificate).

/// What macOS says about the permission right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Granted,
    NotGranted,
}

/// What was saved from earlier runs: the identities macOS was asked for, and the last one
/// it said yes to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Memory {
    pub asked: Option<String>,
    pub granted: Option<String>,
}

/// macOS's own question is shown at most once for each identity. Asking again on every
/// paste or every switch only annoys; System Settings is where the answer is changed.
pub fn may_ask(memory: &Memory, identity: &str) -> bool {
    memory.asked.as_deref() != Some(identity)
}

/// What to tell a person who does not have the permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Help {
    /// Plain case: turn it on.
    Allow,
    /// The entry is probably left over from an older build. Turning it off and on again,
    /// or removing it and adding it again, makes macOS write a fresh one.
    Stale,
}

/// Stale is suspected when macOS said yes before to something with another identity.
pub fn help(memory: &Memory, identity: &str) -> Help {
    let changed_since_granted = memory.granted.as_deref().is_some_and(|granted| granted != identity);
    if changed_since_granted { Help::Stale } else { Help::Allow }
}

/// What `tccutil` is run with to forget one program's Accessibility entry, for the "Fix
/// Permission" button. `None` for anything that is not plainly an identifier of our own
/// kind: without an identifier `tccutil` resets every program on the Mac.
pub fn reset_arguments(id: &str) -> Option<[&str; 3]> {
    let plain = id.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    let parts = id.split('.').filter(|part| !part.is_empty() && !part.starts_with('-')).count();
    let whole = parts >= 3 && parts == id.split('.').count();
    let apple = id.to_ascii_lowercase().starts_with("com.apple.");
    (plain && whole && !apple).then_some(["reset", "Accessibility", id])
}

/// Keeps the last answer and who is waiting for it, to decide when checking is worth doing.
#[derive(Debug, Default)]
pub struct Tracker {
    last: Option<Status>,
    watchers: usize,
}

impl Tracker {
    pub fn add_watcher(&mut self) {
        self.watchers += 1;
    }

    pub fn remove_watcher(&mut self) {
        self.watchers = self.watchers.saturating_sub(1);
    }

    /// Takes a fresh answer. True if it differs from the one before (the first answer
    /// is only remembered).
    pub fn observe(&mut self, now: Status) -> bool {
        let changed = self.last.is_some_and(|last| last != now);
        self.last = Some(now);
        changed
    }

    /// Whether to keep checking on a timer: someone is waiting and it is not granted.
    /// Once granted nothing is polled; the next check comes from the program becoming
    /// active again or the panel opening.
    pub fn polling(&self) -> bool {
        self.watchers > 0 && self.last != Some(Status::Granted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "cdhash H\"aa\"";
    const B: &str = "cdhash H\"bb\"";

    #[test]
    fn asks_once_for_each_identity() {
        let mut memory = Memory::default();
        assert!(may_ask(&memory, A));
        memory.asked = Some(A.to_owned());
        assert!(!may_ask(&memory, A));
        assert!(may_ask(&memory, B), "an update is a new app to macOS");
    }

    #[test]
    fn fixed_identity_is_asked_once_for_ever() {
        let fixed = "identifier \"com.blankr.app\" and certificate leaf = H\"cc\"";
        let memory = Memory { asked: Some(fixed.to_owned()), granted: None };
        assert!(!may_ask(&memory, fixed));
    }

    #[test]
    fn stale_entry_is_noticed_from_the_saved_identity() {
        let memory = Memory { asked: None, granted: Some(A.to_owned()) };
        assert_eq!(help(&memory, B), Help::Stale);
        // Same build, not trusted: it was switched off on purpose.
        assert_eq!(help(&memory, A), Help::Allow);
        // Never granted before: nothing to suspect.
        assert_eq!(help(&Memory::default(), A), Help::Allow);
    }

    #[test]
    fn only_a_single_program_of_ours_is_ever_reset() {
        assert_eq!(reset_arguments("com.blankr.app"), Some(["reset", "Accessibility", "com.blankr.app"]));
        assert!(reset_arguments("com.buddi.app").is_some());
        assert!(reset_arguments("com.blankr.app.panel").is_some());
        let refused =
            ["", " ", ".", "com", "com.blankr", "com..app", "com.blankr.", "-com.a.b", "com.-a.b", "com.a b.c"];
        for id in refused.into_iter().chain(["com.apple.Terminal", "Com.Apple.finder", "com.a.b;rm", "com.a.*"]) {
            assert_eq!(reset_arguments(id), None, "{id:?}");
        }
    }

    #[test]
    fn polls_only_while_someone_waits_and_it_is_missing() {
        let mut tracker = Tracker::default();
        assert!(!tracker.polling(), "nobody is waiting");
        tracker.add_watcher();
        assert!(tracker.polling(), "waiting, answer unknown");
        assert!(!tracker.observe(Status::NotGranted), "first answer is no change");
        assert!(tracker.polling());
        assert!(tracker.observe(Status::Granted), "granting is a change");
        assert!(!tracker.polling(), "stops once granted");
        assert!(!tracker.observe(Status::Granted));
        assert!(tracker.observe(Status::NotGranted), "withdrawn again");
        assert!(tracker.polling());
        tracker.remove_watcher();
        assert!(!tracker.polling(), "nobody left");
        tracker.remove_watcher();
        assert!(!tracker.polling(), "never goes below zero");
    }
}
