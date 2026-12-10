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
// What the window server says about each window is enough to know whether an app still has
// one: it is shown, ordered in on a desktop that is not in view, minimised, or hidden along
// with its app. Anything else is a window the app closed or ordered out and merely holds on
// to, which many apps do for good (every Qt app, for one), so it does not count. None of
// this needs a permission. Where Accessibility works it is a second opinion before the
// quit, and settles the windows the window server cannot (older macOS).
//
// An app is quit only after a window of it was seen and then none for a few checks, with a
// normal quit, never forced. Nothing here exempts an app for good: one that stays after
// being asked is asked again only after it has had a window open again.

/// Smaller than this either way is a helper, a tooltip or a menu bar strip, not a window.
pub const SMALLEST_WINDOW: f64 = 100.0;

/// One window as the window server describes it. `None` means it would not say.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ServerWindow {
    /// 0 is an ordinary window; above it are panels, alerts and menus.
    pub layer: i64,
    pub alpha: f64,
    pub width: f64,
    pub height: f64,
    pub on_screen: bool,
    /// Placed in a desktop's window order, whether or not that desktop is in view. A window
    /// that was closed or ordered out is not; one on another desktop is.
    pub ordered_in: Option<bool>,
    pub minimized: Option<bool>,
    /// Put out of sight by hiding its app, so it comes back with it.
    pub hidden_with_app: Option<bool>,
    /// Assigned to some desktop at all.
    pub on_a_desktop: Option<bool>,
}

/// An app's windows, sorted by why they do or do not keep it open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Held {
    /// Ordinary windows on screen.
    pub shown: u32,
    /// Ordinary windows on a desktop that is not in view (full-screen ones too).
    pub elsewhere: u32,
    pub minimized: u32,
    /// Hidden together with the app (⌘H).
    pub hidden: u32,
    /// Alerts and panels above the normal layer. They keep the app, but are not "a window
    /// the person opened".
    pub above: u32,
    /// Out of sight, and the window server would not say why.
    pub unsure: u32,
    /// Closed or ordered out, but still held by the app. These do not keep it open.
    pub leftover: u32,
}

impl Held {
    pub fn add(&mut self, w: &ServerWindow) {
        if w.alpha <= 0.0 || w.width < SMALLEST_WINDOW || w.height < SMALLEST_WINDOW || w.layer < 0 {
            return;
        }
        if w.layer > 0 {
            if w.on_screen || w.ordered_in == Some(true) {
                self.above += 1;
            }
            return;
        }
        if w.on_screen {
            self.shown += 1;
        } else if w.ordered_in == Some(true) {
            self.elsewhere += 1;
        } else if w.minimized == Some(true) {
            self.minimized += 1;
        } else if w.hidden_with_app == Some(true) {
            self.hidden += 1;
        } else if w.on_a_desktop == Some(false)
            || (w.ordered_in == Some(false) && w.minimized == Some(false) && w.hidden_with_app == Some(false))
        {
            self.leftover += 1;
        } else {
            self.unsure += 1;
        }
    }

    /// Ordinary windows the person still has.
    pub fn windows(&self) -> u32 {
        self.shown + self.elsewhere + self.minimized + self.hidden
    }
}

/// An app seen on one check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    pub pid: u32,
    /// Bundle id.
    pub id: String,
    /// Its windows and those of its helper processes.
    pub held: Held,
    /// Hidden (⌘H).
    pub hidden: bool,
    /// The app has finished starting.
    pub launched: bool,
    /// Declares itself a menu bar or background program, even while it has a Dock icon.
    pub background: bool,
    /// Another running app says it lives inside this one (a browser's installed web app).
    pub hosts_another: bool,
}

/// How many Accessibility windows keep an app: only minimised ones add anything to what the
/// window server already said. (It lists invisible windows like real ones, and cannot see
/// other desktops.)
pub fn judge(minimized: Option<u32>) -> Outcome {
    match minimized {
        None => Outcome::Unknown,
        Some(0) => Outcome::Quit,
        Some(_) => Outcome::Stay,
    }
}

/// What the Accessibility check means for an app that looks windowless.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Both views agree: no windows. Ask it to quit.
    Quit,
    /// It has a minimised window.
    Stay,
    /// Could not be read (the app did not answer). Nothing is quit.
    Unknown,
}

/// How the apps can be checked right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// The Accessibility permission works.
    Full,
    /// It does not: only the window server's list and the app's own state.
    Basic,
}

/// How many checks in a row must find no windows. With a 1.5 s check an app is asked 1.5 to
/// 3 seconds after its last window closed.
pub const CHECKS: u8 = 2;

/// The same for an app first seen a moment ago, which may be between a splash screen and its
/// first real window.
pub const NEW_CHECKS: u8 = 4;

/// An app counts as new for this many checks.
const NEW_FOR: u8 = 10;

/// An app that still has not said it finished starting after this many checks is treated as
/// started, so that one which never says cannot stay exempt.
const START_LIMIT: u8 = 20;

/// After being asked and staying, a window must be there this many checks in a row for the
/// app to count as in use again, so a short "really quit?" question does not.
const RETURN: u8 = 3;

/// The same once it has stayed twice, so an app with a lasting question is not nagged.
const RETURN_AFTER_TWO: u8 = 8;

/// After Accessibility said no (or nothing), checks to wait before asking it again.
const HELD_CHECKS: u8 = 4;

/// Checks to wait after asking before saying that the app is still running.
const GRACE: u8 = 3;

/// Why an app is, or is not, quit. The last reason for each app is what the log and the
/// "Why didn't it quit?" tip say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Excluded,
    Protected,
    Background,
    Starting,
    /// Not seen with a window since watching began, so it is not an app whose window closed.
    NoWindowYet,
    HasWindow(u32),
    OtherDesktop,
    Minimized,
    Hidden,
    /// An alert or panel above the normal windows.
    Panel,
    /// A window is out of sight and, without Accessibility, it cannot be told why.
    Unsure,
    HostsAnother,
    /// No windows for this many checks in a row, of this many needed.
    Counting(u8, u8),
    /// Waiting for the Accessibility answer.
    Asking,
    /// Accessibility says there is a minimised window.
    AxFoundWindow,
    /// The app did not answer.
    AxUnreadable,
    /// The quit was about to be sent and was not, so it waits again.
    LastLook,
    /// Asked to quit.
    Asked,
    /// Asked, and it is still running: it said no or is asking the person.
    AskedStillRunning,
}

impl Why {
    /// A short word for the log.
    pub fn label(self) -> &'static str {
        match self {
            Why::Excluded => "excluded",
            Why::Protected => "protected",
            Why::Background => "menu-bar-or-background-app",
            Why::Starting => "starting",
            Why::NoWindowYet => "no-window-seen-yet",
            Why::HasWindow(_) => "has-window",
            Why::OtherDesktop => "window-on-another-desktop",
            Why::Minimized => "minimised-window",
            Why::Hidden => "hidden-with-its-windows",
            Why::Panel => "dialog-or-panel-open",
            Why::Unsure => "window-out-of-sight-cannot-tell",
            Why::HostsAnother => "another-app-runs-inside-it",
            Why::Counting(..) => "no-windows-counting",
            Why::Asking => "checking-accessibility",
            Why::AxFoundWindow => "accessibility-found-minimised-window",
            Why::AxUnreadable => "accessibility-unreadable",
            Why::LastLook => "not-sent-will-retry",
            Why::Asked => "asked-to-quit",
            Why::AskedStillRunning => "asked-and-still-running",
        }
    }

    /// The sentence for the App Manager.
    pub fn describe(self) -> String {
        match self {
            Why::Excluded => "Kept running: it is on your \u{201C}Don\u{2019}t Quit on Close\u{201D} list.",
            Why::Protected => "Never closed automatically: it is a system app or part of this program.",
            Why::Background => "Never closed automatically: it is a menu bar or background app.",
            Why::Starting => "Still starting up.",
            Why::NoWindowYet => "Not quit: no window of it has been seen open since watching began.",
            Why::HasWindow(1) => "Has 1 window open.",
            Why::HasWindow(n) => return format!("Has {n} windows open."),
            Why::OtherDesktop => "Has a window on another desktop.",
            Why::Minimized => "Has a minimised window.",
            Why::Hidden => "Hidden (\u{2318}H), so its windows are left alone.",
            Why::Panel => "Not quit: a dialog or floating panel is open.",
            Why::Unsure => {
                "Not quit: a window is out of sight, and without Accessibility it can\u{2019}t be told whether it is closed."
            }
            Why::HostsAnother => "Not quit: another open app runs inside it.",
            Why::Counting(n, of) => return format!("No windows: waiting to be sure ({n} of {of})."),
            Why::Asking => "No windows: checking with the app.",
            Why::AxFoundWindow => "Not quit: it has a minimised window.",
            Why::AxUnreadable => "Not quit: the app did not answer when asked about its windows.",
            Why::LastLook => "Not quit yet: the request could not be sent just then. It will be tried again.",
            Why::Asked => "Asked to quit when its last window closed.",
            Why::AskedStillRunning => "Asked to quit, but it is still running: it said no or is asking you.",
        }
        .to_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    /// Nothing asked yet.
    #[default]
    Idle,
    /// Looks windowless; waiting for the Accessibility answer.
    Verifying,
    /// Asked to quit. It stays this way until it has a window again.
    Asked,
}

#[derive(Default)]
struct Track {
    /// Checks since it was first seen.
    age: u8,
    had_window: bool,
    empty_checks: u8,
    /// Checks since it was asked.
    waited: u8,
    /// Checks in a row with a window, since it was asked.
    returned: u8,
    /// Times it was asked and stayed.
    asks: u8,
    phase: Phase,
    /// Checks left before Accessibility is asked again, and what it said.
    resting: Option<(u8, Why)>,
}

/// What one check wants done.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Check {
    /// `Trust::Full`: apps that look windowless. Ask the Accessibility interface, then call
    /// [`CloseWatch::settle`].
    pub verify: Vec<u32>,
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

    /// Feeds one check. Excluded, protected and background apps are not watched at all.
    pub fn check(&mut self, seen: &[Seen], excluded: &[String], protected: &[String], trust: Trust) -> Check {
        let mut now = HashSet::new();
        let mut out = Check::default();
        for app in seen {
            if is_protected(&app.id, protected) {
                self.note(app.pid, Why::Protected);
            } else if is_listed(excluded, &app.id) {
                self.note(app.pid, Why::Excluded);
            } else if app.background {
                self.note(app.pid, Why::Background);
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
        track.age = track.age.saturating_add(1);
        if !app.launched && track.age <= START_LIMIT {
            return Why::Starting;
        }
        let held = &app.held;
        // What keeps it open, if anything.
        let keeps = if held.shown > 0 {
            Some(Why::HasWindow(held.shown + held.elsewhere + held.minimized))
        } else if held.elsewhere > 0 {
            Some(Why::OtherDesktop)
        } else if held.minimized > 0 {
            Some(Why::Minimized)
        } else if held.hidden > 0 {
            Some(Why::Hidden)
        } else if held.above > 0 {
            Some(Why::Panel)
        } else if held.unsure > 0 && trust == Trust::Basic {
            // Without the tags a hidden app's windows are all of this kind.
            Some(if app.hidden { Why::Hidden } else { Why::Unsure })
        } else if held.unsure > 0 && app.hidden {
            Some(Why::Hidden)
        } else {
            None
        };
        let has_window = held.windows() > 0;
        track.had_window |= has_window;
        if track.phase == Phase::Asked {
            track.waited = track.waited.saturating_add(1);
            track.returned = if has_window { track.returned.saturating_add(1) } else { 0 };
            let needed = if track.asks >= 2 { RETURN_AFTER_TWO } else { RETURN };
            if track.returned < needed {
                return if track.waited < GRACE { Why::Asked } else { Why::AskedStillRunning };
            }
            track.phase = Phase::Idle;
        }
        if let Some(why) = keeps {
            // A window that came back, also while Accessibility was being asked.
            track.phase = Phase::Idle;
            track.empty_checks = 0;
            track.resting = None;
            return why;
        }
        if !track.had_window {
            return Why::NoWindowYet;
        }
        if app.hosts_another {
            track.empty_checks = 0;
            track.phase = Phase::Idle;
            return Why::HostsAnother;
        }
        if track.phase == Phase::Verifying {
            return Why::Asking;
        }
        if let Some((left, why)) = track.resting {
            track.resting = (left > 1).then_some((left - 1, why));
            return why;
        }
        track.empty_checks = track.empty_checks.saturating_add(1);
        let needed = if track.age <= NEW_FOR { NEW_CHECKS } else { CHECKS };
        if track.empty_checks < needed {
            return Why::Counting(track.empty_checks, needed);
        }
        match trust {
            Trust::Full => {
                track.phase = Phase::Verifying;
                out.verify.push(app.pid);
                Why::Asking
            }
            Trust::Basic => {
                Self::ask(track);
                out.quit.push(app.pid);
                Why::Asked
            }
        }
    }

    fn ask(track: &mut Track) {
        track.phase = Phase::Asked;
        track.asks = track.asks.saturating_add(1);
        track.waited = 0;
        track.returned = 0;
        track.empty_checks = 0;
    }

    /// The answer for an app from `Check::verify`. Returns whether to ask it to quit.
    pub fn settle(&mut self, pid: u32, outcome: Outcome) -> bool {
        let Some(track) = self.tracks.get_mut(&pid).filter(|t| t.phase == Phase::Verifying) else { return false };
        let why = match outcome {
            Outcome::Quit => {
                Self::ask(track);
                Why::Asked
            }
            Outcome::Stay | Outcome::Unknown => {
                let why = if outcome == Outcome::Stay { Why::AxFoundWindow } else { Why::AxUnreadable };
                track.phase = Phase::Idle;
                track.empty_checks = 0;
                track.resting = Some((HELD_CHECKS, why));
                why
            }
        };
        self.note(pid, why);
        outcome == Outcome::Quit
    }

    /// An app that was to be asked was not after all: the last look found something, or the
    /// quit could not be sent. It is not "asked": the wait simply starts again.
    pub fn not_asked(&mut self, pid: u32) {
        let Some(track) = self.tracks.get_mut(&pid).filter(|t| t.phase == Phase::Asked) else { return };
        track.phase = Phase::Idle;
        track.asks = track.asks.saturating_sub(1);
        track.empty_checks = 0;
        self.note(pid, Why::LastLook);
    }
}

/// What the switch is doing, for the line under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watching {
    Off,
    /// Switched on and macOS has not given the Accessibility permission. It works from the
    /// window list alone.
    Basic(usize),
    Apps(usize),
}

impl Watching {
    pub fn describe(self) -> String {
        let apps = |n: usize| if n == 1 { "1 app".to_owned() } else { format!("{n} apps") };
        match self {
            Watching::Off => "Quits an app when its last window closes.".to_owned(),
            Watching::Basic(n) => format!("Watching {}. Accessibility is off.", apps(n)),
            Watching::Apps(n) => format!("Watching {}.", apps(n)),
        }
    }

    /// The Accessibility permission would add a second check, so offer to allow it.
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

    fn window(layer: i64, on_screen: bool) -> ServerWindow {
        ServerWindow {
            layer,
            alpha: 1.0,
            width: 800.0,
            height: 600.0,
            on_screen,
            ordered_in: Some(on_screen),
            minimized: Some(false),
            hidden_with_app: Some(false),
            on_a_desktop: Some(true),
        }
    }

    fn held(windows: &[ServerWindow]) -> Held {
        let mut held = Held::default();
        windows.iter().for_each(|w| held.add(w));
        held
    }

    #[test]
    fn windows_are_sorted_by_why_they_are_out_of_sight() {
        let off = window(0, false);
        // Measured on macOS 27: shown, another desktop, minimised, hidden with the app.
        assert_eq!(held(&[window(0, true)]).shown, 1);
        assert_eq!(held(&[ServerWindow { ordered_in: Some(true), ..off }]).elsewhere, 1);
        assert_eq!(held(&[ServerWindow { minimized: Some(true), ..off }]).minimized, 1);
        assert_eq!(held(&[ServerWindow { hidden_with_app: Some(true), ..off }]).hidden, 1);
        // Ordered out but still on the desktop in view: what Qt apps keep after a close.
        let kept = held(&[off]);
        assert_eq!((kept.leftover, kept.windows(), kept.unsure), (1, 0, 0));
        // Closed: on no desktop, whatever else is unknown.
        let closed = ServerWindow { on_a_desktop: Some(false), minimized: None, hidden_with_app: None, ..off };
        assert_eq!(held(&[closed]).leftover, 1);
        // Older macOS, which does not say whether it is minimised.
        let silent = ServerWindow { minimized: None, hidden_with_app: None, ..off };
        assert_eq!(held(&[silent]).unsure, 1);
        // Alerts and panels, only while really there.
        assert_eq!(held(&[window(8, true), window(3, false)]).above, 1);
        // Strips, helpers, invisible windows and the desktop's own levels are nothing.
        let strip = ServerWindow { width: 2560.0, height: 30.0, ..window(0, true) };
        let ghost = ServerWindow { alpha: 0.0, ..window(0, true) };
        assert_eq!(held(&[strip, ghost, window(-1, true)]), Held::default());
    }

    fn seen(pid: u32, windows: u32) -> Seen {
        Seen {
            pid,
            id: "com.x.app".to_owned(),
            held: Held { shown: windows, ..Held::default() },
            launched: true,
            ..Seen::default()
        }
    }

    fn with(held: Held) -> Seen {
        Seen { held, ..seen(1, 0) }
    }

    const FULL: Trust = Trust::Full;
    const BASIC: Trust = Trust::Basic;

    fn look(w: &mut CloseWatch, apps: &[Seen], trust: Trust) -> Check {
        w.check(apps, &[], &[], trust)
    }

    /// `n` checks; Accessibility, where asked, answers `Quit`. Returns who is asked to quit.
    fn run(w: &mut CloseWatch, apps: &[Seen], trust: Trust, n: usize) -> Vec<u32> {
        let mut asked = Vec::new();
        for _ in 0..n {
            let check = look(w, apps, trust);
            asked.extend(check.quit);
            asked.extend(check.verify.into_iter().filter(|&pid| w.settle(pid, Outcome::Quit)));
        }
        asked
    }

    /// A watcher that has seen app 1 with a window long enough not to be "new".
    fn settled(trust: Trust) -> CloseWatch {
        let mut w = CloseWatch::default();
        assert!(run(&mut w, &[seen(1, 1)], trust, usize::from(NEW_FOR)).is_empty());
        w
    }

    #[test]
    fn asks_after_two_empty_checks_once_with_or_without_accessibility() {
        for trust in [FULL, BASIC] {
            let mut w = settled(trust);
            assert!(run(&mut w, &[seen(1, 0)], trust, 1).is_empty());
            assert_eq!(run(&mut w, &[seen(1, 0)], trust, 1), vec![1]);
            assert!(run(&mut w, &[seen(1, 0)], trust, 100).is_empty());
            assert_eq!(w.why(1), Some(Why::AskedStillRunning));
        }
    }

    #[test]
    fn a_new_app_is_given_longer() {
        let mut w = CloseWatch::default();
        run(&mut w, &[seen(1, 1)], BASIC, 1);
        assert!(run(&mut w, &[seen(1, 0)], BASIC, usize::from(NEW_CHECKS) - 1).is_empty());
        assert_eq!(run(&mut w, &[seen(1, 0)], BASIC, 1), vec![1]);
    }

    #[test]
    fn leftover_windows_do_not_keep_an_app() {
        // The old rule left such an app (any Qt app) running for good without Accessibility.
        for trust in [FULL, BASIC] {
            let mut w = settled(trust);
            let closed = with(Held { leftover: 3, ..Held::default() });
            assert_eq!(run(&mut w, &[closed], trust, usize::from(CHECKS)), vec![1]);
        }
        // Also when the app is "hidden" but has nothing hidden to come back to.
        let mut w = settled(BASIC);
        let gone = Seen { hidden: true, ..with(Held { leftover: 1, ..Held::default() }) };
        assert_eq!(run(&mut w, &[gone], BASIC, usize::from(CHECKS)), vec![1]);
    }

    #[test]
    fn every_window_the_person_still_has_keeps_it() {
        let cases = [
            (Held { shown: 2, ..Held::default() }, Why::HasWindow(2)),
            (Held { elsewhere: 1, ..Held::default() }, Why::OtherDesktop),
            (Held { minimized: 1, ..Held::default() }, Why::Minimized),
            (Held { hidden: 1, ..Held::default() }, Why::Hidden),
            (Held { above: 1, ..Held::default() }, Why::Panel),
        ];
        for trust in [FULL, BASIC] {
            for (held, why) in cases {
                let mut w = settled(trust);
                assert!(run(&mut w, &[with(held)], trust, 40).is_empty());
                assert_eq!(w.why(1), Some(why));
                // It closes at last: the wait starts then.
                assert!(run(&mut w, &[seen(1, 0)], trust, 1).is_empty());
                assert_eq!(run(&mut w, &[seen(1, 0)], trust, 1), vec![1]);
            }
        }
    }

    #[test]
    fn what_cannot_be_told_is_left_to_accessibility() {
        let unsure = with(Held { unsure: 1, ..Held::default() });
        let mut w = settled(BASIC);
        assert!(run(&mut w, std::slice::from_ref(&unsure), BASIC, 40).is_empty());
        assert_eq!(w.why(1), Some(Why::Unsure));
        let mut w = settled(FULL);
        assert_eq!(run(&mut w, std::slice::from_ref(&unsure), FULL, usize::from(CHECKS)), vec![1]);
        // But not for a hidden app, whose windows Accessibility does not tell apart.
        let mut w = settled(FULL);
        assert!(run(&mut w, &[Seen { hidden: true, ..unsure }], FULL, 40).is_empty());
        assert_eq!(w.why(1), Some(Why::Hidden));
    }

    #[test]
    fn a_short_gap_does_not_count() {
        let mut w = settled(BASIC);
        for _ in 0..5 {
            assert!(run(&mut w, &[seen(1, 0)], BASIC, 1).is_empty());
            assert!(run(&mut w, &[seen(1, 1)], BASIC, 1).is_empty());
        }
    }

    #[test]
    fn apps_that_never_had_a_window_are_left_alone() {
        for trust in [FULL, BASIC] {
            let mut w = CloseWatch::default();
            let helper = with(Held { leftover: 2, above: 0, ..Held::default() });
            assert!(run(&mut w, &[helper], trust, 40).is_empty());
            assert_eq!(w.why(1), Some(Why::NoWindowYet));
        }
    }

    #[test]
    fn excluded_protected_and_background_apps_are_left_alone() {
        let app = |pid, id: &str, windows| Seen { id: id.to_owned(), ..seen(pid, windows) };
        let all = |n| {
            [app(1, "com.x.app", n), app(2, "com.apple.Notes", n), Seen { background: true, ..app(3, "com.x.tray", n) }]
        };
        let listed = ["COM.X.APP".to_owned()];
        let mut w = CloseWatch::default();
        w.check(&all(1), &listed, &[], BASIC);
        for _ in 0..8 {
            assert_eq!(w.check(&all(0), &listed, &[], BASIC), Check::default());
        }
        assert_eq!(w.why(1), Some(Why::Excluded));
        assert_eq!(w.why(2), Some(Why::Protected));
        assert_eq!(w.why(3), Some(Why::Background));
        assert_eq!(w.watching(), 0);
        // The panel itself, named in `protected`, is never watched.
        let own = ["com.x.app".to_owned()];
        w.check(&[seen(1, 1)], &[], &own, FULL);
        assert_eq!(w.watching(), 0);
    }

    #[test]
    fn an_app_hosting_another_is_kept_until_that_one_is_gone() {
        let mut w = settled(BASIC);
        let host = Seen { hosts_another: true, ..seen(1, 0) };
        assert!(run(&mut w, &[host], BASIC, 20).is_empty());
        assert_eq!(w.why(1), Some(Why::HostsAnother));
        assert_eq!(run(&mut w, &[seen(1, 0)], BASIC, usize::from(CHECKS)), vec![1]);
    }

    #[test]
    fn starting_apps_wait_but_not_for_ever() {
        let mut w = CloseWatch::default();
        let starting = Seen { launched: false, ..seen(1, 1) };
        run(&mut w, std::slice::from_ref(&starting), BASIC, 5);
        assert_eq!(w.why(1), Some(Why::Starting));
        // One that never says it finished is watched all the same after a while.
        run(&mut w, &[starting], BASIC, 20);
        assert_eq!(w.why(1), Some(Why::HasWindow(1)));
    }

    #[test]
    fn nothing_is_quit_unless_accessibility_agrees() {
        assert_eq!(judge(None), Outcome::Unknown);
        assert_eq!(judge(Some(0)), Outcome::Quit);
        assert_eq!(judge(Some(1)), Outcome::Stay);
        for (outcome, why) in [(Outcome::Stay, Why::AxFoundWindow), (Outcome::Unknown, Why::AxUnreadable)] {
            let mut w = settled(FULL);
            look(&mut w, &[seen(1, 0)], FULL);
            assert_eq!(look(&mut w, &[seen(1, 0)], FULL).verify, vec![1]);
            assert!(!w.settle(1, outcome));
            // Not asked again at once, and the reason does not flap.
            w.take_changes();
            for _ in 0..HELD_CHECKS {
                assert_eq!(look(&mut w, &[seen(1, 0)], FULL), Check::default());
                assert_eq!(w.why(1), Some(why));
            }
            // But it is asked again: a busy app is not exempt.
            assert_eq!(run(&mut w, &[seen(1, 0)], FULL, usize::from(CHECKS)), vec![1]);
        }
    }

    #[test]
    fn an_answer_that_arrives_late_or_twice_is_ignored() {
        let mut w = settled(FULL);
        assert!(!w.settle(1, Outcome::Quit));
        look(&mut w, &[seen(1, 0)], FULL);
        assert_eq!(look(&mut w, &[seen(1, 0)], FULL).verify, vec![1]);
        // A window came back while Accessibility was being asked.
        look(&mut w, &[seen(1, 1)], FULL);
        assert!(!w.settle(1, Outcome::Quit));
    }

    #[test]
    fn an_app_that_stays_is_asked_again_only_after_real_use_but_never_exempt() {
        for trust in [FULL, BASIC] {
            let mut w = settled(trust);
            assert_eq!(run(&mut w, &[seen(1, 0)], trust, 2), vec![1]);
            // Its question: a panel, or a window for a moment. Neither re-arms it.
            let question = with(Held { above: 1, ..Held::default() });
            assert!(run(&mut w, &[question], trust, 30).is_empty());
            assert!(run(&mut w, &[seen(1, 1)], trust, usize::from(RETURN) - 1).is_empty());
            assert!(run(&mut w, &[seen(1, 0)], trust, 30).is_empty());
            // Used again, then closed: asked again, as often as that happens.
            assert!(run(&mut w, &[seen(1, 1)], trust, usize::from(RETURN)).is_empty());
            assert_eq!(run(&mut w, &[seen(1, 0)], trust, 2), vec![1]);
            for _ in 0..3 {
                assert!(run(&mut w, &[seen(1, 1)], trust, usize::from(RETURN_AFTER_TWO)).is_empty());
                assert_eq!(run(&mut w, &[seen(1, 0)], trust, 2), vec![1]);
            }
        }
    }

    #[test]
    fn an_app_that_was_not_asked_after_all_is_tried_again() {
        let mut w = settled(BASIC);
        for _ in 0..5 {
            assert_eq!(run(&mut w, &[seen(1, 0)], BASIC, 2), vec![1]);
            w.not_asked(1);
            assert_eq!(w.why(1), Some(Why::LastLook));
        }
    }

    #[test]
    fn reasons_are_reported_once_per_change() {
        let mut w = settled(FULL);
        w.take_changes();
        look(&mut w, &[seen(1, 1)], FULL);
        assert!(w.take_changes().is_empty());
        run(&mut w, &[seen(1, 0)], FULL, 2);
        assert_eq!(w.take_changes(), vec![(1, Why::Counting(1, CHECKS)), (1, Why::Asking), (1, Why::Asked)]);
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
        let mut w = settled(FULL);
        look(&mut w, &[], FULL);
        // The same pid number reused by an app that has not shown a window.
        assert!(run(&mut w, &[seen(1, 0)], FULL, 5).is_empty());
        w.reset();
        assert_eq!(w.watching(), 0);
        assert_eq!(w.why(1), None);
    }
}
