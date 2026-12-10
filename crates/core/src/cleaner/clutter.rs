//! System clutter: what can be freed, in categories, found by looking and never by
//! touching. Each category lists direct children of one allowed folder, so every entry
//! can be ticked off by itself.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use super::gate::Gate;
use super::places::{bundle_id_of_entry, under};
use super::remove::Request;
use super::safety::{Action, Policy};
use super::scan::{Skipped, is_denied, measure};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    UserCaches,
    TempFiles,
    OldLogs,
    CrashReports,
    Trash,
    Orphans,
}

impl Category {
    pub const ALL: [Category; 6] = [
        Category::UserCaches,
        Category::TempFiles,
        Category::OldLogs,
        Category::CrashReports,
        Category::Trash,
        Category::Orphans,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Category::UserCaches => "App caches",
            Category::TempFiles => "Temporary files",
            Category::OldLogs => "Old logs",
            Category::CrashReports => "Crash reports",
            Category::Trash => "Trash",
            Category::Orphans => "Leftovers of removed apps",
        }
    }

    /// One plain sentence about what it is and what happens to it.
    pub fn blurb(self) -> &'static str {
        match self {
            Category::UserCaches => {
                "Apps rebuild these when they need them. Untouched for a day or more; apps that are open are skipped."
            }
            Category::TempFiles => "Files in your temporary folder that nothing has touched for 3 days.",
            Category::OldLogs => "Log files that are more than 30 days old.",
            Category::CrashReports => "Reports made when an app crashed.",
            Category::Trash => "Emptying the Trash deletes these for good.",
            Category::Orphans => {
                "Caches, logs and saved state of apps that don't seem to be installed any more. This is a best guess, so none are ticked for you."
            }
        }
    }

    pub fn action(self) -> Action {
        if self == Category::Trash { Action::Delete } else { Action::Trash }
    }

    pub fn selected_by_default(self) -> bool {
        self != Category::Orphans
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub selected: bool,
    /// Only ownership or file permissions are in the way: moving it to the Trash asks for the
    /// Mac's password.
    pub locked: bool,
}

/// How much of a category is ticked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    None,
    /// Some, not all: shown as a mixed box.
    Some,
    All,
}

/// `part` as a share of `whole`, from 0.0 to 1.0. A zero whole gives 0.0, never NaN.
pub fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 { 0.0 } else { (part as f64 / whole as f64).clamp(0.0, 1.0) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryResult {
    pub category: Category,
    pub items: Vec<Item>,
}

impl CategoryResult {
    pub fn total(&self) -> u64 {
        self.items.iter().map(|i| i.size).sum()
    }

    /// All, some or none of the items are ticked.
    pub fn tick(&self) -> Tick {
        let on = self.items.iter().filter(|i| i.selected).count();
        if on == 0 {
            Tick::None
        } else if on == self.items.len() {
            Tick::All
        } else {
            Tick::Some
        }
    }

    /// Ticks or unticks everything. (A mixed box that is clicked becomes all ticked: the
    /// caller passes `true` for that.)
    pub fn set_all(&mut self, on: bool) {
        self.items.iter_mut().for_each(|i| i.selected = on);
    }

    /// How many ticked items need the password, and their size.
    pub fn selected_locked(&self) -> (usize, u64) {
        self.items.iter().filter(|i| i.selected && i.locked).fold((0, 0), |(n, b), i| (n + 1, b + i.size))
    }

    /// How many items are ticked, and their size.
    pub fn selected(&self) -> (usize, u64) {
        self.items.iter().filter(|i| i.selected).fold((0, 0), |(n, b), i| (n + 1, b + i.size))
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Totals {
    pub to_trash_count: usize,
    pub to_trash_bytes: u64,
    pub delete_count: usize,
    pub delete_bytes: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Scan {
    pub categories: Vec<CategoryResult>,
    /// Folders that were skipped because the system keeps them private.
    pub skipped: Skipped,
    pub cancelled: bool,
    /// Items in the Trash that cannot be emptied from here. They are not listed or counted.
    pub left_in_bin: usize,
}

impl Scan {
    /// Whether anything was skipped because the system keeps it private.
    pub fn skipped_private(&self) -> bool {
        !self.skipped.is_empty()
    }

    /// Adds what a look at only the skipped folders found. Items already listed keep their
    /// ticks and their place; `rescanned` are the folders that were read this time.
    pub fn merge(&mut self, other: Scan, rescanned: &[PathBuf]) {
        for result in other.categories {
            let Some(mine) = self.categories.iter_mut().find(|c| c.category == result.category) else {
                self.categories.push(result);
                continue;
            };
            for item in result.items {
                if !mine.items.iter().any(|i| i.path == item.path) {
                    mine.items.push(item);
                }
            }
            mine.items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        }
        self.skipped.update(rescanned, other.skipped);
        self.cancelled |= other.cancelled;
        self.left_in_bin = self.left_in_bin.max(other.left_in_bin);
    }

    /// This category's share of everything found, 0.0 to 1.0.
    pub fn share_of(&self, result: &CategoryResult) -> f64 {
        share(result.total(), self.found_bytes())
    }

    /// Ticked items that will need the Mac's password, and their size.
    pub fn selected_locked(&self) -> (usize, u64) {
        self.categories.iter().map(CategoryResult::selected_locked).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
    }

    /// Everything that was found, ticked or not.
    pub fn found_bytes(&self) -> u64 {
        self.categories.iter().map(CategoryResult::total).sum()
    }

    pub fn totals(&self) -> Totals {
        let mut totals = Totals::default();
        for result in &self.categories {
            let (count, bytes) = result.selected();
            if result.category.action() == Action::Delete {
                totals.delete_count += count;
                totals.delete_bytes += bytes;
            } else {
                totals.to_trash_count += count;
                totals.to_trash_bytes += bytes;
            }
        }
        totals
    }

    /// The ticked items as removal requests.
    pub fn requests(&self) -> Vec<Request> {
        let mut requests = Vec::new();
        for result in &self.categories {
            for item in result.items.iter().filter(|i| i.selected) {
                requests.push(Request { path: item.path.clone(), size: item.size, action: result.category.action() });
            }
        }
        requests
    }
}

/// An app that is open now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    pub bundle_id: Option<String>,
    pub name: String,
}

pub struct Context<'a> {
    pub now: SystemTime,
    pub running: &'a [RunningApp],
    /// Bundle identifiers of the installed apps (any case).
    pub installed_ids: &'a [String],
}

const DAY: Duration = Duration::from_secs(86_400);

struct Rule {
    /// Nothing inside may have changed more recently than this.
    min_age: Duration,
    skip_running: bool,
    selected: bool,
}

fn belongs_to_running(name: &str, running: &[RunningApp]) -> bool {
    let lower = name.to_lowercase();
    let stem = [".plist", ".savedstate", ".binarycookies"].iter().find_map(|s| lower.strip_suffix(s)).unwrap_or(&lower);
    running.iter().any(|app| {
        app.name.to_lowercase() == lower || app.bundle_id.as_deref().is_some_and(|id| under(stem, &id.to_lowercase()))
    })
}

/// Whether an entry named after a bundle identifier belongs to no installed or running app.
fn is_orphan(name: &str, ctx: &Context) -> bool {
    let Some(id) = bundle_id_of_entry(name) else { return false };
    let known = |other: &str| {
        let other = other.to_lowercase();
        under(&id, &other) || under(&other, &id)
    };
    !ctx.installed_ids.iter().any(|i| known(i))
        && !ctx.running.iter().any(|r| r.bundle_id.as_deref().is_some_and(known))
}

/// The entries of `dir` that the policy allows for `action`.
fn candidates(policy: &Policy, dir: &Path, action: Action, skipped: &mut Skipped) -> Vec<(PathBuf, String)> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            if is_denied(&e) {
                skipped.note(dir);
            }
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        // Sockets, devices and the like are not clutter.
        if !(kind.is_file() || kind.is_dir() || kind.is_symlink()) || policy.check(&path, action).is_err() {
            continue;
        }
        out.push((path, entry.file_name().to_string_lossy().into_owned()));
    }
    out
}

fn item(
    policy: &Policy,
    path: PathBuf,
    name: String,
    rule: &Rule,
    ctx: &Context,
    cancel: &AtomicBool,
    skipped: &mut Skipped,
) -> Option<Item> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    // What cannot be removed from here is not listed, not measured and not counted.
    let gate = policy.gate(&path);
    match gate {
        Gate::Never => return None,
        Gate::FullDiskAccess => {
            skipped.inside = true;
            return None;
        }
        Gate::Open | Gate::Password | Gate::Locked => {}
    }
    let size = measure(&path, cancel);
    skipped.inside |= size.denied;
    if !rule.min_age.is_zero() {
        let age = ctx.now.duration_since(size.newest?).unwrap_or_default();
        if age < rule.min_age {
            return None;
        }
    }
    if rule.skip_running && belongs_to_running(&name, ctx.running) {
        return None;
    }
    let selected = rule.selected && gate != Gate::Locked;
    Some(Item { path, name, size: size.bytes, selected, locked: gate == Gate::Password })
}

fn finish(scan: &mut Scan, category: Category, mut items: Vec<Item>) {
    if category.action() == Action::Delete {
        // Emptying is never done with the administrator's rights.
        let before = items.len();
        items.retain(|i| !i.locked);
        scan.left_in_bin += before - items.len();
    }
    items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    scan.categories.push(CategoryResult { category, items });
}

fn gather(
    policy: &Policy,
    dirs: &[PathBuf],
    category: Category,
    rule: &Rule,
    ctx: &Context,
    cancel: &AtomicBool,
    scan: &mut Scan,
) -> Vec<Item> {
    let mut items = Vec::new();
    for dir in dirs {
        for (path, name) in candidates(policy, dir, category.action(), &mut scan.skipped) {
            items.extend(item(policy, path, name, rule, ctx, cancel, &mut scan.skipped));
        }
    }
    items
}

/// Looks through the places clutter collects on a Mac. Read-only. `progress` is told
/// which category is being read; `cancel` ends the scan early with what was found so far.
pub fn scan_mac(
    policy: &Policy,
    home: &Path,
    user_temp: Option<&Path>,
    ctx: &Context,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Category),
) -> Scan {
    scan_mac_in(policy, home, user_temp, ctx, cancel, progress, None)
}

/// Looks again at only the given folders (the ones an earlier scan had to skip). Merge
/// the answer into the earlier one with [`Scan::merge`].
pub fn scan_mac_only(
    policy: &Policy,
    home: &Path,
    user_temp: Option<&Path>,
    ctx: &Context,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Category),
    only: &[PathBuf],
) -> Scan {
    scan_mac_in(policy, home, user_temp, ctx, cancel, progress, Some(only))
}

fn scan_mac_in(
    policy: &Policy,
    home: &Path,
    user_temp: Option<&Path>,
    ctx: &Context,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Category),
    only: Option<&[PathBuf]>,
) -> Scan {
    let wanted = |dir: &Path| only.is_none_or(|o| o.iter().any(|d| d == dir));
    let lib = home.join("Library");
    let mut scan = Scan::default();
    let rule = |category: Category, min_age: Duration, skip_running: bool| Rule {
        min_age,
        skip_running,
        selected: category.selected_by_default(),
    };

    // Caches: entries named after an app that isn't installed are "leftovers" instead.
    progress(Category::UserCaches);
    let mut caches = Vec::new();
    let mut orphans = Vec::new();
    let cache_rule = rule(Category::UserCaches, DAY, true);
    let orphan_rule = rule(Category::Orphans, DAY, false);
    let caches_dir = lib.join("Caches");
    let cache_entries = if wanted(&caches_dir) {
        candidates(policy, &caches_dir, Action::Trash, &mut scan.skipped)
    } else {
        Vec::new()
    };
    for (path, name) in cache_entries {
        let (target, rule) =
            if is_orphan(&name, ctx) { (&mut orphans, &orphan_rule) } else { (&mut caches, &cache_rule) };
        target.extend(item(policy, path, name, rule, ctx, cancel, &mut scan.skipped));
    }
    finish(&mut scan, Category::UserCaches, caches);

    progress(Category::TempFiles);
    let temp: Vec<PathBuf> = user_temp.map(Path::to_path_buf).into_iter().filter(|d| wanted(d)).collect();
    let items =
        gather(policy, &temp, Category::TempFiles, &rule(Category::TempFiles, 3 * DAY, true), ctx, cancel, &mut scan);
    finish(&mut scan, Category::TempFiles, items);

    progress(Category::OldLogs);
    let logs: Vec<PathBuf> = [lib.join("Logs")].into_iter().filter(|d| wanted(d)).collect();
    let items =
        gather(policy, &logs, Category::OldLogs, &rule(Category::OldLogs, 30 * DAY, false), ctx, cancel, &mut scan);
    finish(&mut scan, Category::OldLogs, items);

    progress(Category::CrashReports);
    let crash: Vec<PathBuf> = [lib.join("Logs/DiagnosticReports"), lib.join("Logs/CrashReporter")]
        .into_iter()
        .filter(|d| wanted(d))
        .collect();
    let items = gather(
        policy,
        &crash,
        Category::CrashReports,
        &rule(Category::CrashReports, Duration::ZERO, false),
        ctx,
        cancel,
        &mut scan,
    );
    finish(&mut scan, Category::CrashReports, items);

    progress(Category::Trash);
    let trash: Vec<PathBuf> = [home.join(".Trash")].into_iter().filter(|d| wanted(d)).collect();
    let items =
        gather(policy, &trash, Category::Trash, &rule(Category::Trash, Duration::ZERO, false), ctx, cancel, &mut scan);
    finish(&mut scan, Category::Trash, items);

    progress(Category::Orphans);
    let others = [lib.join("Saved Application State"), lib.join("HTTPStorages")];
    for dir in others.iter().filter(|d| wanted(d)) {
        for (path, name) in candidates(policy, dir, Action::Trash, &mut scan.skipped) {
            if is_orphan(&name, ctx) {
                orphans.extend(item(policy, path, name, &orphan_rule, ctx, cancel, &mut scan.skipped));
            }
        }
    }
    finish(&mut scan, Category::Orphans, orphans);

    scan.cancelled = cancel.load(Ordering::Relaxed);
    scan
}

/// The Windows equivalents: temporary files and crash dumps. (The Recycle Bin is read
/// by the panel, which asks the shell for it.)
pub fn scan_windows(
    policy: &Policy,
    local: &Path,
    temp: Option<&Path>,
    ctx: &Context,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Category),
) -> Scan {
    let mut scan = Scan::default();
    progress(Category::TempFiles);
    let temp: Vec<PathBuf> = temp.map(Path::to_path_buf).into_iter().collect();
    let rule = Rule { min_age: 3 * DAY, skip_running: false, selected: true };
    let items = gather(policy, &temp, Category::TempFiles, &rule, ctx, cancel, &mut scan);
    finish(&mut scan, Category::TempFiles, items);

    progress(Category::CrashReports);
    let wer = local.join("Microsoft").join("Windows").join("WER");
    let dirs = [local.join("CrashDumps"), wer.join("ReportArchive"), wer.join("ReportQueue")];
    let rule = Rule { min_age: Duration::ZERO, skip_running: false, selected: true };
    let items = gather(policy, &dirs, Category::CrashReports, &rule, ctx, cancel, &mut scan);
    finish(&mut scan, Category::CrashReports, items);

    scan.cancelled = cancel.load(Ordering::Relaxed);
    scan
}

/// Lowercased identifiers, for building [`Context::installed_ids`] from any source.
pub fn unique_ids(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let set: HashSet<String> = ids.into_iter().map(|i| i.to_lowercase()).collect();
    let mut ids: Vec<String> = set.into_iter().collect();
    ids.sort();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::testing::Tree;

    #[cfg(unix)]
    const OWN: &[&str] = &["Mine", "sibling", "com.mine", "com.sibling"];

    #[cfg(unix)]
    struct World {
        tree: Tree,
        policy: Policy,
    }

    #[cfg(unix)]
    fn world(name: &str) -> World {
        let tree = Tree::new(name);
        let policy = Policy::mac(&tree.home(), Some(&tree.temp()), OWN).unwrap();
        World { tree, policy }
    }

    #[cfg(unix)]
    fn make(w: &World, relative: &str, days: u64) -> PathBuf {
        let path = w.tree.home_file(relative, &[7; 4000]);
        // The folders made on the way too, so that only `days` decides.
        let home = w.tree.home();
        for folder in path.ancestors().take_while(|a| *a != home) {
            w.tree.age(folder, days);
        }
        path
    }

    #[cfg(unix)]
    fn age_dir(w: &World, relative: &str, days: u64) {
        w.tree.age(&w.tree.home().join(relative), days);
    }

    #[cfg(unix)]
    fn scan(w: &World, running: &[RunningApp], installed: &[&str]) -> Scan {
        let installed: Vec<String> = installed.iter().map(|s| (*s).to_owned()).collect();
        let ctx = Context { now: SystemTime::now(), running, installed_ids: &installed };
        scan_mac(&w.policy, &w.tree.home(), Some(&w.tree.temp()), &ctx, &AtomicBool::new(false), &mut |_| {})
    }

    fn names(scan: &Scan, category: Category) -> Vec<String> {
        let mut n: Vec<String> = scan
            .categories
            .iter()
            .find(|c| c.category == category)
            .unwrap()
            .items
            .iter()
            .map(|i| i.name.clone())
            .collect();
        n.sort();
        n
    }

    #[cfg(unix)]
    #[test]
    fn caches_skip_fresh_apple_own_hidden_and_running() {
        let w = world("caches");
        make(&w, "Library/Caches/com.old.Cache/blob", 3);
        make(&w, "Library/Caches/OldName/blob", 3);
        make(&w, "Library/Caches/com.fresh.Cache/blob", 0);
        make(&w, "Library/Caches/com.apple.Safari/blob", 9);
        make(&w, "Library/Caches/com.mine.app/blob", 9);
        make(&w, "Library/Caches/Mine/blob", 9);
        make(&w, "Library/Caches/.hidden/blob", 9);
        make(&w, "Library/Caches/com.running.App/blob", 9);
        make(&w, "Library/Caches/Spotify/blob", 9);
        let running = [
            RunningApp { bundle_id: Some("com.running.App".into()), name: "Running".into() },
            RunningApp { bundle_id: None, name: "Spotify".into() },
        ];
        let s = scan(&w, &running, &["com.old.cache", "com.running.app", "com.fresh.cache"]);
        assert_eq!(names(&s, Category::UserCaches), vec!["OldName", "com.old.Cache"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_is_as_new_as_its_newest_file() {
        let w = world("newest");
        make(&w, "Library/Caches/com.mixed.App/old", 9);
        make(&w, "Library/Caches/com.mixed.App/new", 0);
        age_dir(&w, "Library/Caches/com.mixed.App", 9);
        let s = scan(&w, &[], &["com.mixed.app"]);
        assert!(names(&s, Category::UserCaches).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn temp_files_need_three_days() {
        let w = world("temp");
        make(&w, "tmp/T/old.tmp", 4);
        make(&w, "tmp/T/recent.tmp", 2);
        make(&w, "tmp/T/com.apple.thing/x", 9);
        let s = scan(&w, &[], &[]);
        assert_eq!(names(&s, Category::TempFiles), vec!["old.tmp"]);
    }

    #[cfg(unix)]
    #[test]
    fn logs_need_thirty_days_and_crash_reports_are_their_own_category() {
        let w = world("logs");
        make(&w, "Library/Logs/old.log", 31);
        make(&w, "Library/Logs/new.log", 29);
        make(&w, "Library/Logs/com.apple.system.log", 99);
        make(&w, "Library/Logs/DiagnosticReports/crash1.ips", 1);
        make(&w, "Library/Logs/DiagnosticReports/crash2.ips", 90);
        make(&w, "Library/Logs/CrashReporter/old.crash", 50);
        age_dir(&w, "Library/Logs/DiagnosticReports", 90);
        age_dir(&w, "Library/Logs/CrashReporter", 90);
        let s = scan(&w, &[], &[]);
        assert_eq!(names(&s, Category::OldLogs), vec!["old.log"]);
        assert_eq!(names(&s, Category::CrashReports), vec!["crash1.ips", "crash2.ips", "old.crash"]);
    }

    #[cfg(unix)]
    #[test]
    fn trash_is_listed_for_deletion() {
        let w = world("trash");
        make(&w, ".Trash/thing.txt", 0);
        make(&w, ".Trash/folder/inner", 0);
        let s = scan(&w, &[], &[]);
        assert_eq!(names(&s, Category::Trash), vec!["folder", "thing.txt"]);
        assert_eq!(Category::Trash.action(), Action::Delete);
        let t = s.totals();
        assert_eq!(t.delete_count, 2);
        assert!(t.delete_bytes > 8000);
        assert_eq!(t.to_trash_count, 0);
    }

    #[cfg(unix)]
    #[test]
    fn leftovers_of_removed_apps_are_a_best_guess_and_not_ticked() {
        let w = world("orphans");
        make(&w, "Library/Caches/com.gone.App/blob", 3);
        make(&w, "Library/Caches/com.here.App/blob", 3);
        make(&w, "Library/Caches/com.here.App.helper/blob", 3);
        make(&w, "Library/Saved Application State/com.gone.App.savedState/data", 3);
        make(&w, "Library/Saved Application State/com.here.App.savedState/data", 3);
        make(&w, "Library/HTTPStorages/com.gone.Other/data", 3);
        make(&w, "Library/HTTPStorages/com.gone.Fresh/data", 0);
        make(&w, "Library/HTTPStorages/com.running.Other/data", 3);
        make(&w, "Library/Caches/plainfolder/data", 3);
        let running = [RunningApp { bundle_id: Some("com.running.other".into()), name: "R".into() }];
        let s = scan(&w, &running, &["com.here.app"]);
        assert_eq!(names(&s, Category::Orphans), vec!["com.gone.App", "com.gone.App.savedState", "com.gone.Other"]);
        assert_eq!(names(&s, Category::UserCaches), vec!["com.here.App", "com.here.App.helper", "plainfolder"]);
        let orphans = s.categories.iter().find(|c| c.category == Category::Orphans).unwrap();
        assert!(orphans.items.iter().all(|i| !i.selected));
        // Nothing appears twice.
        let mut all: Vec<&PathBuf> = s.categories.iter().flat_map(|c| c.items.iter().map(|i| &i.path)).collect();
        let before = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), before);
    }

    #[cfg(unix)]
    #[test]
    fn only_safe_classes_are_ever_orphans() {
        // Application Support, Containers and Preferences are never offered, even for
        // an app that isn't installed.
        let w = world("orphans-safe");
        make(&w, "Library/Application Support/com.gone.App/data", 99);
        make(&w, "Library/Containers/com.gone.App/data", 99);
        make(&w, "Library/Preferences/com.gone.App.plist", 99);
        make(&w, "Library/Group Containers/group.com.gone.App/data", 99);
        let s = scan(&w, &[], &[]);
        assert!(s.categories.iter().all(|c| c.items.is_empty()), "{s:?}");
    }

    #[cfg(unix)]
    #[test]
    fn totals_selection_and_requests() {
        let w = world("totals");
        make(&w, "Library/Caches/com.a.A/blob", 3);
        make(&w, "Library/Caches/com.b.B/blob", 3);
        make(&w, "Library/Caches/com.gone.G/blob", 3);
        make(&w, ".Trash/x", 0);
        let mut s = scan(&w, &[], &["com.a.a", "com.b.b"]);
        let t = s.totals();
        assert_eq!((t.to_trash_count, t.delete_count), (2, 1));
        assert_eq!(s.requests().len(), 3);
        assert!(s.found_bytes() > t.to_trash_bytes);
        s.categories[0].items[0].selected = false;
        assert_eq!(s.totals().to_trash_count, 1);
        let requests = s.requests();
        assert_eq!(requests.iter().filter(|r| r.action == Action::Delete).count(), 1);
        for r in &requests {
            assert!(w.policy.check(&r.path, r.action).is_ok(), "{r:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn every_listed_item_passes_the_gate() {
        let w = world("gate");
        for (rel, days) in [
            ("Library/Caches/com.a.A/blob", 3),
            ("tmp/T/f", 5),
            ("Library/Logs/o.log", 40),
            ("Library/Logs/DiagnosticReports/c.ips", 1),
            (".Trash/t", 0),
            ("Library/Saved Application State/com.z.Z.savedState/d", 3),
        ] {
            make(&w, rel, days);
        }
        let s = scan(&w, &[], &[]);
        let mut count = 0;
        for c in &s.categories {
            for i in &c.items {
                assert!(w.policy.check(&i.path, c.category.action()).is_ok(), "{:?}", i.path);
                count += 1;
            }
        }
        assert!(count >= 5);
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_ends_early() {
        let w = world("cancel");
        make(&w, "Library/Caches/com.a.A/blob", 3);
        let ctx = Context { now: SystemTime::now(), running: &[], installed_ids: &[] };
        let stop = AtomicBool::new(true);
        let s = scan_mac(&w.policy, &w.tree.home(), None, &ctx, &stop, &mut |_| {});
        assert!(s.cancelled);
        assert_eq!(s.found_bytes(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn progress_names_each_category_in_order() {
        let w = world("progress");
        let ctx = Context { now: SystemTime::now(), running: &[], installed_ids: &[] };
        let mut seen = Vec::new();
        scan_mac(&w.policy, &w.tree.home(), None, &ctx, &AtomicBool::new(false), &mut |c| seen.push(c));
        assert_eq!(seen.len(), 6);
        assert_eq!(seen[0], Category::UserCaches);
    }

    #[test]
    fn windows_scan() {
        let tree = Tree::new("win");
        let root = tree.root().to_path_buf();
        let app_data = root.join("AppData");
        let (roaming, local) = (app_data.join("Roaming"), app_data.join("Local"));
        let temp = local.join("Temp");
        for (rel, days) in [
            ("AppData/Local/Temp/old.tmp", 5),
            ("AppData/Local/Temp/new.tmp", 1),
            ("AppData/Local/CrashDumps/a.dmp", 1),
            ("AppData/Local/Microsoft/Windows/WER/ReportArchive/Report1/r.wer", 2),
            ("AppData/Local/Microsoft/Windows/WER/ReportQueue/Report2/r.wer", 2),
        ] {
            let p = tree.file(rel, &[1; 3000]);
            tree.age(&p, days);
        }
        let policy = Policy::windows(&roaming, &local, Some(&temp), &["Mine"]).unwrap();
        let ctx = Context { now: SystemTime::now(), running: &[], installed_ids: &[] };
        let s = scan_windows(&policy, &local, Some(&temp), &ctx, &AtomicBool::new(false), &mut |_| {});
        assert_eq!(names(&s, Category::TempFiles), vec!["old.tmp"]);
        assert_eq!(names(&s, Category::CrashReports), vec!["Report1", "Report2", "a.dmp"]);
        assert!(s.categories.iter().all(|c| c.category != Category::Trash));
    }

    #[test]
    fn unique_ids_are_lowercase_and_sorted() {
        assert_eq!(unique_ids(["B.c.D".to_owned(), "a.b.c".to_owned(), "b.c.d".to_owned()]), vec!["a.b.c", "b.c.d"]);
    }

    #[cfg(unix)]
    #[test]
    fn skipped_folders_are_rescanned_alone_and_merged() {
        use std::os::unix::fs::PermissionsExt;
        let w = world("rescan");
        make(&w, "Library/Caches/com.old.Cache/blob", 3);
        make(&w, "Library/Logs/old.log", 40);
        let logs = w.tree.home().join("Library/Logs");
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut first = scan(&w, &[], &["com.old.cache"]);
        if std::fs::read_dir(&logs).is_ok() {
            std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        assert!(first.skipped_private());
        assert!(first.skipped.dirs.contains(&logs), "{:?}", first.skipped.dirs);
        assert!(names(&first, Category::OldLogs).is_empty());
        // The user unticks the cache, then access arrives.
        first.categories[0].items[0].selected = false;
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ctx = Context { now: SystemTime::now(), running: &[], installed_ids: &[] };
        let only = first.skipped.dirs.clone();
        let mut looked = Vec::new();
        let second = scan_mac_only(
            &w.policy,
            &w.tree.home(),
            Some(&w.tree.temp()),
            &ctx,
            &AtomicBool::new(false),
            &mut |c| looked.push(c),
            &only,
        );
        // Only the skipped folder was read: the caches were not looked at again.
        assert!(names(&second, Category::UserCaches).is_empty());
        assert_eq!(names(&second, Category::OldLogs), vec!["old.log"]);
        first.merge(second, &only);
        assert_eq!(names(&first, Category::OldLogs), vec!["old.log"]);
        assert_eq!(names(&first, Category::UserCaches), vec!["com.old.Cache"], "no duplicates, nothing lost");
        assert!(!first.categories[0].items[0].selected, "selection kept");
        assert!(!first.skipped_private(), "nothing skipped any more");
    }

    #[test]
    fn a_merge_keeps_what_is_still_skipped() {
        let mut a = Scan::default();
        a.skipped.note(Path::new("/a"));
        a.skipped.note(Path::new("/b"));
        let mut b = Scan::default();
        b.skipped.note(Path::new("/b"));
        a.merge(b, &[PathBuf::from("/a"), PathBuf::from("/b")]);
        assert_eq!(a.skipped.dirs, vec![PathBuf::from("/b")]);
    }

    fn item_of(name: &str, size: u64, selected: bool, locked: bool) -> Item {
        Item { path: PathBuf::from(format!("/x/{name}")), name: name.into(), size, selected, locked }
    }

    #[test]
    fn shares_are_fractions_of_the_total_and_never_nan() {
        assert_eq!(share(0, 0), 0.0);
        assert_eq!(share(5, 0), 0.0);
        assert_eq!(share(0, 10), 0.0);
        assert_eq!(share(5, 10), 0.5);
        assert_eq!(share(10, 10), 1.0);
        assert_eq!(share(11, 10), 1.0, "clamped");
        assert_eq!(share(u64::MAX, u64::MAX), 1.0);
        let scan = Scan {
            categories: vec![
                CategoryResult { category: Category::UserCaches, items: vec![item_of("a", 750, true, false)] },
                CategoryResult { category: Category::OldLogs, items: vec![item_of("b", 250, true, false)] },
                CategoryResult { category: Category::CrashReports, items: Vec::new() },
            ],
            ..Scan::default()
        };
        let shares: Vec<f64> = scan.categories.iter().map(|c| scan.share_of(c)).collect();
        assert_eq!(shares, vec![0.75, 0.25, 0.0]);
        assert_eq!(Scan::default().share_of(&scan.categories[0]), 0.0, "an empty scan has no shares");
    }

    #[test]
    fn the_category_box_is_mixed_when_only_some_items_are_ticked() {
        let mut result = CategoryResult {
            category: Category::UserCaches,
            items: vec![item_of("a", 1, true, false), item_of("b", 1, false, false)],
        };
        assert_eq!(result.tick(), Tick::Some);
        result.set_all(true);
        assert_eq!(result.tick(), Tick::All);
        result.set_all(false);
        assert_eq!(result.tick(), Tick::None);
        let empty = CategoryResult { category: Category::OldLogs, items: Vec::new() };
        assert_eq!(empty.tick(), Tick::None);
    }

    #[cfg(unix)]
    #[test]
    fn what_can_never_be_removed_is_not_offered_or_counted() {
        use crate::cleaner::access::{Access, Reason};
        use crate::cleaner::gate::tests::Vault;
        let w = world("never");
        make(&w, "Library/Caches/com.old.Cache/blob", 3);
        make(&w, "Library/Caches/private-vault/blob", 3);
        make(&w, "Library/Caches/CloudKit/blob", 3);
        make(&w, "Library/Caches/FamilyCircle/blob", 3);
        make(&w, "Library/Caches/familycircled/blob", 3);
        let refused = make(&w, "Library/Caches/com.refused.App/blob", 3);
        let installed = vec!["com.old.cache".to_owned(), "com.refused.app".to_owned()];
        let ctx = Context { now: SystemTime::now(), running: &[], installed_ids: &installed };
        let run = |policy: &Policy| {
            scan_mac(policy, &w.tree.home(), Some(&w.tree.temp()), &ctx, &AtomicBool::new(false), &mut |_| {})
        };
        let base =
            || Policy::mac(&w.tree.home(), Some(&w.tree.temp()), OWN).unwrap().with_disk(std::sync::Arc::new(Vault));
        let s = run(&base());
        assert_eq!(names(&s, Category::UserCaches), ["com.old.Cache", "com.refused.App"]);
        assert!(s.skipped.inside && s.skipped.dirs.is_empty());
        // Refused for good the last time (also with Full Disk Access): never offered again.
        let memory = vec![(refused.parent().unwrap().to_path_buf(), Reason::SystemProtected)];
        let s = run(&base().remembering(memory).with_access(Access::Granted));
        assert_eq!(names(&s, Category::UserCaches), ["com.old.Cache"]);
        assert_eq!(s.found_bytes(), s.categories[0].items[0].size);
    }

    #[cfg(unix)]
    #[test]
    fn items_somebody_else_owns_are_marked_up_front() {
        use crate::cleaner::safety::current_uid;
        let w = world("locks");
        make(&w, "Library/Caches/com.old.Cache/blob", 3);
        make(&w, ".Trash/thing.txt", 0);
        let ours = scan(&w, &[], &["com.old.cache"]);
        assert!(ours.categories.iter().all(|c| c.items.iter().all(|i| !i.locked)));
        // The same disk seen by a user who owns none of it.
        let theirs = Policy::new(w.policy.roots().to_vec(), OWN, current_uid().map(|u| u.wrapping_add(1)));
        let installed = vec!["com.old.cache".to_owned()];
        let ctx = Context { now: SystemTime::now(), running: &[], installed_ids: &installed };
        let s = scan_mac(&theirs, &w.tree.home(), Some(&w.tree.temp()), &ctx, &AtomicBool::new(false), &mut |_| {});
        let caches = s.categories.iter().find(|c| c.category == Category::UserCaches).unwrap();
        assert!(caches.items[0].locked && caches.items[0].selected, "ticked, and will ask for the password");
        let bin = s.categories.iter().find(|c| c.category == Category::Trash).unwrap();
        assert!(bin.items.is_empty() && s.left_in_bin == 1, "not listed or counted");
        assert_eq!(s.selected_locked().0, 1);
    }
}
