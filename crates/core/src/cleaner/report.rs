//! Words: sizes, confirmation texts and the report after cleaning.

use std::path::PathBuf;

use super::access::{Fix, Os, Reason};
use super::clutter::Scan;
use super::places::Class;
use super::remove::{Failure, Outcome};
use super::safety::Action;
use super::scan::Found;

/// "0 bytes", "1 byte", "512 bytes", "12 KB", "3.4 MB", "1.2 GB" (powers of 1000, as
/// Finder and Explorer show).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return if bytes == 1 { "1 byte".to_owned() } else { format!("{bytes} bytes") };
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 999.5 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 1 || value >= 99.95 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// What the confirmation says before apps and leftovers go to the Trash.
pub fn confirm_apps(found: &[Found], bin: &str) -> (String, String) {
    let chosen: Vec<&Found> = found.iter().filter(|f| f.selected).collect();
    let total: u64 = chosen.iter().map(|f| f.size).sum();
    let title = format!("Move {} to the {bin}?", plural(chosen.len(), "item", "items"));
    let mut text = String::new();
    for f in chosen.iter().take(12) {
        text.push_str(&format!("\u{2022} {} ({})\n", f.name, format_size(f.size)));
    }
    if chosen.len() > 12 {
        text.push_str(&format!("\u{2022} and {} more\n", chosen.len() - 12));
    }
    text.push_str(&format!("\nAbout {} in all. You can put them back from the {bin}.", format_size(total)));
    let locked = chosen.iter().filter(|f| f.locked).count();
    if locked > 0 {
        text.push_str(&format!(
            "\n\nmacOS will ask for your Mac password (or Touch ID) once, for the {} marked with a lock. This program never sees it.",
            plural(locked, "item", "items")
        ));
    }
    if chosen.iter().any(|f| f.class == Class::MayHoldData) {
        text.push_str("\n\nSome of these may hold your own documents, accounts or settings.");
    }
    (title, text)
}

/// What the confirmation says before cleaning clutter. Emptying the Trash is permanent
/// and says so separately.
pub fn confirm_clutter(scan: &Scan, bin: &str) -> (String, String) {
    let totals = scan.totals();
    let mut text = String::new();
    for result in &scan.categories {
        if result.category.action() != Action::Trash {
            continue;
        }
        let (count, bytes) = result.selected();
        if count > 0 {
            text.push_str(&format!(
                "\u{2022} {}: {} ({})\n",
                result.category.title(),
                plural(count, "item", "items"),
                format_size(bytes)
            ));
        }
    }
    let mut title = format!("Move {} to the {bin}?", format_size(totals.to_trash_bytes));
    if totals.to_trash_count > 0 {
        text.push_str(&format!("\nYou can put these back from the {bin}."));
    }
    if totals.delete_count > 0 {
        title = if totals.to_trash_count > 0 {
            format!("Clean {}?", format_size(totals.to_trash_bytes + totals.delete_bytes))
        } else {
            format!("Empty the {bin}?")
        };
        text.push_str(&format!(
            "\n\u{2022} {bin}: {} ({}) will be deleted for good. This cannot be undone.",
            plural(totals.delete_count, "item", "items"),
            format_size(totals.delete_bytes)
        ));
    }
    let (locked, _) = scan.selected_locked();
    if locked > 0 {
        text.push_str(&format!(
            "\n\nmacOS will ask for your Mac password (or Touch ID) once, for the {} marked with a lock. This program never sees it.",
            plural(locked, "item", "items")
        ));
    }
    let stuck = scan.unremovable();
    if stuck > 0 {
        text.push_str(&format!(
            "\n\n{} in the {bin} belong{} to another user and {} not ticked. Finder can empty {} and ask for your password.",
            plural(stuck, "item", "items"),
            if stuck == 1 { "s" } else { "" },
            if stuck == 1 { "is" } else { "are" },
            if stuck == 1 { "it" } else { "them" },
        ));
    }
    (title, text.trim().to_owned())
}

/// One item that is still there, with its reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remaining {
    pub name: String,
    pub path: PathBuf,
    pub reason: Reason,
    pub text: String,
}

/// A way to put right what failed, with the one sentence that says why it helps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixNote {
    pub fix: Fix,
    pub count: usize,
    pub why: String,
}

/// The honest report: what was removed, and what is still there and why. Never reads as
/// "all done" when anything remains.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub headline: String,
    /// "name (size)", the first few.
    pub removed: Vec<String>,
    pub removed_more: usize,
    pub remaining: Vec<Remaining>,
    /// Things worth saying: stopped early, password declined, protected by the system...
    pub notes: Vec<String>,
    pub fixes: Vec<FixNote>,
}

const SHOWN: usize = 8;

/// `requested` is how many items were asked for; `program` is what Full Disk Access must be
/// switched on for (as System Settings lists it).
pub fn summarize(outcome: &Outcome, requested: usize, bin: &str, os: Os, program: &str, others: &[Failure]) -> Summary {
    let unreached = outcome.skipped.len();
    let total = requested.max(outcome.resolved() + outcome.failed.len() + unreached);
    let ok = outcome.resolved();
    let failed = outcome.failed.len();
    let deleted_only = outcome.count(Action::Trash) == 0 && outcome.count(Action::Delete) > 0;
    let mixed = outcome.count(Action::Trash) > 0 && outcome.count(Action::Delete) > 0;
    let items = |n: usize| plural(n, "item", "items");
    let mut headline = if total == 0 {
        "There was nothing to remove.".to_owned()
    } else if ok == total {
        if deleted_only {
            format!("Deleted {} from the {bin} for good.", items(ok))
        } else if mixed {
            format!("Removed {}.", items(ok))
        } else {
            format!("Moved {} to the {bin}.", items(ok))
        }
    } else if ok == 0 {
        "Nothing was removed.".to_owned()
    } else if deleted_only {
        format!("Deleted {ok} of {} from the {bin} for good.", items(total))
    } else if mixed {
        format!("Removed {ok} of {}.", items(total))
    } else {
        format!("Moved {ok} of {} to the {bin}.", items(total))
    };
    if failed > 0 {
        headline.push_str(&format!(" {failed} could not be removed."));
    }
    if failed == 0 && !others.is_empty() {
        // Never an all-clear while something is still waiting.
        headline
            .push_str(&format!(" {} still could not be removed.", plural(others.len(), "other item", "other items")));
    }
    if unreached > 0 {
        headline.push_str(&format!(" {unreached} {} not reached.", if unreached == 1 { "was" } else { "were" }));
    }
    let mut summary = Summary { headline, ..Summary::default() };
    for done in outcome.done.iter().take(SHOWN) {
        let name = done.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        summary.removed.push(format!("{name} ({})", format_size(done.size)));
    }
    summary.removed_more = outcome.done.len().saturating_sub(SHOWN);
    let still: Vec<Failure> = outcome.failed.iter().chain(others).cloned().collect();
    summary.remaining = still
        .iter()
        .map(|f| Remaining { name: f.name(), path: f.path.clone(), reason: f.reason.clone(), text: f.reason.text(os) })
        .collect();
    if outcome.cancelled {
        summary.notes.push("Stopped before everything was done.".to_owned());
    }
    if outcome.declined {
        summary.notes.push("You chose not to enter the password, so those were left as they are.".to_owned());
    }
    let (notes, fixes) = advice(&still, os, program);
    summary.notes.extend(notes);
    summary.fixes = fixes;
    summary
}

/// What can be done about the failures, and what cannot. Only classes that are present
/// appear, each with a one-sentence reason.
pub fn advice(failures: &[Failure], os: Os, program: &str) -> (Vec<String>, Vec<FixNote>) {
    let count = |wanted: &dyn Fn(&Reason) -> bool| failures.iter().filter(|f| wanted(&f.reason)).count();
    let (mut notes, mut fixes) = (Vec::new(), Vec::new());
    let privacy = count(&|r| *r == Reason::Privacy);
    if privacy > 0 {
        fixes.push(FixNote {
            fix: Fix::FullDiskAccess,
            count: privacy,
            why: format!(
                "macOS keeps {} private, and only an app with Full Disk Access may remove them. This is for {program}.",
                if privacy == 1 { "1 of these".to_owned() } else { format!("{privacy} of these") }
            ),
        });
    }
    let apps = count(&|r| *r == Reason::AppManagement);
    if apps > 0 {
        fixes.push(FixNote {
            fix: Fix::AppManagement,
            count: apps,
            why: format!(
                "macOS only lets an app you allow change other developers' apps, even with your password. {} of these. Turn on App Management for {program} in System Settings > Privacy & Security, then try again.",
                if apps == 1 { "1".to_owned() } else { apps.to_string() }
            ),
        });
    }
    let admin = count(&|r| *r == Reason::NeedsAdmin);
    if admin > 0 {
        match os {
            Os::Mac => fixes.push(FixNote {
                fix: Fix::Password,
                count: admin,
                why: format!(
                    "{} to another user or the administrator. macOS asks for your password or Touch ID, once, for all of them. This program never sees it.",
                    if admin == 1 { "1 belongs".to_owned() } else { format!("{admin} belong") }
                ),
            }),
            Os::Windows => notes.push(format!(
                "{} administrator rights. Use the program's own uninstaller, or run as administrator.",
                if admin == 1 { "1 needs".to_owned() } else { format!("{admin} need") }
            )),
        }
    }
    let locked = count(&|r| *r == Reason::Locked);
    if locked > 0 && os == Os::Mac {
        fixes.push(FixNote {
            fix: Fix::Unlock,
            count: locked,
            why: format!(
                "{} locked with a flag its owner set (not by macOS). You can unlock and remove {}, confirming each one.",
                if locked == 1 { "1 is".to_owned() } else { format!("{locked} are") },
                if locked == 1 { "it" } else { "them" }
            ),
        });
    }
    let system = count(&|r| *r == Reason::SystemProtected);
    if system > 0 {
        notes.push(match os {
            Os::Mac => format!(
                "{} protected by macOS (System Integrity Protection or a lock). They can't be removed from here, and nothing tries to get around that.",
                if system == 1 { "1 is".to_owned() } else { format!("{system} are") }
            ),
            Os::Windows => format!("{system} protected by Windows and can't be removed from here."),
        });
    }
    let busy = count(&|r| *r == Reason::InUse);
    if busy > 0 {
        notes.push(format!(
            "{} in use. Quit the app that uses {}, then try again.",
            if busy == 1 { "1 is".to_owned() } else { format!("{busy} are") },
            if busy == 1 { "it" } else { "them" }
        ));
    }
    (notes, fixes)
}

impl Summary {
    /// The report as plain lines, for screens that draw text only.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.headline.clone()];
        if !self.removed.is_empty() {
            lines.push("Removed:".to_owned());
            lines.extend(self.removed.iter().map(|r| format!("\u{2022} {r}")));
            if self.removed_more > 0 {
                lines.push(format!("\u{2022} and {} more", self.removed_more));
            }
        }
        if !self.remaining.is_empty() {
            lines.push("Still here:".to_owned());
            for r in &self.remaining {
                lines.push(format!("\u{2022} {} ({}): {}", r.name, r.path.display(), r.text));
            }
        }
        lines.extend(self.notes.iter().cloned());
        lines.extend(self.fixes.iter().map(|f| f.why.clone()));
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::remove::Done;
    use std::path::PathBuf;

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(1), "1 byte");
        assert_eq!(format_size(999), "999 bytes");
        assert_eq!(format_size(1000), "1 KB");
        assert_eq!(format_size(12_345), "12 KB");
        assert_eq!(format_size(999_499), "999 KB");
        assert_eq!(format_size(999_999), "1.0 MB");
        assert_eq!(format_size(3_400_000), "3.4 MB");
        assert_eq!(format_size(123_000_000), "123 MB");
        assert_eq!(format_size(1_200_000_000), "1.2 GB");
        assert!(format_size(u64::MAX).ends_with("TB"));
    }

    fn found(name: &str, size: u64, class: Class, selected: bool) -> Found {
        Found {
            path: PathBuf::from(format!("/x/{name}")),
            name: name.into(),
            what: "x",
            class,
            size,
            selected,
            locked: false,
        }
    }

    #[test]
    fn app_confirmation_lists_exactly_the_ticked_items() {
        let list = [
            found("Foo.app", 100_000_000, Class::App, true),
            found("com.foo.Foo", 5_000, Class::Safe, true),
            found("Foo", 7_000, Class::MayHoldData, false),
        ];
        let (title, text) = confirm_apps(&list, "Trash");
        assert_eq!(title, "Move 2 items to the Trash?");
        assert!(text.contains("Foo.app (100 MB)") && text.contains("com.foo.Foo (5 KB)"));
        assert!(!text.contains("\u{2022} Foo ("));
        assert!(!text.contains("may hold"));
        let mut list = list;
        list[2].selected = true;
        let (title, text) = confirm_apps(&list, "Trash");
        assert_eq!(title, "Move 3 items to the Trash?");
        assert!(text.contains("may hold your own documents"));
        let (title, _) = confirm_apps(&list[..1], "Trash");
        assert_eq!(title, "Move 1 item to the Trash?");
    }

    #[test]
    fn clutter_confirmation_separates_the_permanent_part() {
        use crate::cleaner::clutter::{Category, CategoryResult, Item};
        let item = |n: &str, size| Item { path: PathBuf::from(n), name: n.into(), size, selected: true, locked: false };
        let mut scan = Scan {
            categories: vec![
                CategoryResult { category: Category::UserCaches, items: vec![item("a", 2_000_000)] },
                CategoryResult { category: Category::Trash, items: vec![item("t", 5_000_000)] },
            ],
            ..Scan::default()
        };
        let (title, text) = confirm_clutter(&scan, "Trash");
        assert_eq!(title, "Clean 7.0 MB?");
        assert!(text.contains("App caches: 1 item (2.0 MB)"));
        assert!(text.contains("deleted for good") && text.contains("cannot be undone"));
        scan.categories[1].items[0].selected = false;
        let (title, text) = confirm_clutter(&scan, "Trash");
        assert_eq!(title, "Move 2.0 MB to the Trash?");
        assert!(!text.contains("for good"));
        scan.categories[1].items[0].selected = true;
        scan.categories[0].items[0].selected = false;
        let (title, text) = confirm_clutter(&scan, "Recycle Bin");
        assert_eq!(title, "Empty the Recycle Bin?");
        assert!(text.starts_with("\u{2022} Recycle Bin: 1 item (5.0 MB) will be deleted for good"));
    }

    #[test]
    fn long_lists_are_cut_short() {
        let list: Vec<Found> = (0..20).map(|i| found(&format!("i{i}"), 10, Class::Safe, true)).collect();
        let (_, text) = confirm_apps(&list, "Trash");
        assert!(text.contains("and 8 more"));
    }

    fn done(n: &str, size: u64, action: Action) -> Done {
        Done { path: PathBuf::from(format!("/x/{n}")), size, action }
    }

    fn fail(n: &str, reason: Reason) -> Failure {
        Failure { path: PathBuf::from(format!("/x/{n}")), reason, size: 10, action: Action::Trash }
    }

    fn say(o: &Outcome, requested: usize) -> Summary {
        summarize(o, requested, "Trash", Os::Mac, "blankr. panel", &[])
    }

    #[test]
    fn all_done_only_when_all_is_done() {
        let mut o = Outcome::default();
        assert_eq!(say(&o, 0).headline, "There was nothing to remove.");
        for i in 0..15 {
            o.done.push(done(&format!("i{i}"), 1000, Action::Trash));
        }
        assert_eq!(say(&o, 15).headline, "Moved 15 items to the Trash.");
        // Three more were asked for and did not go.
        for r in [Reason::Privacy, Reason::NeedsAdmin, Reason::InUse] {
            o.failed.push(fail("stuck", r));
        }
        let s = say(&o, 18);
        assert_eq!(s.headline, "Moved 15 of 18 items to the Trash. 3 could not be removed.");
        for r in 0..20 {
            let mut o = Outcome::default();
            o.done.push(done("a", 1, Action::Trash));
            o.failed.extend((0..=r % 4).map(|i| fail(&format!("f{i}"), Reason::Privacy)));
            let text = say(&o, 1 + (r % 4 + 1)).headline;
            assert!(text.contains("could not be removed") && !text.starts_with("Moved 1 item to"), "{text}");
        }
        let mut o = Outcome::default();
        o.done.push(done("a", 1, Action::Trash));
        o.done.push(done("b", 1, Action::Trash));
        o.failed.push(fail("c", Reason::NeedsAdmin));
        // The exact sentence the owner asked for.
        assert_eq!(say(&o, 3).headline, "Moved 2 of 3 items to the Trash. 1 could not be removed.");
    }

    #[test]
    fn items_still_waiting_from_before_stop_any_all_clear() {
        let mut o = Outcome::default();
        o.done.push(done("a", 1, Action::Trash));
        let others = [fail("older", Reason::Privacy)];
        let s = summarize(&o, 1, "Trash", Os::Mac, "p", &others);
        assert_eq!(s.headline, "Moved 1 item to the Trash. 1 other item still could not be removed.");
        assert_eq!(s.remaining.len(), 1);
        assert_eq!(s.fixes.len(), 1, "what is waiting still gets its fix");
    }

    #[test]
    fn nothing_removed_and_everything_failed() {
        let mut o = Outcome::default();
        o.failed.push(fail("a", Reason::Privacy));
        assert_eq!(say(&o, 1).headline, "Nothing was removed. 1 could not be removed.");
        assert!(!say(&o, 1).headline.contains("Moved"));
    }

    #[test]
    fn gone_items_count_as_done() {
        let mut o = Outcome::default();
        o.done.push(done("a", 1, Action::Trash));
        o.gone.push("/x/b".into());
        assert_eq!(say(&o, 2).headline, "Moved 2 items to the Trash.");
        o.failed.push(fail("c", Reason::InUse));
        assert_eq!(say(&o, 3).headline, "Moved 2 of 3 items to the Trash. 1 could not be removed.");
    }

    #[test]
    fn permanent_deletes_are_worded_as_such() {
        let mut o = Outcome::default();
        o.done.push(done("a", 5, Action::Delete));
        assert_eq!(say(&o, 1).headline, "Deleted 1 item from the Trash for good.");
        o.done.push(done("b", 5, Action::Trash));
        assert_eq!(say(&o, 2).headline, "Removed 2 items.");
        let mut o = Outcome::default();
        o.done.push(done("a", 5, Action::Delete));
        o.failed.push(Failure { action: Action::Delete, ..fail("b", Reason::NeedsAdmin) });
        assert_eq!(say(&o, 2).headline, "Deleted 1 of 2 items from the Trash for good. 1 could not be removed.");
    }

    #[test]
    fn items_not_reached_are_not_called_done() {
        let mut o = Outcome { cancelled: true, ..Outcome::default() };
        o.done.push(done("a", 5, Action::Trash));
        o.skipped.push(crate::cleaner::Request { path: "/x/b".into(), size: 1, action: Action::Trash });
        let s = say(&o, 2);
        assert_eq!(s.headline, "Moved 1 of 2 items to the Trash. 1 was not reached.");
        assert!(s.notes.iter().any(|n| n.starts_with("Stopped")));
    }

    #[test]
    fn each_remaining_item_has_a_path_and_a_reason() {
        let mut o = Outcome::default();
        o.failed.push(fail("a", Reason::Privacy));
        o.failed.push(fail("b", Reason::SystemProtected));
        let s = say(&o, 2);
        assert_eq!(s.remaining.len(), 2);
        assert_eq!(s.remaining[0].path, PathBuf::from("/x/a"));
        assert!(s.remaining[0].text.contains("Full Disk Access"));
        let lines = s.lines().join("\n");
        assert!(lines.contains("Still here:") && lines.contains("/x/a") && lines.contains("/x/b"));
        assert!(!lines.contains("Removed:"));
    }

    #[test]
    fn fixes_appear_only_for_the_failures_present() {
        let mut o = Outcome::default();
        o.failed.push(fail("a", Reason::InUse));
        o.failed.push(fail("b", Reason::Other("odd".into())));
        let s = say(&o, 2);
        assert!(s.fixes.is_empty());
        assert!(s.notes.iter().any(|n| n.contains("in use")));
        o.failed.push(fail("c", Reason::Privacy));
        o.failed.push(fail("d", Reason::Privacy));
        let s = say(&o, 4);
        assert_eq!(s.fixes.len(), 1);
        assert_eq!(s.fixes[0].fix, Fix::FullDiskAccess);
        assert_eq!(s.fixes[0].count, 2);
        assert!(s.fixes[0].why.contains("blankr. panel") && s.fixes[0].why.contains("2 of these"));
        o.failed.push(fail("e", Reason::NeedsAdmin));
        o.failed.push(fail("f", Reason::SystemProtected));
        let s = say(&o, 6);
        assert_eq!(s.fixes.iter().map(|f| f.fix).collect::<Vec<_>>(), [Fix::FullDiskAccess, Fix::Password]);
        assert!(s.fixes[1].why.contains("once"));
        let protected = s.notes.iter().find(|n| n.contains("System Integrity Protection")).unwrap();
        assert!(protected.contains("can't be removed") && protected.contains("nothing tries to get around"));
    }

    #[test]
    fn windows_never_offers_a_button_for_administrator_rights() {
        let mut o = Outcome::default();
        o.failed.push(fail("a", Reason::NeedsAdmin));
        o.failed.push(fail("b", Reason::InUse));
        let s = summarize(&o, 2, "Recycle Bin", Os::Windows, "", &[]);
        assert!(s.fixes.is_empty());
        assert!(s.notes.iter().any(|n| n.contains("program's own uninstaller") && n.contains("run as administrator")));
    }

    #[test]
    fn declined_prompt_is_said_plainly() {
        let mut o = Outcome { declined: true, ..Outcome::default() };
        o.failed.push(fail("a", Reason::NeedsAdmin));
        let s = say(&o, 1);
        assert_eq!(s.headline, "Nothing was removed. 1 could not be removed.");
        assert!(s.notes[0].contains("chose not to enter the password"));
    }

    #[test]
    fn long_lists_of_removed_items_are_cut_short() {
        let mut o = Outcome::default();
        for i in 0..12 {
            o.done.push(done(&format!("i{i}"), 2000, Action::Trash));
        }
        let s = say(&o, 12);
        assert_eq!(s.removed.len(), SHOWN);
        assert_eq!(s.removed_more, 4);
        assert_eq!(s.removed[0], "i0 (2 KB)");
        assert!(s.lines().contains(&"\u{2022} and 4 more".to_owned()));
    }

    #[test]
    fn locked_items_make_the_confirmation_mention_the_password() {
        let mut locked = found("com.foo.Bar", 10, Class::Safe, true);
        locked.locked = true;
        let (_, text) = confirm_apps(&[found("Foo.app", 10, Class::App, true), locked.clone()], "Trash");
        assert!(
            text.contains("macOS will ask for your Mac password (or Touch ID) once, for the 1 item marked with a lock")
        );
        locked.selected = false;
        let (_, text) = confirm_apps(&[found("Foo.app", 10, Class::App, true), locked], "Trash");
        assert!(!text.contains("password"));
    }

    #[test]
    fn advice_names_app_management_and_the_unlock_and_keeps_the_order() {
        let fail = |reason: Reason| Failure {
            path: PathBuf::from("/Applications/Foo.app"),
            reason,
            size: 1,
            action: Action::Trash,
        };
        let all = [
            fail(Reason::Locked),
            fail(Reason::NeedsAdmin),
            fail(Reason::AppManagement),
            fail(Reason::Privacy),
            fail(Reason::SystemProtected),
        ];
        let (notes, fixes) = advice(&all, Os::Mac, "blankr. helper");
        assert_eq!(
            fixes.iter().map(|f| f.fix).collect::<Vec<_>>(),
            [Fix::FullDiskAccess, Fix::AppManagement, Fix::Password, Fix::Unlock]
        );
        let app = fixes.iter().find(|f| f.fix == Fix::AppManagement).unwrap();
        assert!(app.why.contains("blankr. helper") && app.why.contains("App Management"));
        assert!(fixes.iter().find(|f| f.fix == Fix::Unlock).unwrap().why.contains("confirming each one"));
        assert_eq!(notes.len(), 1, "only the system protected item is a plain note: {notes:?}");
        // A locked or privacy item is never summed up as "all done".
        let outcome = Outcome { failed: vec![fail(Reason::Locked)], ..Outcome::default() };
        let s = summarize(&outcome, 1, "Trash", Os::Mac, "blankr. helper", &[]);
        assert!(s.headline.contains("Nothing was removed") && s.remaining[0].text.contains("locked"));
    }
}
