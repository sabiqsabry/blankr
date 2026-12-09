//! App Manager logic with no platform code: which processes belong to which app, how
//! much memory an app uses, how the list is ordered and written, and when "Quit Apps on
//! Close" may close an app. The panel's `mac/apps.rs` and `win/apps.rs` only read the
//! system, call this, and draw what it decides.

use std::collections::{HashMap, HashSet};

/// One running process, as the system reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Full path of the program file (empty when it can't be read).
    pub path: String,
    /// Memory this process really uses, in bytes.
    pub memory: u64,
}

/// A process that is the front of an app: the one the user opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    pub pid: u32,
    /// Roots with the same key are one app and are added together.
    pub key: String,
    /// The app's own folder (`Name.app` on macOS), or the program file on Windows. Any
    /// process whose path lies inside it belongs to the app. May be empty.
    pub bundle: String,
}

/// An app and everything it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Family {
    pub key: String,
    /// Every process of the app, roots first.
    pub pids: Vec<u32>,
    pub memory: u64,
}

pub fn inside(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches(['/', '\\']);
    if folder.is_empty() || path.len() <= folder.len() {
        return false;
    }
    path.is_char_boundary(folder.len())
        && path[..folder.len()].eq_ignore_ascii_case(folder)
        && matches!(path.as_bytes()[folder.len()], b'/' | b'\\')
}

/// For each process, the index of the root it belongs to. A process belongs to the root
/// whose folder holds its program (the longest folder wins), otherwise to the root that
/// started it, directly or through other processes.
pub fn owners(procs: &[Proc], roots: &[Root]) -> Vec<Option<usize>> {
    let by_pid: HashMap<u32, usize> = roots.iter().enumerate().map(|(i, r)| (r.pid, i)).collect();
    let parent: HashMap<u32, u32> = procs.iter().map(|p| (p.pid, p.ppid)).collect();
    procs
        .iter()
        .map(|p| {
            if let Some(&i) = by_pid.get(&p.pid) {
                return Some(i);
            }
            let by_folder = roots
                .iter()
                .enumerate()
                .filter(|(_, r)| inside(&p.path, &r.bundle))
                .max_by_key(|(_, r)| r.bundle.len())
                .map(|(i, _)| i);
            if by_folder.is_some() {
                return by_folder;
            }
            // Up the chain of parents; the limit also stops a loop.
            let mut at = p.ppid;
            for _ in 0..64 {
                if let Some(&i) = by_pid.get(&at) {
                    return Some(i);
                }
                match parent.get(&at) {
                    Some(&next) if next != at && next != 0 => at = next,
                    _ => break,
                }
            }
            None
        })
        .collect()
}

/// One family per distinct root key, in the order the keys first appear in `roots`.
pub fn group(procs: &[Proc], roots: &[Root]) -> Vec<Family> {
    let owner = owners(procs, roots);
    let mut families: Vec<Family> = Vec::new();
    let mut slot: HashMap<&str, usize> = HashMap::new();
    for root in roots {
        slot.entry(&root.key).or_insert_with(|| {
            families.push(Family { key: root.key.clone(), pids: Vec::new(), memory: 0 });
            families.len() - 1
        });
    }
    // Roots first, so the front of the app leads its list.
    for root in roots {
        let family = &mut families[slot[root.key.as_str()]];
        if !family.pids.contains(&root.pid) {
            family.pids.push(root.pid);
        }
    }
    for (p, owner) in procs.iter().zip(owner) {
        let Some(i) = owner else { continue };
        let family = &mut families[slot[roots[i].key.as_str()]];
        if !family.pids.contains(&p.pid) {
            family.pids.push(p.pid);
        }
        family.memory = family.memory.saturating_add(p.memory);
    }
    families
}

// Ordering and writing

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    MemoryHigh,
    MemoryLow,
    Name,
}

impl Order {
    pub fn from_index(index: u32) -> Order {
        match index {
            1 => Order::MemoryLow,
            2 => Order::Name,
            _ => Order::MemoryHigh,
        }
    }

    pub fn index(self) -> u32 {
        match self {
            Order::MemoryHigh => 0,
            Order::MemoryLow => 1,
            Order::Name => 2,
        }
    }

    pub fn next(self) -> Order {
        Order::from_index((self.index() + 1) % 3)
    }

    pub fn label(self) -> &'static str {
        match self {
            Order::MemoryHigh => "Memory, high to low",
            Order::MemoryLow => "Memory, low to high",
            Order::Name => "Name",
        }
    }
}

/// What the list needs to know about each app to order it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: u32,
    pub name: String,
    pub memory: u64,
}

pub fn sort(entries: &mut [Entry], order: Order) {
    entries.sort_by(|a, b| {
        let by_name = || a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id));
        match order {
            Order::MemoryHigh => b.memory.cmp(&a.memory).then_with(by_name),
            Order::MemoryLow => a.memory.cmp(&b.memory).then_with(by_name),
            Order::Name => by_name(),
        }
    });
}

/// Share of the computer's memory, in percent.
pub fn percent(memory: u64, total: u64) -> f64 {
    if total == 0 { 0.0 } else { memory as f64 * 100.0 / total as f64 }
}

pub fn format_percent(value: f64) -> String {
    if value < 0.05 {
        "<0.1%".to_owned()
    } else if value < 10.0 {
        format!("{value:.1}%")
    } else {
        format!("{value:.0}%")
    }
}

/// "<1 MB", "480 MB" or "1.4 GB".
pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MB;
    if mb < 1.0 {
        "<1 MB".to_owned()
    } else if mb < 1000.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{:.1} GB", mb / 1024.0)
    }
}

// Which apps may be quit

/// Apps that keep the system running. They are not listed, and never closed.
pub fn is_essential(id: &str) -> bool {
    const NAMES: [&str; 14] = [
        "com.apple.finder",
        "com.apple.dock",
        "com.apple.loginwindow",
        "com.apple.systemuiserver",
        "com.apple.controlcenter",
        "com.apple.notificationcenterui",
        "com.apple.windowmanager",
        "explorer.exe",
        "dwm.exe",
        "winlogon.exe",
        "csrss.exe",
        "lockapp.exe",
        "searchhost.exe",
        "startmenuexperiencehost.exe",
    ];
    NAMES.iter().any(|n| n.eq_ignore_ascii_case(id))
}

/// Programs "Quit Apps on Close" never touches: everything from Apple on macOS,
/// the shell and system apps on Windows, and any `extra` (this program and its editor).
pub fn is_protected(id: &str, extra: &[String]) -> bool {
    const WINDOWS: [&str; 6] = [
        "applicationframehost.exe",
        "systemsettings.exe",
        "shellexperiencehost.exe",
        "textinputhost.exe",
        "taskmgr.exe",
        "sihost.exe",
    ];
    let lower = id.to_ascii_lowercase();
    is_essential(id)
        || lower.starts_with("com.apple.")
        || WINDOWS.contains(&lower.as_str())
        || extra.iter().any(|e| e.eq_ignore_ascii_case(id))
}

// The "Keep running" list

pub fn is_listed(list: &[String], id: &str) -> bool {
    list.iter().any(|e| e.eq_ignore_ascii_case(id))
}

/// Adds `id` unless it is there already. Returns whether the list changed.
pub fn keep(list: &mut Vec<String>, id: &str) -> bool {
    if id.is_empty() || is_listed(list, id) {
        return false;
    }
    list.push(id.to_owned());
    true
}

/// Removes `id`. Returns whether the list changed.
pub fn release(list: &mut Vec<String>, id: &str) -> bool {
    let before = list.len();
    list.retain(|e| !e.eq_ignore_ascii_case(id));
    list.len() != before
}

// Quit Apps on Close

/// An app seen on one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub pid: u32,
    /// Bundle id (macOS) or program name (Windows).
    pub id: String,
    /// Windows that look like ones a person opened (see [`is_window`]), counted over the
    /// whole app: its helper processes, minimised windows and other desktops included.
    pub windows: u32,
    /// It has an item in the menu bar or tray, so it is meant to stay running.
    pub status_item: bool,
    /// Hidden (⌘H): its windows are out of sight on purpose.
    pub hidden: bool,
}

/// The window layer of menu bar items.
pub const STATUS_LAYER: i64 = 25;

/// Smaller than this either way is a helper, a tooltip or a menu bar strip, not a window.
pub const SMALLEST_WINDOW: f64 = 100.0;

/// Whether a window from the system's full list is one a person could have opened. The
/// list holds many more: strips the size of the menu bar, 64-point helpers, invisible
/// windows and everything above layer 0 (menus, tooltips, the Dock, menu bar items).
pub fn is_window(layer: i64, alpha: f64, width: f64, height: f64) -> bool {
    layer == 0 && alpha > 0.0 && width >= SMALLEST_WINDOW && height >= SMALLEST_WINDOW
}

/// One window as the Accessibility interface lists it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AxWindow {
    /// "AXStandardWindow", "AXDialog", "AXDesktop" and so on.
    pub subrole: String,
    pub minimized: bool,
    /// Width and height, when the app says.
    pub size: Option<(f64, f64)>,
}

impl AxWindow {
    fn counts(&self) -> bool {
        self.subrole != "AXDesktop"
            && (self.minimized || self.size.is_none_or(|(w, h)| w >= SMALLEST_WINDOW && h >= SMALLEST_WINDOW))
    }
}

/// What the Accessibility interface says about one app: its windows, and whether it has a
/// menu bar item.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ax {
    pub windows: Vec<AxWindow>,
    pub status_item: bool,
}

impl Ax {
    /// Every window it lists, minimised ones too, except the desktop itself and tiny helper
    /// windows.
    pub fn count(&self) -> u32 {
        self.windows.iter().filter(|w| w.counts()).count() as u32
    }

    /// Ordinary windows only, not the questions an app asks about quitting.
    pub fn documents(&self) -> u32 {
        self.windows.iter().filter(|w| w.counts() && w.subrole == "AXStandardWindow").count() as u32
    }
}

/// What the Accessibility check means for an app that looks windowless.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Both views agree: no windows. Ask it to quit.
    Quit,
    /// It has a window, or a menu bar item.
    Stay,
    /// Could not be read (no permission, or the app did not answer). Nothing is quit.
    Unknown,
}

/// `invisible` is how many fully transparent windows the window server shows for the app:
/// some apps keep one for good, and Accessibility lists it like any other.
pub fn judge(ax: Option<&Ax>, invisible: u32) -> Outcome {
    match ax {
        None => Outcome::Unknown,
        Some(ax) if ax.status_item || ax.count() > invisible => Outcome::Stay,
        Some(_) => Outcome::Quit,
    }
}

/// How many checks in a row must find no windows.
pub const CHECKS: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    /// Nothing asked yet.
    #[default]
    Idle,
    /// Looks windowless; waiting for the Accessibility answer.
    Verifying,
    /// Asked to quit, once. It stays this way, whatever the app answers, until an ordinary
    /// window of its own shows up again, so an app that refuses is not asked in a loop.
    Asked { probing: bool },
}

#[derive(Default)]
struct Track {
    had_window: bool,
    empty_checks: u8,
    phase: Phase,
}

/// What one check wants done.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Check {
    /// Apps with no windows for `CHECKS` checks in a row: ask the Accessibility interface,
    /// then call [`CloseWatch::settle`].
    pub verify: Vec<u32>,
    /// Apps that were asked to quit and now show a window again: look whether it is an
    /// ordinary one, then call [`CloseWatch::probed`].
    pub probe: Vec<u32>,
}

/// Decides, check by check, which apps lost their last window.
#[derive(Default)]
pub struct CloseWatch {
    tracks: HashMap<u32, Track>,
}

impl CloseWatch {
    /// Forgets everything, for when the feature is switched off.
    pub fn reset(&mut self) {
        self.tracks.clear();
    }

    /// How many apps are being watched.
    pub fn watching(&self) -> usize {
        self.tracks.len()
    }

    /// Feeds one check. An app must have shown a window since it was first seen, and show
    /// none on `CHECKS` checks in a row; only then is it passed on to be verified. Hidden
    /// apps, menu bar apps, protected apps and the `excluded` ones are not watched at all.
    pub fn check(&mut self, seen: &[Seen], excluded: &[String], protected: &[String]) -> Check {
        let mut now = HashSet::new();
        let mut out = Check::default();
        for app in seen {
            if app.status_item || is_listed(excluded, &app.id) || is_protected(&app.id, protected) {
                continue;
            }
            now.insert(app.pid);
            let track = self.tracks.entry(app.pid).or_default();
            if app.hidden {
                track.empty_checks = 0;
                continue;
            }
            match (app.windows > 0, track.phase) {
                (true, Phase::Asked { probing }) => {
                    if !probing {
                        track.phase = Phase::Asked { probing: true };
                        out.probe.push(app.pid);
                    }
                }
                (true, _) => *track = Track { had_window: true, ..Track::default() },
                (false, Phase::Idle) if track.had_window => {
                    track.empty_checks += 1;
                    if track.empty_checks >= CHECKS {
                        track.phase = Phase::Verifying;
                        out.verify.push(app.pid);
                    }
                }
                (false, Phase::Asked { probing: true }) => track.phase = Phase::Asked { probing: false },
                (false, _) => {}
            }
        }
        self.tracks.retain(|pid, _| now.contains(pid));
        out
    }

    /// The answer for an app from `Check::verify`. Returns whether to ask it to quit. When
    /// it is not asked, it has to be windowless for `CHECKS` more checks before the next try.
    pub fn settle(&mut self, pid: u32, outcome: Outcome) -> bool {
        let Some(track) = self.tracks.get_mut(&pid).filter(|t| t.phase == Phase::Verifying) else { return false };
        track.empty_checks = 0;
        if outcome == Outcome::Quit {
            track.phase = Phase::Asked { probing: false };
            true
        } else {
            track.phase = Phase::Idle;
            false
        }
    }

    /// The answer for an app from `Check::probe`: with an ordinary window of its own it is
    /// a normal app again, and may be asked after that window closes.
    pub fn probed(&mut self, pid: u32, ordinary_windows: u32) {
        let Some(track) = self.tracks.get_mut(&pid) else { return };
        if matches!(track.phase, Phase::Asked { .. }) {
            if ordinary_windows > 0 {
                *track = Track { had_window: true, ..Track::default() };
            } else {
                track.phase = Phase::Asked { probing: false };
            }
        }
    }
}

/// What the switch is doing, for the line under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watching {
    Off,
    /// Switched on, but macOS has not given the Accessibility permission, so nothing is quit.
    NeedsPermission,
    Apps(usize),
}

impl Watching {
    pub fn describe(self) -> String {
        match self {
            Watching::Off => "Quits an app when its last window closes.".to_owned(),
            Watching::NeedsPermission => "Waiting for the Accessibility permission.".to_owned(),
            Watching::Apps(1) => "Watching 1 app.".to_owned(),
            Watching::Apps(n) => format!("Watching {n} apps."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, path: &str, memory: u64) -> Proc {
        Proc { pid, ppid, path: path.to_owned(), memory }
    }

    fn r(pid: u32, key: &str, bundle: &str) -> Root {
        Root { pid, key: key.to_owned(), bundle: bundle.to_owned() }
    }

    #[test]
    fn helpers_join_their_app_by_folder_and_by_parent() {
        let procs = [
            p(1, 0, "/sbin/launchd", 5),
            p(100, 1, "/Applications/Browser.app/Contents/MacOS/Browser", 300),
            p(101, 100, "/Applications/Browser.app/Contents/Frameworks/Helper.app/Contents/MacOS/Helper", 200),
            p(102, 1, "/Applications/Browser.app/Contents/Frameworks/Helper (GPU)", 100),
            p(103, 101, "/usr/bin/odd", 50),
            p(200, 1, "/Applications/Notes.app/Contents/MacOS/Notes", 70),
            p(300, 1, "/usr/sbin/cfprefsd", 9),
        ];
        let roots = [r(100, "browser", "/Applications/Browser.app"), r(200, "notes", "/Applications/Notes.app")];
        let families = group(&procs, &roots);
        assert_eq!(families[0].memory, 650);
        assert_eq!(families[0].pids, vec![100, 101, 102, 103]);
        assert_eq!(families[1].memory, 70);
    }

    #[test]
    fn a_folder_must_match_whole_names_and_the_longest_one_wins() {
        assert!(!inside("/Applications/Browser.app2/x", "/Applications/Browser.app"));
        assert!(inside("/Applications/Browser.app/x", "/Applications/Browser.app/"));
        let procs = [p(5, 1, "/A.app/Contents/B.app/x", 10)];
        let roots = [r(1, "a", "/A.app"), r(2, "b", "/A.app/Contents/B.app")];
        assert_eq!(owners(&procs, &roots), vec![Some(1)]);
    }

    #[test]
    fn roots_with_one_key_are_added_together_and_loops_end() {
        let procs = [
            p(10, 1, "C:\\x\\a.exe", 4),
            p(11, 1, "C:\\x\\a.exe", 6),
            p(12, 11, "C:\\y\\b.exe", 1),
            p(20, 21, "", 1),
            p(21, 20, "", 1),
        ];
        let roots = [r(10, "a", "C:\\x\\a.exe"), r(11, "a", "C:\\x\\a.exe")];
        let families = group(&procs, &roots);
        assert_eq!(families.len(), 1);
        assert_eq!(families[0].memory, 11);
        assert_eq!(families[0].pids, vec![10, 11, 12]);
    }

    #[test]
    fn sorts_and_breaks_ties_by_name() {
        let e = |id, name: &str, memory| Entry { id, name: name.to_owned(), memory };
        let mut list = vec![e(1, "b", 5), e(2, "A", 5), e(3, "c", 9)];
        sort(&mut list, Order::MemoryHigh);
        assert_eq!(list.iter().map(|x| x.id).collect::<Vec<_>>(), [3, 2, 1]);
        sort(&mut list, Order::MemoryLow);
        assert_eq!(list.iter().map(|x| x.id).collect::<Vec<_>>(), [2, 1, 3]);
        sort(&mut list, Order::Name);
        assert_eq!(list.iter().map(|x| x.id).collect::<Vec<_>>(), [2, 1, 3]);
        assert_eq!(Order::Name.next(), Order::MemoryHigh);
        assert_eq!(Order::from_index(Order::MemoryLow.index()), Order::MemoryLow);
    }

    #[test]
    fn writes_sizes_and_percent() {
        assert_eq!(format_size(100), "<1 MB");
        assert_eq!(format_size(480 * 1024 * 1024), "480 MB");
        assert_eq!(format_size(1536 * 1024 * 1024), "1.5 GB");
        assert_eq!(format_size(1000 * 1024 * 1024), "1.0 GB");
        assert_eq!(percent(1, 0), 0.0);
        assert_eq!(format_percent(percent(1, 10000)), "<0.1%");
        assert_eq!(format_percent(3.04), "3.0%");
        assert_eq!(format_percent(12.4), "12%");
    }

    #[test]
    fn keeps_and_releases_without_repeats() {
        let mut list = Vec::new();
        assert!(keep(&mut list, "com.x.App"));
        assert!(!keep(&mut list, "COM.X.APP"));
        assert!(!keep(&mut list, ""));
        assert!(release(&mut list, "com.x.app"));
        assert!(!release(&mut list, "com.x.app"));
        assert!(list.is_empty());
    }

    #[test]
    fn system_apps_are_protected() {
        assert!(is_protected("com.apple.Safari", &[]));
        assert!(is_protected("com.apple.finder", &[]));
        assert!(is_essential("com.apple.dock") && !is_essential("com.apple.Safari"));
        assert!(is_protected("Explorer.EXE", &[]));
        assert!(is_protected("com.me.editor", &["com.me.editor".to_owned()]));
        assert!(!is_protected("org.mozilla.firefox", &[]));
    }

    fn seen(pid: u32, windows: u32) -> Seen {
        Seen { pid, id: "com.x.app".to_owned(), windows, status_item: false, hidden: false }
    }

    impl Seen {
        fn with(mut self, windows: u32) -> Seen {
            self.windows = windows;
            self
        }
    }

    /// Runs a check and answers every verification with `outcome`; returns who is asked.
    fn step(w: &mut CloseWatch, apps: &[Seen], outcome: Outcome) -> Vec<u32> {
        let check = w.check(apps, &[], &[]);
        check.verify.into_iter().filter(|&pid| w.settle(pid, outcome)).collect()
    }

    #[test]
    fn only_real_looking_windows_count() {
        // An ordinary window, also a small one such as a calculator.
        assert!(is_window(0, 1.0, 1280.0, 800.0));
        assert!(is_window(0, 1.0, 230.0, 320.0));
        // The strips and helpers every app has in the full list.
        assert!(!is_window(0, 1.0, 2560.0, 30.0));
        assert!(!is_window(0, 1.0, 2048.0, 46.0));
        assert!(!is_window(0, 1.0, 64.0, 64.0));
        // Invisible, menus, tooltips, the Dock, menu bar items.
        assert!(!is_window(0, 0.0, 800.0, 600.0));
        assert!(!is_window(8, 1.0, 800.0, 600.0));
        assert!(!is_window(STATUS_LAYER, 1.0, 800.0, 600.0));
        assert!(!is_window(-1, 1.0, 800.0, 600.0));
    }

    fn win(subrole: &str, minimized: bool, size: Option<(f64, f64)>) -> AxWindow {
        AxWindow { subrole: subrole.to_owned(), minimized, size }
    }

    #[test]
    fn accessibility_counts_every_real_window() {
        let big = Some((800.0, 600.0));
        let ax = |windows: Vec<AxWindow>, status_item| Ax { windows, status_item };
        assert_eq!(ax(vec![], false).count(), 0);
        // The desktop is not a window; a tiny helper is not; a minimised one is, however small.
        assert_eq!(ax(vec![win("AXDesktop", false, big)], false).count(), 0);
        assert_eq!(ax(vec![win("AXStandardWindow", false, Some((20.0, 20.0)))], false).count(), 0);
        assert_eq!(ax(vec![win("AXStandardWindow", true, Some((20.0, 20.0)))], false).count(), 1);
        // No size given: counted, to be careful.
        assert_eq!(ax(vec![win("AXUnknown", false, None)], false).count(), 1);
        let mixed = ax(
            vec![win("AXStandardWindow", false, big), win("AXDialog", false, big), win("AXDesktop", false, big)],
            false,
        );
        assert_eq!(mixed.count(), 2);
        assert_eq!(mixed.documents(), 1);
    }

    #[test]
    fn accessibility_must_agree_before_anything_is_quit() {
        let big = Some((800.0, 600.0));
        let ax = |windows: Vec<AxWindow>, status_item| Ax { windows, status_item };
        assert_eq!(judge(None, 0), Outcome::Unknown);
        assert_eq!(judge(Some(&ax(vec![], false)), 0), Outcome::Quit);
        assert_eq!(judge(Some(&ax(vec![win("AXDesktop", false, big)], false)), 0), Outcome::Quit);
        assert_eq!(judge(Some(&ax(vec![win("AXDialog", false, big)], false)), 0), Outcome::Stay);
        assert_eq!(judge(Some(&ax(vec![], true)), 0), Outcome::Stay);
        // An app that keeps one invisible window for good: it does not count, a second one does.
        let one = ax(vec![win("AXStandardWindow", false, big)], false);
        assert_eq!(judge(Some(&one), 1), Outcome::Quit);
        let two = ax(vec![win("AXStandardWindow", false, big), win("AXStandardWindow", true, big)], false);
        assert_eq!(judge(Some(&two), 1), Outcome::Stay);
    }

    #[test]
    fn asks_after_two_empty_checks_once() {
        let mut w = CloseWatch::default();
        assert!(step(&mut w, &[seen(1, 1)], Outcome::Quit).is_empty());
        assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
        assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
        // Not again, however long it stays open without windows.
        for _ in 0..5 {
            assert_eq!(w.check(&[seen(1, 0)], &[], &[]), Check::default());
        }
    }

    #[test]
    fn an_app_with_another_window_is_not_asked() {
        let mut w = CloseWatch::default();
        for windows in [2, 1, 1, 1] {
            assert!(step(&mut w, &[seen(1, windows)], Outcome::Quit).is_empty());
        }
        // The last one closes.
        assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
        assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
    }

    #[test]
    fn a_short_gap_does_not_count() {
        let mut w = CloseWatch::default();
        w.check(&[seen(1, 1)], &[], &[]);
        w.check(&[seen(1, 0)], &[], &[]);
        w.check(&[seen(1, 1)], &[], &[]);
        assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
    }

    #[test]
    fn apps_that_never_had_a_window_are_left_alone() {
        let mut w = CloseWatch::default();
        for _ in 0..5 {
            assert_eq!(w.check(&[seen(1, 0)], &[], &[]), Check::default());
        }
    }

    #[test]
    fn excluded_protected_and_tray_apps_are_left_alone() {
        let mut w = CloseWatch::default();
        let mut tray = seen(3, 1);
        tray.status_item = true;
        let apple = Seen { pid: 2, id: "com.apple.Notes".to_owned(), ..seen(2, 1) };
        let all = |a: u32, b: u32, c: u32| [seen(1, a), apple.clone().with(b), tray.clone().with(c)];
        let listed = ["COM.X.APP".to_owned()];
        w.check(&all(1, 1, 1), &listed, &[]);
        assert_eq!(w.check(&all(0, 0, 0), &listed, &[]), Check::default());
        assert_eq!(w.check(&all(0, 0, 0), &listed, &[]), Check::default());
        // Removed from the list, the app still has to be seen with a window first.
        assert_eq!(w.check(&all(0, 0, 0), &[], &[]), Check::default());
        assert_eq!(w.check(&all(0, 0, 0), &[], &[]), Check::default());
        // The panel itself, named in `protected`, is never watched.
        let own = ["com.x.app".to_owned()];
        w.check(&[seen(1, 1)], &[], &own);
        assert_eq!(w.check(&[seen(1, 0)], &[], &own), Check::default());
        assert_eq!(w.watching(), 0);
    }

    #[test]
    fn a_hidden_app_is_never_asked_and_its_count_starts_again() {
        let mut w = CloseWatch::default();
        let hidden = |pid, windows| Seen { hidden: true, ..seen(pid, windows) };
        w.check(&[seen(1, 1)], &[], &[]);
        w.check(&[seen(1, 0)], &[], &[]);
        // Hidden with nothing showing: not counted, and the count before is forgotten.
        for _ in 0..4 {
            assert_eq!(w.check(&[hidden(1, 0)], &[], &[]), Check::default());
        }
        assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
        assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
    }

    #[test]
    fn nothing_is_quit_unless_accessibility_agrees() {
        for outcome in [Outcome::Stay, Outcome::Unknown] {
            let mut w = CloseWatch::default();
            step(&mut w, &[seen(1, 1)], outcome);
            step(&mut w, &[seen(1, 0)], outcome);
            assert!(step(&mut w, &[seen(1, 0)], outcome).is_empty());
            // Tried again after two more empty checks, not on every check.
            assert_eq!(w.check(&[seen(1, 0)], &[], &[]), Check::default());
            let again = w.check(&[seen(1, 0)], &[], &[]);
            assert_eq!(again.verify, vec![1]);
            assert!(!w.settle(1, outcome));
            // Once it can be read and agrees, it is asked.
            w.check(&[seen(1, 0)], &[], &[]);
            assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
        }
    }

    #[test]
    fn an_answer_that_arrives_late_or_twice_is_ignored() {
        let mut w = CloseWatch::default();
        assert!(!w.settle(1, Outcome::Quit));
        w.check(&[seen(1, 1)], &[], &[]);
        w.check(&[seen(1, 0)], &[], &[]);
        let check = w.check(&[seen(1, 0)], &[], &[]);
        assert_eq!(check.verify, vec![1]);
        // A window came back while Accessibility was being asked.
        w.check(&[seen(1, 1)], &[], &[]);
        assert!(!w.settle(1, Outcome::Quit));
        assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
        assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
        assert!(!w.settle(1, Outcome::Quit));
    }

    #[test]
    fn an_app_that_refuses_is_not_asked_again_by_its_own_question() {
        let mut w = CloseWatch::default();
        step(&mut w, &[seen(1, 1)], Outcome::Quit);
        step(&mut w, &[seen(1, 0)], Outcome::Quit);
        assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
        // Its "really quit?" question appears, is answered with Cancel, and goes away.
        let shown = w.check(&[seen(1, 1)], &[], &[]);
        assert_eq!(shown.probe, vec![1]);
        w.probed(1, 0);
        for _ in 0..6 {
            let check = w.check(&[seen(1, 0)], &[], &[]);
            assert!(check.verify.is_empty());
        }
        // The question again, for a long while: asked about each check, never quit.
        assert_eq!(w.check(&[seen(1, 1)], &[], &[]).probe, vec![1]);
        // A probe in flight is not repeated.
        assert!(w.check(&[seen(1, 1)], &[], &[]).probe.is_empty());
        w.probed(1, 0);
        // The person opens a real window and closes it: asked again.
        assert_eq!(w.check(&[seen(1, 1)], &[], &[]).probe, vec![1]);
        w.probed(1, 1);
        assert!(w.check(&[seen(1, 1)], &[], &[]).probe.is_empty());
        assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
        assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
    }

    #[test]
    fn the_line_under_the_switch_says_what_is_happening() {
        assert_eq!(Watching::Apps(1).describe(), "Watching 1 app.");
        assert_eq!(Watching::Apps(12).describe(), "Watching 12 apps.");
        assert!(Watching::NeedsPermission.describe().contains("Accessibility"));
        assert!(Watching::Off.describe().contains("last window"));
    }

    #[test]
    fn a_quit_app_is_forgotten_and_a_new_run_starts_clean() {
        let mut w = CloseWatch::default();
        w.check(&[seen(1, 1)], &[], &[]);
        w.check(&[], &[], &[]);
        // The same pid number reused by an app that has not shown a window.
        for _ in 0..3 {
            assert_eq!(w.check(&[seen(1, 0)], &[], &[]), Check::default());
        }
        w.reset();
        assert_eq!(w.watching(), 0);
    }
}
