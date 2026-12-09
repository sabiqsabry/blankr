//! Words: sizes, confirmation texts and the report after cleaning.

use super::clutter::Scan;
use super::places::Class;
use super::remove::Outcome;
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
    (title, text.trim().to_owned())
}

/// The honest report: what was moved or deleted, and what could not be, and why.
pub fn outcome_lines(outcome: &Outcome, bin: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let (trashed, deleted) = (outcome.count(Action::Trash), outcome.count(Action::Delete));
    if trashed > 0 {
        lines.push(format!("{} moved to the {bin}.", format_size(outcome.trashed_bytes())));
    }
    if deleted > 0 {
        lines.push(format!("{} deleted for good from the {bin}.", format_size(outcome.deleted_bytes())));
    }
    if trashed == 0 && deleted == 0 {
        lines.push("Nothing was removed.".to_owned());
    }
    if outcome.cancelled {
        lines.push("Stopped before everything was done.".to_owned());
    }
    if !outcome.failed.is_empty() {
        lines.push(format!("{} could not be removed:", plural(outcome.failed.len(), "item", "items")));
        for failure in &outcome.failed {
            let name = failure.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            lines.push(format!("{name}: {}", failure.reason));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::remove::{Done, Failure};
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
        Found { path: PathBuf::from(format!("/x/{name}")), name: name.into(), what: "x", class, size, selected }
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
        let item = |n: &str, size| Item { path: PathBuf::from(n), name: n.into(), size, selected: true };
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

    #[test]
    fn outcome_text_is_honest() {
        let done = |n: &str, size, action| Done { path: PathBuf::from(format!("/x/{n}")), size, action };
        let mut o = Outcome::default();
        assert_eq!(outcome_lines(&o, "Trash"), vec!["Nothing was removed."]);
        o.done.push(done("a", 3_000_000, Action::Trash));
        o.done.push(done("b", 1_000_000, Action::Trash));
        o.done.push(done("c", 500_000, Action::Delete));
        o.failed.push(Failure { path: PathBuf::from("/x/stuck"), reason: "in use".into() });
        let lines = outcome_lines(&o, "Trash");
        assert_eq!(lines[0], "4.0 MB moved to the Trash.");
        assert_eq!(lines[1], "500 KB deleted for good from the Trash.");
        assert_eq!(lines[2], "1 item could not be removed:");
        assert_eq!(lines[3], "stuck: in use");
        o.cancelled = true;
        assert!(outcome_lines(&o, "Trash").iter().any(|l| l.starts_with("Stopped")));
    }
}
