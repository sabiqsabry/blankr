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
//
// Two tiers, chosen on every check by whether the Accessibility permission works:
//
// * `Trust::Full`: an app with no windows for `CHECKS` checks is asked through the
//   Accessibility interface, which knows exactly which windows are real, and is quit only if
//   that agrees.
// * `Trust::Basic`: no permission, so only the window server's public data and the app's own
//   state are available. The same decision is made much more strictly (see `Seen::present`
//   and `BASIC_CHECKS`), and an app that does not leave is not asked again and again.
//
// In both, an app is watched only after it has shown a window, is never hidden, still
// starting, excluded or protected, and is asked with a normal quit, never forced.

/// An app seen on one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub pid: u32,
    /// Bundle id (macOS) or program name (Windows).
    pub id: String,
    /// Windows that look like ones a person opened (see [`is_window`]), counted over the
    /// whole app: its helper processes and other desktops included, minimised ones not
    /// (those are in `present`).
    pub windows: u32,
    /// Everything `windows` counts plus windows that are not on screen but that the window
    /// server still keeps on a desktop: minimised windows, and windows an app closed but
    /// kept. Used only without the Accessibility permission, where "not on screen" cannot
    /// be told from "minimised".
    pub present: u32,
    /// Windows above the normal layer that are on screen or on a desktop: the questions an
    /// app asks (save, quit?, errors) and floating panels.
    pub dialogs: u32,
    /// It has an item in the menu bar or tray. Only reported: such an app quits like any
    /// other, and the person excludes the ones that should stay.
    pub status_item: bool,
    /// Hidden (⌘H): its windows are out of sight on purpose.
    pub hidden: bool,
    /// The app has finished starting.
    pub launched: bool,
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

/// A sizeable window above the normal layer but below menu bar items: an alert, a
/// floating panel. Whether it is really open is up to the caller (on screen or on a desktop).
pub fn is_dialog(layer: i64, alpha: f64, width: f64, height: f64) -> bool {
    (1..STATUS_LAYER).contains(&layer) && alpha > 0.0 && width >= SMALLEST_WINDOW && height >= SMALLEST_WINDOW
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

/// What the Accessibility interface says about one app: its windows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ax {
    pub windows: Vec<AxWindow>,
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
    /// It has a window (a minimised one too).
    Stay,
    /// Could not be read (the app did not answer). Nothing is quit.
    Unknown,
}

/// `invisible` is how many fully transparent windows the window server shows for the app:
/// some apps keep one for good, and Accessibility lists it like any other.
pub fn judge(ax: Option<&Ax>, invisible: u32) -> Outcome {
    match ax {
        None => Outcome::Unknown,
        Some(ax) if ax.count() > invisible => Outcome::Stay,
        Some(_) => Outcome::Quit,
    }
}

/// How the apps can be checked right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// The Accessibility permission works.
    Full,
    /// It does not: only the window server's list and the app's own state.
    Basic,
}

/// With Accessibility: how many checks in a row must find no windows.
pub const CHECKS: u8 = 2;

/// Without it: more, because nothing confirms. With a 1.5 s check this is 6 seconds, long
/// enough for an app that closes one window and opens another, or a desktop switch.
pub const BASIC_CHECKS: u8 = 4;

/// Without Accessibility an ordinary window must be seen this many checks in a row to count
/// as "the app is in use again" after it was asked to quit, so a short question does not.
const BASIC_RETURN: u8 = 3;

/// Without Accessibility an app that is asked twice and still runs is left alone for good.
const BASIC_ASKS: u8 = 2;

/// With Accessibility, after the app said it has a window (or did not answer) it is not asked
/// again until what the window server shows for it changes, or this many checks have passed.
const HELD_CHECKS: u8 = 10;

/// Checks to wait after asking before saying that the app is still running.
const GRACE: u8 = 3;

/// Why an app is, or is not, quit. The last reason for each app is what the log and the
/// "Why didn't it quit?" tip say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Excluded,
    Protected,
    Starting,
    Hidden,
    /// Not seen with a window since watching began, so it is not an app whose window closed.
    NoWindowYet,
    HasWindow(u32),
    /// Without Accessibility: no ordinary window, but a minimised, kept or other-desktop
    /// window, or a question or panel, is still there.
    CoveredWindow,
    /// No windows for this many checks in a row, of this many needed.
    Counting(u8, u8),
    /// Waiting for the app's own answer about its windows.
    Asking,
    /// The app says it still has a window (a minimised one, say).
    AxFoundWindow,
    /// The app did not answer.
    AxUnreadable,
    /// The quit was about to be sent and was not, so it waits again.
    LastLook,
    /// Asked to quit.
    Asked,
    /// Asked, and it is still running: it said no or is asking the person.
    AskedStillRunning,
    /// Asked twice without Accessibility, still running: left alone.
    GaveUp,
}

impl Why {
    /// A short word for the log.
    pub fn label(self) -> &'static str {
        match self {
            Why::Excluded => "excluded",
            Why::Protected => "protected",
            Why::Starting => "starting",
            Why::Hidden => "hidden",
            Why::NoWindowYet => "no-window-seen-yet",
            Why::HasWindow(_) => "has-window",
            Why::CoveredWindow => "minimised-other-desktop-or-dialog",
            Why::Counting(..) => "no-windows-counting",
            Why::Asking => "asking-accessibility",
            Why::AxFoundWindow => "accessibility-found-window",
            Why::AxUnreadable => "accessibility-unreadable",
            Why::LastLook => "not-sent-will-retry",
            Why::Asked => "asked-to-quit",
            Why::AskedStillRunning => "asked-and-still-running",
            Why::GaveUp => "gave-up",
        }
    }

    /// The sentence for the App Manager.
    pub fn describe(self) -> String {
        match self {
            Why::Excluded => "Kept running: it is on your \u{201C}Don\u{2019}t Quit on Close\u{201D} list.".to_owned(),
            Why::Protected => "Never closed automatically: it is a system app or part of this program.".to_owned(),
            Why::Starting => "Still starting up.".to_owned(),
            Why::Hidden => "Hidden (\u{2318}H), so its windows are left alone.".to_owned(),
            Why::NoWindowYet => "Not quit: no window of it has been seen open since watching began.".to_owned(),
            Why::HasWindow(1) => "Has 1 window open.".to_owned(),
            Why::HasWindow(n) => format!("Has {n} windows open."),
            Why::CoveredWindow => {
                "Not quit: it still has a minimised window, a window on another desktop, or an open question."
                    .to_owned()
            }
            Why::Counting(n, of) => format!("No windows: waiting to be sure ({n} of {of})."),
            Why::Asking => "No windows: checking with the app.".to_owned(),
            Why::AxFoundWindow => "Not quit: the app says it still has a window (a minimised one, perhaps).".to_owned(),
            Why::AxUnreadable => "Not quit: the app did not answer when asked about its windows.".to_owned(),
            Why::LastLook => {
                "Not quit yet: the request could not be sent just then. It will be tried again.".to_owned()
            }
            Why::Asked => "Asked to quit when its last window closed.".to_owned(),
            Why::AskedStillRunning => "Asked to quit, but it is still running: it said no or is asking you.".to_owned(),
            Why::GaveUp => "Not quit: it was asked twice and kept running.".to_owned(),
        }
    }
}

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
    /// Checks since it was asked.
    waited: u8,
    /// Ordinary windows in a row, while asked without Accessibility.
    returned: u8,
    /// How many times it was asked to quit without Accessibility.
    asks: u8,
    phase: Phase,
    trust: Option<Trust>,
    /// `present` and `dialogs` on the last check.
    picture: (u32, u32),
    /// The last answer that kept it open, while `picture` is still what it was then.
    held: Option<Why>,
    /// Checks since that answer.
    rested: u8,
}

impl Track {
    /// A window is open again: a normal app, whatever happened before.
    fn reopened(&self) -> Track {
        Track { had_window: true, asks: self.asks, trust: self.trust, ..Track::default() }
    }
}

/// What one check wants done.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Check {
    /// `Trust::Full`: apps with no windows for `CHECKS` checks in a row. Ask the
    /// Accessibility interface, then call [`CloseWatch::settle`].
    pub verify: Vec<u32>,
    /// Apps that were asked to quit and now show a window again: look whether it is an
    /// ordinary one, then call [`CloseWatch::probed`].
    pub probe: Vec<u32>,
    /// `Trust::Basic`: apps to ask to quit right now.
    pub quit: Vec<u32>,
}

/// Decides, check by check, which apps lost their last window.
#[derive(Default)]
pub struct CloseWatch {
    tracks: HashMap<u32, Track>,
    why: HashMap<u32, Why>,
    changes: Vec<(u32, Why)>,
}

impl CloseWatch {
    /// Forgets everything, for when the feature is switched off.
    pub fn reset(&mut self) {
        self.tracks.clear();
        self.why.clear();
        self.changes.clear();
    }

    /// How many apps are being watched.
    pub fn watching(&self) -> usize {
        self.tracks.len()
    }

    /// The last reason for `pid`, for the App Manager's tip.
    pub fn why(&self, pid: u32) -> Option<Why> {
        self.why.get(&pid).copied()
    }

    /// Every reason that changed since the last call, for the log.
    pub fn take_changes(&mut self) -> Vec<(u32, Why)> {
        std::mem::take(&mut self.changes)
    }

    fn note(&mut self, pid: u32, why: Why) {
        let before = self.why.insert(pid, why);
        // Counting up is not news: one line when it starts is enough.
        let news = before != Some(why) && !matches!((before, why), (Some(Why::Counting(..)), Why::Counting(..)));
        if news {
            self.changes.push((pid, why));
        }
    }

    /// Feeds one check. An app must have shown a window since it was first seen, and show
    /// none on enough checks in a row; only then is it passed on. Hidden and starting apps,
    /// protected apps and the `excluded` ones are not watched at all.
    pub fn check(&mut self, seen: &[Seen], excluded: &[String], protected: &[String], trust: Trust) -> Check {
        let mut now = HashSet::new();
        let mut out = Check::default();
        for app in seen {
            if is_protected(&app.id, protected) {
                self.note(app.pid, Why::Protected);
            } else if is_listed(excluded, &app.id) {
                self.note(app.pid, Why::Excluded);
            } else {
                now.insert(app.pid);
                let mut track = self.tracks.remove(&app.pid).unwrap_or_default();
                let why = Self::step(&mut track, app, trust, &mut out);
                self.tracks.insert(app.pid, track);
                self.note(app.pid, why);
            }
        }
        self.tracks.retain(|pid, _| now.contains(pid));
        let all: HashSet<u32> = seen.iter().map(|s| s.pid).collect();
        self.why.retain(|pid, _| all.contains(pid));
        out
    }

    fn step(track: &mut Track, app: &Seen, trust: Trust, out: &mut Check) -> Why {
        if track.trust != Some(trust) {
            // A different way of checking starts from nothing; what was asked stays asked.
            track.empty_checks = 0;
            if track.phase == Phase::Verifying {
                track.phase = Phase::Idle;
            }
            track.trust = Some(trust);
            track.held = None;
        }
        let picture = (app.present, app.dialogs);
        if std::mem::replace(&mut track.picture, picture) != picture {
            track.held = None;
        }
        if !app.launched {
            track.empty_checks = 0;
            return Why::Starting;
        }
        if app.hidden {
            track.held = None;
            track.empty_checks = 0;
            return Why::Hidden;
        }
        let shows = app.windows > 0;
        match track.phase {
            Phase::Asked { probing } => {
                track.waited = track.waited.saturating_add(1);
                match trust {
                    Trust::Full if shows && !probing => {
                        track.phase = Phase::Asked { probing: true };
                        out.probe.push(app.pid);
                    }
                    Trust::Full if !shows => track.phase = Phase::Asked { probing: false },
                    Trust::Full => {}
                    Trust::Basic if shows => {
                        track.returned += 1;
                        if track.returned >= BASIC_RETURN {
                            *track = track.reopened();
                            return Why::HasWindow(app.windows);
                        }
                    }
                    Trust::Basic => track.returned = 0,
                }
                if track.waited < GRACE {
                    Why::Asked
                } else if trust == Trust::Basic && track.asks >= BASIC_ASKS {
                    Why::GaveUp
                } else {
                    Why::AskedStillRunning
                }
            }
            Phase::Verifying if !shows => track.held.unwrap_or(Why::Asking),
            Phase::Verifying | Phase::Idle if shows => {
                // Also a window that came back while the app was being asked.
                *track = track.reopened();
                Why::HasWindow(app.windows)
            }
            Phase::Verifying | Phase::Idle => {
                if !track.had_window {
                    return Why::NoWindowYet;
                }
                if trust == Trust::Basic && (app.present > 0 || app.dialogs > 0) {
                    track.empty_checks = 0;
                    return Why::CoveredWindow;
                }
                if let Some(why) = track.held {
                    // Nothing changed since the app said so: ask again only now and then.
                    track.rested += 1;
                    if track.rested >= HELD_CHECKS {
                        track.phase = Phase::Verifying;
                        out.verify.push(app.pid);
                    }
                    return why;
                }
                track.empty_checks += 1;
                let needed = if trust == Trust::Full { CHECKS } else { BASIC_CHECKS };
                if track.empty_checks < needed {
                    return Why::Counting(track.empty_checks, needed);
                }
                match trust {
                    Trust::Full => {
                        track.phase = Phase::Verifying;
                        out.verify.push(app.pid);
                        Why::Asking
                    }
                    Trust::Basic if track.asks >= BASIC_ASKS => Why::GaveUp,
                    Trust::Basic => {
                        track.phase = Phase::Asked { probing: false };
                        track.asks += 1;
                        track.waited = 0;
                        track.returned = 0;
                        track.empty_checks = 0;
                        out.quit.push(app.pid);
                        Why::Asked
                    }
                }
            }
        }
    }

    /// The answer for an app from `Check::verify`. Returns whether to ask it to quit. When
    /// it is not asked, the answer holds until the app's windows change (see `HELD_CHECKS`).
    pub fn settle(&mut self, pid: u32, outcome: Outcome) -> bool {
        let Some(track) = self.tracks.get_mut(&pid).filter(|t| t.phase == Phase::Verifying) else { return false };
        track.empty_checks = 0;
        let why = match outcome {
            Outcome::Quit => {
                track.phase = Phase::Asked { probing: false };
                track.waited = 0;
                Why::Asked
            }
            Outcome::Stay => {
                track.phase = Phase::Idle;
                Why::AxFoundWindow
            }
            Outcome::Unknown => {
                track.phase = Phase::Idle;
                Why::AxUnreadable
            }
        };
        track.held = (outcome != Outcome::Quit).then_some(why);
        track.rested = 0;
        self.note(pid, why);
        outcome == Outcome::Quit
    }

    /// An app that was to be asked was not after all: the last look found something, or the
    /// quit could not be sent. It is not "asked": the wait simply starts again.
    pub fn not_asked(&mut self, pid: u32) {
        let Some(track) = self.tracks.get_mut(&pid).filter(|t| matches!(t.phase, Phase::Asked { .. })) else { return };
        track.phase = Phase::Idle;
        track.asks = track.asks.saturating_sub(1);
        track.empty_checks = 0;
        self.note(pid, Why::LastLook);
    }

    /// The answer for an app from `Check::probe`: with an ordinary window of its own it is
    /// a normal app again, and may be asked after that window closes.
    pub fn probed(&mut self, pid: u32, ordinary_windows: u32) {
        let Some(track) = self.tracks.get_mut(&pid) else { return };
        if matches!(track.phase, Phase::Asked { .. }) {
            if ordinary_windows > 0 {
                *track = track.reopened();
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
    /// Switched on and macOS has not given the Accessibility permission: the stricter check
    /// is used, which waits longer and never looks inside an app.
    Basic(usize),
    Apps(usize),
}

impl Watching {
    pub fn describe(self) -> String {
        let apps = |n: usize| if n == 1 { "1 app".to_owned() } else { format!("{n} apps") };
        match self {
            Watching::Off => "Quits an app when its last window closes.".to_owned(),
            Watching::Basic(n) => {
                format!("Watching {}, carefully. Allow Accessibility to quit apps sooner and more surely.", apps(n))
            }
            Watching::Apps(n) => format!("Watching {}.", apps(n)),
        }
    }

    /// The Accessibility permission would make it work better, so offer to allow it.
    pub fn wants_permission(self) -> bool {
        matches!(self, Watching::Basic(_))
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
        Seen {
            pid,
            id: "com.x.app".to_owned(),
            windows,
            present: windows,
            dialogs: 0,
            status_item: false,
            hidden: false,
            launched: true,
        }
    }

    const FULL: Trust = Trust::Full;
    const BASIC: Trust = Trust::Basic;

    fn look(w: &mut CloseWatch, apps: &[Seen], trust: Trust) -> Check {
        w.check(apps, &[], &[], trust)
    }

    /// Runs a check and answers every verification with `outcome`; returns who is asked.
    fn step(w: &mut CloseWatch, apps: &[Seen], outcome: Outcome) -> Vec<u32> {
        let check = look(w, apps, FULL);
        check.verify.into_iter().filter(|&pid| w.settle(pid, outcome)).collect()
    }

    /// `n` checks without Accessibility; returns every app that was asked to quit.
    fn basic(w: &mut CloseWatch, apps: &[Seen], n: usize) -> Vec<u32> {
        (0..n).flat_map(|_| look(w, apps, BASIC).quit).collect()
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

    #[test]
    fn questions_and_panels_are_dialogs() {
        // A "Save changes?" alert (layer 8) and a floating palette (layer 3), at their size.
        assert!(is_dialog(8, 1.0, 640.0, 480.0));
        assert!(is_dialog(3, 1.0, 300.0, 200.0));
        // Not ordinary windows, menu bar items, menus, tooltips, tiny or invisible ones.
        assert!(!is_dialog(0, 1.0, 640.0, 480.0));
        assert!(!is_dialog(STATUS_LAYER, 1.0, 640.0, 480.0));
        assert!(!is_dialog(101, 1.0, 640.0, 480.0));
        assert!(!is_dialog(8, 1.0, 100.0, 30.0));
        assert!(!is_dialog(8, 0.0, 640.0, 480.0));
    }

    fn win(subrole: &str, minimized: bool, size: Option<(f64, f64)>) -> AxWindow {
        AxWindow { subrole: subrole.to_owned(), minimized, size }
    }

    #[test]
    fn accessibility_counts_every_real_window() {
        let big = Some((800.0, 600.0));
        let ax = |windows: Vec<AxWindow>| Ax { windows };
        assert_eq!(ax(vec![]).count(), 0);
        // The desktop is not a window; a tiny helper is not; a minimised one is, however small.
        assert_eq!(ax(vec![win("AXDesktop", false, big)]).count(), 0);
        assert_eq!(ax(vec![win("AXStandardWindow", false, Some((20.0, 20.0)))]).count(), 0);
        assert_eq!(ax(vec![win("AXStandardWindow", true, Some((20.0, 20.0)))]).count(), 1);
        // No size given: counted, to be careful.
        assert_eq!(ax(vec![win("AXUnknown", false, None)]).count(), 1);
        let mixed =
            ax(vec![win("AXStandardWindow", false, big), win("AXDialog", false, big), win("AXDesktop", false, big)]);
        assert_eq!(mixed.count(), 2);
        assert_eq!(mixed.documents(), 1);
    }

    #[test]
    fn accessibility_must_agree_before_anything_is_quit() {
        let big = Some((800.0, 600.0));
        let ax = |windows: Vec<AxWindow>| Ax { windows };
        assert_eq!(judge(None, 0), Outcome::Unknown);
        assert_eq!(judge(Some(&ax(vec![])), 0), Outcome::Quit);
        assert_eq!(judge(Some(&ax(vec![win("AXDesktop", false, big)])), 0), Outcome::Quit);
        assert_eq!(judge(Some(&ax(vec![win("AXDialog", false, big)])), 0), Outcome::Stay);
        // A minimised window is a window.
        assert_eq!(judge(Some(&ax(vec![win("AXStandardWindow", true, big)])), 0), Outcome::Stay);
        // An app that keeps one invisible window for good: it does not count, a second one does.
        let one = ax(vec![win("AXStandardWindow", false, big)]);
        assert_eq!(judge(Some(&one), 1), Outcome::Quit);
        let two = ax(vec![win("AXStandardWindow", false, big), win("AXStandardWindow", true, big)]);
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
            assert_eq!(look(&mut w, &[seen(1, 0)], FULL), Check::default());
        }
        assert_eq!(w.why(1), Some(Why::AskedStillRunning));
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
        look(&mut w, &[seen(1, 1)], FULL);
        look(&mut w, &[seen(1, 0)], FULL);
        look(&mut w, &[seen(1, 1)], FULL);
        assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
    }

    #[test]
    fn apps_that_never_had_a_window_are_left_alone() {
        for trust in [FULL, BASIC] {
            let mut w = CloseWatch::default();
            for _ in 0..8 {
                assert_eq!(look(&mut w, &[seen(1, 0)], trust), Check::default());
            }
            assert_eq!(w.why(1), Some(Why::NoWindowYet));
        }
    }

    #[test]
    fn excluded_and_protected_apps_are_left_alone_but_menu_bar_apps_are_not() {
        let app = |pid, id: &str, windows| Seen { id: id.to_owned(), ..seen(pid, windows) };
        let all = |n| {
            [
                app(1, "com.x.app", n),
                app(2, "com.apple.Notes", n),
                Seen { status_item: true, ..app(3, "com.x.tray", n) },
            ]
        };
        let listed = ["COM.X.APP".to_owned()];
        let mut w = CloseWatch::default();
        w.check(&all(1), &listed, &[], FULL);
        w.check(&all(0), &listed, &[], FULL);
        // Only the app with a menu bar item (WPS, Dropbox, Slack) is watched like any other.
        assert_eq!(w.check(&all(0), &listed, &[], FULL).verify, vec![3]);
        assert_eq!(w.why(1), Some(Why::Excluded));
        assert_eq!(w.why(2), Some(Why::Protected));
        assert_eq!(w.watching(), 1);
        // Taken off the list, the app still has to be seen with a window first.
        let mut w = CloseWatch::default();
        for _ in 0..4 {
            assert!(w.check(&all(0), &[], &[], FULL).verify.is_empty());
        }
        // The panel itself, named in `protected`, is never watched.
        let mut w = CloseWatch::default();
        let own = ["com.x.app".to_owned()];
        w.check(&[seen(1, 1)], &[], &own, FULL);
        assert_eq!(w.check(&[seen(1, 0)], &[], &own, FULL), Check::default());
        assert_eq!(w.watching(), 0);
    }

    #[test]
    fn a_hidden_or_starting_app_is_never_asked_and_its_count_starts_again() {
        let mut w = CloseWatch::default();
        let hidden = |pid, windows| Seen { hidden: true, ..seen(pid, windows) };
        look(&mut w, &[seen(1, 1)], FULL);
        look(&mut w, &[seen(1, 0)], FULL);
        // Hidden with nothing showing: not counted, and the count before is forgotten.
        for _ in 0..4 {
            assert_eq!(look(&mut w, &[hidden(1, 0)], FULL), Check::default());
        }
        assert_eq!(w.why(1), Some(Why::Hidden));
        assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
        assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
        // The same without Accessibility, and for an app that has not finished starting.
        let mut w = CloseWatch::default();
        look(&mut w, &[seen(1, 1)], BASIC);
        assert!(basic(&mut w, &[Seen { hidden: true, ..seen(1, 0) }], 10).is_empty());
        let starting = Seen { launched: false, ..seen(1, 0) };
        assert!(basic(&mut w, &[starting], 10).is_empty());
        assert_eq!(w.why(1), Some(Why::Starting));
    }

    #[test]
    fn nothing_is_quit_unless_accessibility_agrees() {
        for outcome in [Outcome::Stay, Outcome::Unknown] {
            let mut w = CloseWatch::default();
            // A minimised window: no ordinary one, but one the window server keeps.
            let minimised = Seen { present: 1, ..seen(1, 0) };
            step(&mut w, &[seen(1, 1)], outcome);
            step(&mut w, std::slice::from_ref(&minimised), outcome);
            assert!(step(&mut w, std::slice::from_ref(&minimised), outcome).is_empty());
            let expected = if outcome == Outcome::Stay { Why::AxFoundWindow } else { Why::AxUnreadable };
            assert_eq!(w.why(1), Some(expected));
            w.take_changes();
            // Not asked again on every check, and the reason does not flap.
            for _ in 1..HELD_CHECKS {
                assert_eq!(look(&mut w, std::slice::from_ref(&minimised), FULL), Check::default());
            }
            assert_eq!(look(&mut w, std::slice::from_ref(&minimised), FULL).verify, vec![1]);
            assert_eq!(look(&mut w, std::slice::from_ref(&minimised), FULL), Check::default());
            assert!(!w.settle(1, outcome));
            assert!(w.take_changes().is_empty());
            // The minimised window is closed: the usual two checks, then it is asked.
            assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
            assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
        }
    }

    #[test]
    fn an_answer_that_arrives_late_or_twice_is_ignored() {
        let mut w = CloseWatch::default();
        assert!(!w.settle(1, Outcome::Quit));
        look(&mut w, &[seen(1, 1)], FULL);
        look(&mut w, &[seen(1, 0)], FULL);
        let check = look(&mut w, &[seen(1, 0)], FULL);
        assert_eq!(check.verify, vec![1]);
        // A window came back while Accessibility was being asked.
        look(&mut w, &[seen(1, 1)], FULL);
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
        let shown = look(&mut w, &[seen(1, 1)], FULL);
        assert_eq!(shown.probe, vec![1]);
        w.probed(1, 0);
        for _ in 0..6 {
            assert!(look(&mut w, &[seen(1, 0)], FULL).verify.is_empty());
        }
        // The question again, for a long while: asked about each check, never quit.
        assert_eq!(look(&mut w, &[seen(1, 1)], FULL).probe, vec![1]);
        // A probe in flight is not repeated.
        assert!(look(&mut w, &[seen(1, 1)], FULL).probe.is_empty());
        w.probed(1, 0);
        // The person opens a real window and closes it: asked again.
        assert_eq!(look(&mut w, &[seen(1, 1)], FULL).probe, vec![1]);
        w.probed(1, 1);
        assert!(look(&mut w, &[seen(1, 1)], FULL).probe.is_empty());
        assert!(step(&mut w, &[seen(1, 0)], Outcome::Quit).is_empty());
        assert_eq!(step(&mut w, &[seen(1, 0)], Outcome::Quit), vec![1]);
    }

    // Without the Accessibility permission

    #[test]
    fn without_accessibility_an_app_is_asked_after_four_empty_checks_and_once() {
        let mut w = CloseWatch::default();
        look(&mut w, &[seen(1, 2)], BASIC);
        look(&mut w, &[seen(1, 1)], BASIC);
        // Three empty checks are not enough, the fourth is.
        assert!(basic(&mut w, &[seen(1, 0)], 3).is_empty());
        assert_eq!(w.why(1), Some(Why::Counting(3, BASIC_CHECKS)));
        assert_eq!(basic(&mut w, &[seen(1, 0)], 1), vec![1]);
        assert_eq!(w.why(1), Some(Why::Asked));
        // Not again straight away, however long it keeps running.
        assert!(basic(&mut w, &[seen(1, 0)], 20).is_empty());
        assert_eq!(w.why(1), Some(Why::AskedStillRunning));
    }

    #[test]
    fn without_accessibility_anything_still_there_keeps_the_app_open() {
        // A minimised window, one the window server keeps on a desktop, and an open question
        // each count as "present", however long the ordinary windows are gone.
        let minimised = Seen { present: 1, ..seen(1, 0) };
        let question = Seen { dialogs: 1, ..seen(1, 0) };
        for covered in [minimised, question] {
            let mut w = CloseWatch::default();
            look(&mut w, &[seen(1, 1)], BASIC);
            assert!(basic(&mut w, &[covered], 50).is_empty());
            assert_eq!(w.why(1), Some(Why::CoveredWindow));
            // It closes at last: the full wait starts then, not before.
            assert!(basic(&mut w, &[seen(1, 0)], 3).is_empty());
            assert_eq!(basic(&mut w, &[seen(1, 0)], 1), vec![1]);
        }
    }

    #[test]
    fn without_accessibility_a_window_in_between_starts_the_count_again() {
        let mut w = CloseWatch::default();
        look(&mut w, &[seen(1, 1)], BASIC);
        assert!(basic(&mut w, &[seen(1, 0)], 3).is_empty());
        look(&mut w, &[seen(1, 1)], BASIC);
        assert!(basic(&mut w, &[seen(1, 0)], 3).is_empty());
        assert_eq!(basic(&mut w, &[seen(1, 0)], 1), vec![1]);
    }

    #[test]
    fn without_accessibility_an_app_that_refuses_is_asked_twice_at_most() {
        let mut w = CloseWatch::default();
        look(&mut w, &[seen(1, 1)], BASIC);
        assert_eq!(basic(&mut w, &[seen(1, 0)], 4), vec![1]);
        // It shows a question for a moment (shorter than three checks): nothing changes.
        look(&mut w, &[seen(1, 1)], BASIC);
        assert!(basic(&mut w, &[seen(1, 0)], 30).is_empty());
        // The person really uses it again (a window for three checks), then closes it.
        for _ in 0..3 {
            look(&mut w, &[seen(1, 1)], BASIC);
        }
        assert_eq!(w.why(1), Some(Why::HasWindow(1)));
        assert_eq!(basic(&mut w, &[seen(1, 0)], 4), vec![1]);
        // A third time never: it said no twice.
        for _ in 0..3 {
            look(&mut w, &[seen(1, 1)], BASIC);
        }
        assert!(basic(&mut w, &[seen(1, 0)], 40).is_empty());
        assert_eq!(w.why(1), Some(Why::GaveUp));
    }

    #[test]
    fn an_app_that_was_not_asked_after_all_is_tried_again() {
        let mut w = CloseWatch::default();
        look(&mut w, &[seen(1, 1)], BASIC);
        // The last look keeps finding something: however often, it is never "asked".
        for _ in 0..5 {
            assert_eq!(basic(&mut w, &[seen(1, 0)], 4), vec![1]);
            w.not_asked(1);
            assert_eq!(w.why(1), Some(Why::LastLook));
        }
        assert_eq!(basic(&mut w, &[seen(1, 0)], 4), vec![1]);
        assert_eq!(w.why(1), Some(Why::Asked));
    }

    #[test]
    fn switching_between_the_two_tiers_never_carries_a_count_over() {
        let mut w = CloseWatch::default();
        look(&mut w, &[seen(1, 1)], BASIC);
        assert!(basic(&mut w, &[seen(1, 0)], 3).is_empty());
        // The permission arrives: the stricter count is not reused, the new one starts at 1.
        assert!(look(&mut w, &[seen(1, 0)], FULL).verify.is_empty());
        assert_eq!(look(&mut w, &[seen(1, 0)], FULL).verify, vec![1]);
        // And back, while the answer is pending: it is dropped and counted from the start.
        assert!(look(&mut w, &[seen(1, 0)], BASIC).quit.is_empty());
        assert!(!w.settle(1, Outcome::Quit));
    }

    #[test]
    fn reasons_are_reported_once_per_change() {
        let mut w = CloseWatch::default();
        look(&mut w, &[seen(1, 1)], FULL);
        assert_eq!(w.take_changes(), vec![(1, Why::HasWindow(1))]);
        look(&mut w, &[seen(1, 1)], FULL);
        assert!(w.take_changes().is_empty());
        look(&mut w, &[seen(1, 0)], FULL);
        look(&mut w, &[seen(1, 0)], FULL);
        // Counting is one line, then the next step.
        assert_eq!(w.take_changes(), vec![(1, Why::Counting(1, CHECKS)), (1, Why::Asking)]);
        assert!(w.settle(1, Outcome::Quit));
        assert_eq!(w.take_changes(), vec![(1, Why::Asked)]);
        assert!(Why::Asked.describe().contains("last window"));
        assert!(Why::GaveUp.label().contains("gave"));
    }

    #[test]
    fn the_line_under_the_switch_says_what_is_happening() {
        assert_eq!(Watching::Apps(1).describe(), "Watching 1 app.");
        assert_eq!(Watching::Apps(12).describe(), "Watching 12 apps.");
        assert!(Watching::Basic(2).describe().contains("Accessibility"));
        assert!(Watching::Basic(2).wants_permission() && !Watching::Apps(2).wants_permission());
        assert!(Watching::Off.describe().contains("last window"));
    }

    #[test]
    fn a_quit_app_is_forgotten_and_a_new_run_starts_clean() {
        let mut w = CloseWatch::default();
        look(&mut w, &[seen(1, 1)], FULL);
        look(&mut w, &[], FULL);
        // The same pid number reused by an app that has not shown a window.
        for _ in 0..3 {
            assert_eq!(look(&mut w, &[seen(1, 0)], FULL), Check::default());
        }
        w.reset();
        assert_eq!(w.watching(), 0);
        assert_eq!(w.why(1), None);
    }
}
