//! The "Cleaner" tab on Windows: remove a program with its own uninstaller and then look
//! for what it left in your AppData folders, and clear out clutter.
//!
//! The rules (what may be touched, what belongs to a program, what counts as clutter,
//! the wording of reports) are in `blankr_core::cleaner` with their tests. This file
//! draws the page, runs the work on a background thread and polls for its results on the
//! main thread, with a timer that exists only while a job is running. Nothing runs while
//! the tab is hidden, and nothing is removed without a confirmation that lists it.
//!
//! Honest limits, shown on the page where they matter: a program's size is what its
//! installer reported; the uninstaller is the program's own and may ask for permission
//! itself; leftovers are matched by exact folder name only and are never ticked for you.
//!
//! Items that need administrator rights are removed only when the user presses "Remove as
//! administrator" on the result page: Windows then shows its own prompt (`native.rs`,
//! `elevated.rs` and `blankr_core::cleaner::winelevate` say how and why that is safe).

mod elevated;
mod native;

pub use elevated::run_if_requested as run_elevated;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use blankr_core::cleaner::winelevate::{self, MAX_ITEMS};
use blankr_core::cleaner::{
    Action, AppIdentity, Category, CategoryResult, Context, Failure, Found, Item, Os, Outcome, Pending, Reason,
    Request, Scan, Summary, confirm_apps, confirm_clutter, find_leftovers, format_size, review_requests, run,
    scan_windows, selected_bytes, summarize, windows_places,
};
use blankr_core::theme::{
    ACCENT, DANGER, GOOD, IDLE_TAB, Pair, Rgba, SECONDARY_TEXT, SEPARATOR, TERTIARY_TEXT, TEXT, WARNING, rgb,
};
use blankr_ui::win::windows::Win32::Foundation::{HWND, RECT};
use blankr_ui::win::{
    Align, Button, Font, Surface, every, icon_font, ink, invalidate, stop_timer, text_width, themed, tooltip,
};
use native::{ComGuard, Program, Recycler};

use super::app::App;
use super::page::{Column, ScrollPage, Style, Tick, backdrop, plain};

const BIN: &str = "Recycle Bin";
const MARGIN: f64 = 14.0;
/// More than this many items in a category are not listed one by one, and are left alone.
const LISTED: usize = 80;
/// Where cards start, and how far their contents sit inside them.
const X0: f64 = 10.0;
const PAD: f64 = 12.0;
/// Items an opened category shows before "Show all".
const FIRST_ITEMS: usize = 6;
/// What the administrator buttons are called, and say when the pointer rests on them.
const ADMIN_LABEL: &str = "Remove as administrator";
/// How long to wait for a program's uninstaller, at most.
const UNINSTALL_SECONDS: u32 = 30 * 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Apps,
    Clutter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Name,
    Size,
}

/// What was moved, over one cleanup and the administrator step that follows it.
#[derive(Clone, Copy, Default)]
struct Counts {
    moved: (usize, u64),
    deleted: (usize, u64),
}

/// What a cleanup did, kept to draw the result page from.
struct Report {
    /// The headline and the lists. `None` for a plain message.
    summary: Option<Summary>,
    messages: Vec<String>,
    counts: Counts,
    /// The user closed Windows' prompt: nothing was changed.
    declined: bool,
    stopped: bool,
    /// The administrator who approved is another account, so the Recycle Bin that holds the
    /// items is that account's.
    other_account: bool,
}

impl Report {
    fn message(text: impl Into<String>) -> Report {
        Report {
            summary: None,
            messages: vec![text.into()],
            counts: Counts::default(),
            declined: false,
            stopped: false,
            other_account: false,
        }
    }

    /// `administrator` is `Some` after the administrator step (and says whether another account
    /// approved it); `before` is what the earlier part of the same cleanup moved.
    fn finished(summary: Summary, outcome: &Outcome, administrator: Option<bool>, before: Counts) -> Report {
        let add = |(count, bytes): (usize, u64), more: (usize, u64)| (count + more.0, bytes + more.1);
        let counts = Counts {
            moved: add(before.moved, (outcome.count(Action::Trash), outcome.trashed_bytes())),
            deleted: add(before.deleted, (outcome.count(Action::Delete), outcome.deleted_bytes())),
        };
        Report {
            summary: Some(summary),
            messages: Vec::new(),
            counts,
            declined: outcome.declined,
            stopped: outcome.cancelled,
            other_account: administrator == Some(true),
        }
    }

    fn remaining(&self) -> &[blankr_core::cleaner::Remaining] {
        self.summary.as_ref().map(|s| s.remaining.as_slice()).unwrap_or_default()
    }
}

enum Step {
    Choose,
    Uninstalling,
    Searching,
    Found,
    Confirm(String, String),
    Removing,
    Report(Report),
}

struct Review {
    program: Program,
    step: Step,
    uninstalled: bool,
    found: Vec<Found>,
    denied: bool,
}

enum ClutterState {
    Idle,
    Scanning(Option<Category>),
    Results,
    Confirm(String, String),
    Removing,
    Report(Report),
}

enum Event {
    Programs(Vec<Program>),
    UninstallerEnded,
    Leftovers(Vec<Found>, blankr_core::cleaner::Skipped),
    Progress(Category),
    Scanned(Scan),
    /// What was done, what was asked, and, after the administrator step, whether another
    /// account approved it.
    Removed(Outcome, Vec<Request>, Option<bool>),
    Failed(String),
}

struct State {
    section: Section,
    sort: Sort,
    programs: Vec<Program>,
    loaded: bool,
    review: Option<Review>,
    clutter: ClutterState,
    scan: Scan,
    /// What could not be removed and is still there, for "Try again" (kept for the visit).
    pending: Pending,
    /// Which categories show their items (one at a time).
    expanded: HashSet<Category>,
    /// Which open categories list all their items, not only the first few.
    more: HashSet<Category>,
    /// The administrator step is waiting for the user to answer Windows' prompt.
    waiting: bool,
    /// What the cleanup so far moved, for the result after the administrator step.
    carried: Counts,
    generation: u64,
    cancel: Arc<AtomicBool>,
    inbox: Option<Receiver<(u64, Event)>>,
    poll: Option<usize>,
    scale: f64,
}

thread_local! {
    /// Where the moving bar is, 0 to 1, and which window shows it (0 if none).
    static PHASE: Cell<f64> = const { Cell::new(0.0) };
    static BAR: Cell<isize> = const { Cell::new(0) };
    static STATE: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
    static PAGE: RefCell<Option<Rc<ScrollPage>>> = const { RefCell::new(None) };
    static VISIBLE: Cell<bool> = const { Cell::new(false) };
}

fn shared() -> Option<Rc<RefCell<State>>> {
    STATE.with(|s| s.borrow().clone())
}

pub struct CleanerView {
    pub page: Rc<ScrollPage>,
}

impl CleanerView {
    pub fn new(parent: HWND) -> CleanerView {
        let page = Rc::new(ScrollPage::new(parent));
        PAGE.with(|p| *p.borrow_mut() = Some(page.clone()));
        STATE.with(|s| {
            *s.borrow_mut() = Some(Rc::new(RefCell::new(State {
                section: Section::Apps,
                sort: Sort::Name,
                programs: Vec::new(),
                loaded: false,
                review: None,
                clutter: ClutterState::Idle,
                scan: Scan::default(),
                // What can never work is remembered from before; nothing else carries over.
                pending: native::policy()
                    .map(|p| {
                        let mut pending = Pending::load(&native::pending_file(), &p);
                        pending.clear();
                        pending
                    })
                    .unwrap_or_default(),
                expanded: HashSet::new(),
                more: HashSet::new(),
                waiting: false,
                carried: Counts::default(),
                generation: 0,
                cancel: Arc::default(),
                inbox: None,
                poll: None,
                scale: 1.0,
            })));
        });
        CleanerView { page }
    }

    pub fn layout(&self, _scale: f64) {
        self.page.layout();
    }

    /// The tab came into view: read the list of programs again (a few registry keys).
    pub fn on_show(&self, _app: &App, scale: f64) {
        VISIBLE.with(|v| v.set(true));
        if let Some(state) = shared() {
            let mut s = state.borrow_mut();
            s.scale = scale;
            let reading = s.review.is_none() && s.section == Section::Apps;
            let busy = s.inbox.is_some();
            drop(s);
            if reading && !busy {
                load_programs();
            }
            if busy {
                start_polling();
            }
        }
        rebuild();
    }

    /// Nothing may run while the tab is hidden: the timer is removed and a scan stops. A
    /// removal or uninstaller already under way is left to finish.
    pub fn on_hide(&self) {
        VISIBLE.with(|v| v.set(false));
        let Some(state) = shared() else { return };
        let mut s = state.borrow_mut();
        if let Some(timer) = s.poll.take() {
            stop_timer(timer);
        }
        let scanning = matches!(s.clutter, ClutterState::Scanning(_))
            || s.review.as_ref().is_some_and(|r| matches!(r.step, Step::Searching));
        if scanning {
            s.cancel.store(true, Ordering::Relaxed);
            s.generation += 1;
            s.inbox = None;
            if matches!(s.clutter, ClutterState::Scanning(_)) {
                s.clutter = ClutterState::Idle;
            }
            if let Some(review) = s.review.as_mut() {
                review.step = Step::Choose;
            }
        }
    }

    pub fn refresh_appearance(&self, scale: f64) {
        if let Some(state) = shared() {
            state.borrow_mut().scale = scale;
        }
        rebuild();
    }
}

// Jobs

/// Starts a background job whose events come back through `inbox`.
fn spawn(work: impl FnOnce(Sender<(u64, Event)>, u64, Arc<AtomicBool>) + Send + 'static) {
    let Some(state) = shared() else { return };
    let (sender, receiver) = channel();
    let (generation, cancel) = {
        let mut s = state.borrow_mut();
        s.cancel.store(true, Ordering::Relaxed);
        s.generation += 1;
        s.cancel = Arc::new(AtomicBool::new(false));
        s.inbox = Some(receiver);
        (s.generation, s.cancel.clone())
    };
    std::thread::spawn(move || work(sender, generation, cancel));
    start_polling();
}

fn start_polling() {
    let Some(state) = shared() else { return };
    let mut s = state.borrow_mut();
    if s.poll.is_none() && s.inbox.is_some() {
        s.poll = Some(every(0.15, poll));
    }
}

fn poll() {
    let Some(state) = shared() else { return };
    let mut events = Vec::new();
    let generation = state.borrow().generation;
    if let Some(inbox) = state.borrow().inbox.as_ref() {
        while let Ok((made_for, event)) = inbox.try_recv() {
            if made_for == generation {
                events.push(event);
            }
        }
    }
    let changed = !events.is_empty();
    for event in events {
        handle(&state, event);
    }
    if changed {
        rebuild();
    } else {
        // Only the moving bar is drawn again, and only while a job runs.
        PHASE.with(|p| p.set((p.get() + 0.04).fract()));
        let bar = BAR.with(Cell::get);
        if bar != 0 {
            invalidate(HWND(bar as *mut _));
        }
    }
}

fn handle(state: &Rc<RefCell<State>>, event: Event) {
    let mut s = state.borrow_mut();
    let mut finished = true;
    match event {
        Event::Programs(programs) => {
            s.programs = programs;
            s.loaded = true;
        }
        Event::UninstallerEnded => {
            if let Some(review) = s.review.as_mut() {
                review.uninstalled = true;
                review.step = Step::Choose;
            }
        }
        Event::Leftovers(found, skipped) => {
            let denied = !skipped.is_empty();
            if let Some(review) = s.review.as_mut() {
                review.found = found;
                review.denied = denied;
                review.step = Step::Found;
            }
        }
        Event::Progress(category) => {
            s.clutter = ClutterState::Scanning(Some(category));
            finished = false;
        }
        Event::Scanned(mut scan) => {
            limit_listing(&mut scan);
            s.scan = scan;
            s.clutter = ClutterState::Results;
        }
        Event::Removed(outcome, attempted, administrator) => {
            s.pending.apply(&attempted, &outcome);
            if let Err(e) = s.pending.save(&native::pending_file()) {
                eprintln!("saving what could not be removed failed: {e}");
            }
            let others: Vec<Failure> =
                s.pending.failures().into_iter().filter(|f| !attempted.iter().any(|r| r.path == f.path)).collect();
            let summary = summarize(&outcome, attempted.len(), BIN, Os::Windows, "", &others);
            let before = if administrator.is_some() { s.carried } else { Counts::default() };
            let mut report = Report::finished(summary, &outcome, administrator, before);
            s.carried = report.counts;
            s.waiting = false;
            if let Some(review) = s.review.as_mut().filter(|r| matches!(r.step, Step::Removing)) {
                if review.denied {
                    report.messages.push("Some folders could not be read.".to_owned());
                }
                review.step = Step::Report(report);
            } else {
                s.clutter = ClutterState::Report(report);
            }
        }
        Event::Failed(message) => {
            if s.review.as_ref().is_some_and(|r| matches!(r.step, Step::Uninstalling)) {
                if let Some(review) = s.review.as_mut() {
                    review.step = Step::Report(Report::message(message));
                }
            } else {
                s.clutter = ClutterState::Report(Report::message(message));
            }
        }
    }
    if finished {
        s.inbox = None;
        if let Some(timer) = s.poll.take() {
            stop_timer(timer);
        }
    }
}

/// Lists at most [`LISTED`] items per category; the rest are left unticked and unshown.
fn limit_listing(scan: &mut Scan) {
    for result in &mut scan.categories {
        if result.items.len() > LISTED {
            result.items.iter_mut().skip(LISTED).for_each(|i| i.selected = false);
        }
    }
}

fn load_programs() {
    spawn(|sender, generation, _| {
        let _ = sender.send((generation, Event::Programs(native::list_programs())));
    });
}

fn start_uninstaller(program: &Program) {
    let command = program.uninstall.clone();
    with_review(|r| r.step = Step::Uninstalling);
    spawn(move |sender, generation, _| match native::start_uninstaller(&command) {
        Ok(process) => {
            native::wait_for(process, UNINSTALL_SECONDS);
            let _ = sender.send((generation, Event::UninstallerEnded));
        }
        Err(message) => {
            let _ =
                sender.send((generation, Event::Failed(format!("The uninstaller could not be started: {message}"))));
        }
    });
}

fn look_for_leftovers(program: &Program) {
    let Some(policy) = native::policy() else { return };
    let (Some(roaming), Some(local)) = (native::roaming(), native::local()) else { return };
    with_review(|r| r.step = Step::Searching);
    let identity = AppIdentity { bundle_id: None, names: program.names(), other_ids: Vec::new() };
    spawn(move |sender, generation, cancel| {
        let places = windows_places(&roaming, &local);
        let (found, denied) = find_leftovers(&policy, &places, &identity, &cancel);
        if !cancel.load(Ordering::Relaxed) {
            let _ = sender.send((generation, Event::Leftovers(found, denied)));
        }
    });
}

fn start_scan() {
    let Some(policy) = native::policy() else {
        if let Some(s) = shared() {
            s.borrow_mut().clutter = ClutterState::Report(Report::message(
                "The Cleaner couldn't find your AppData folders, so it did nothing.",
            ));
        }
        return;
    };
    let (Some(local), temp) = (native::local(), native::temp()) else { return };
    if let Some(s) = shared() {
        let mut s = s.borrow_mut();
        s.clutter = ClutterState::Scanning(None);
        s.expanded.clear();
        s.more.clear();
        s.carried = Counts::default();
    }
    spawn(move |sender, generation, cancel| {
        let ctx = Context { now: std::time::SystemTime::now(), running: &[], installed_ids: &[] };
        let mut scan = scan_windows(&policy, &local, temp.as_deref(), &ctx, &cancel, &mut |category| {
            let _ = sender.send((generation, Event::Progress(category)));
        });
        // The Recycle Bin is read from the shell.
        if let Some((bytes, count)) = native::recycle_bin().filter(|(_, count)| *count > 0) {
            let bin = Item {
                path: std::path::PathBuf::from("Recycle Bin"),
                name: format!("Recycle Bin ({count} items)"),
                size: bytes,
                selected: true,
                locked: false,
            };
            scan.categories.push(CategoryResult { category: Category::Trash, items: vec![bin] });
        }
        if !cancel.load(Ordering::Relaxed) {
            let _ = sender.send((generation, Event::Scanned(scan)));
        }
    });
}

/// Removes what was asked: items to the Recycle Bin one by one (each checked again by
/// the policy), and the Recycle Bin itself through the shell.
fn start_removal(requests: Vec<Request>) {
    let Some(policy) = native::policy() else { return };
    spawn(move |sender, generation, cancel| {
        let _com = ComGuard::new();
        let (bin, items): (Vec<Request>, Vec<Request>) = requests.into_iter().partition(|r| r.action == Action::Delete);
        let mut outcome = run(&policy, &items, &Recycler, &cancel);
        if let Some(request) = bin.first() {
            match native::empty_recycle_bin() {
                Ok(()) => outcome.done.push(blankr_core::cleaner::Done {
                    path: request.path.clone(),
                    size: request.size,
                    action: Action::Delete,
                }),
                Err(message) => outcome.failed.push(Failure {
                    path: request.path.clone(),
                    reason: Reason::Other(message),
                    size: request.size,
                    action: Action::Delete,
                }),
            }
        }
        let mut attempted = items;
        attempted.extend(bin);
        let _ = sender.send((generation, Event::Removed(outcome, attempted, None)));
    });
}

/// "Remove as administrator": the items that failed for want of administrator rights, in one
/// request. Windows shows its own prompt; nothing here sees a credential. Closing the prompt
/// changes nothing and is never asked again by itself.
fn remove_as_administrator(only: Option<HashSet<std::path::PathBuf>>) {
    act(move || {
        let Some(state) = shared() else { return };
        let (mut asked, _) = winelevate::needing_admin(state.borrow().pending.failures());
        // One category's items, when its own button was pressed.
        if let Some(only) = &only {
            asked.retain(|f| only.contains(&f.path));
        }
        asked.truncate(MAX_ITEMS);
        if asked.is_empty() {
            return;
        }
        {
            let mut s = state.borrow_mut();
            s.waiting = true;
            match s.review.as_mut().filter(|r| matches!(r.step, Step::Report(_))) {
                Some(review) => review.step = Step::Removing,
                None => {
                    s.section = Section::Clutter;
                    s.clutter = ClutterState::Removing;
                }
            }
        }
        spawn(move |sender, generation, _| {
            let attempted: Vec<Request> =
                asked.iter().map(|f| Request { path: f.path.clone(), size: f.size, action: f.action }).collect();
            let (launch, answer) = native::remove_as_administrator(&asked);
            let other_account = answer.as_ref().is_some_and(|a| a.other_account);
            let outcome = winelevate::merge(Outcome::default(), asked, &launch, answer.as_ref());
            let _ = sender.send((generation, Event::Removed(outcome, attempted, Some(other_account))));
        });
    });
}

// Actions, always run after the click that caused them has finished.

fn act(action: impl FnOnce() + 'static) {
    blankr_ui::win::after(0.0, move || {
        action();
        rebuild();
    });
}

fn set_section(section: Section) {
    act(move || {
        let Some(state) = shared() else { return };
        state.borrow_mut().section = section;
        let load = section == Section::Apps && state.borrow().review.is_none() && state.borrow().inbox.is_none();
        if load {
            load_programs();
        }
    });
}

fn open_review(index: usize) {
    act(move || {
        let Some(state) = shared() else { return };
        let program = state.borrow().programs.get(index).cloned();
        if let Some(program) = program {
            state.borrow_mut().review =
                Some(Review { program, step: Step::Choose, uninstalled: false, found: Vec::new(), denied: false });
        }
    });
}

fn leave_review() {
    act(|| {
        let Some(state) = shared() else { return };
        {
            let mut s = state.borrow_mut();
            s.review = None;
            s.cancel.store(true, Ordering::Relaxed);
            s.generation += 1;
            s.inbox = None;
        }
        load_programs();
    });
}

fn with_review<R>(read: impl FnOnce(&mut Review) -> R) -> Option<R> {
    let state = shared()?;
    let mut s = state.borrow_mut();
    s.review.as_mut().map(read)
}

fn toggle_found(index: usize, on: bool) {
    act(move || {
        with_review(|r| {
            if let Some(f) = r.found.get_mut(index) {
                f.selected = on;
            }
        });
    });
}

fn toggle_item(category: usize, index: usize, on: bool) {
    act(move || {
        if let Some(state) = shared()
            && let Some(item) =
                state.borrow_mut().scan.categories.get_mut(category).and_then(|c| c.items.get_mut(index))
        {
            item.selected = on;
        }
    });
}

fn toggle_category(category: usize, on: bool) {
    act(move || {
        if let Some(state) = shared()
            && let Some(result) = state.borrow_mut().scan.categories.get_mut(category)
        {
            result.items.iter_mut().take(LISTED).for_each(|i| i.selected = on);
        }
    });
}

fn ask_to_remove_leftovers() {
    act(|| {
        with_review(|r| {
            let (title, text) = confirm_apps(&r.found, BIN);
            r.step = Step::Confirm(title, text);
        });
    });
}

fn ask_to_clean() {
    act(|| {
        if let Some(state) = shared() {
            let mut s = state.borrow_mut();
            let (title, text) = confirm_clutter(&s.scan, BIN);
            s.clutter = ClutterState::Confirm(title, text);
        }
    });
}

fn confirm_removal(apps: bool) {
    act(move || {
        let Some(state) = shared() else { return };
        state.borrow_mut().carried = Counts::default();
        let requests = if apps {
            let requests = with_review(|r| {
                r.step = Step::Removing;
                review_requests(&r.found)
            });
            requests.unwrap_or_default()
        } else {
            let mut s = state.borrow_mut();
            s.clutter = ClutterState::Removing;
            s.scan.requests()
        };
        start_removal(requests);
    });
}

/// "Try again": only what could not be removed, each checked again by the policy.
fn retry_failed() {
    act(|| {
        let Some(state) = shared() else { return };
        let requests = state.borrow().pending.retry_requests();
        if requests.is_empty() {
            return;
        }
        {
            let mut s = state.borrow_mut();
            s.carried = Counts::default();
            match s.review.as_mut().filter(|r| matches!(r.step, Step::Report(_))) {
                Some(review) => review.step = Step::Removing,
                None => {
                    s.section = Section::Clutter;
                    s.clutter = ClutterState::Removing;
                }
            }
        }
        start_removal(requests);
    });
}

fn toggle_expanded(category: Category) {
    act(move || {
        if let Some(state) = shared() {
            let mut s = state.borrow_mut();
            if s.expanded.remove(&category) {
                s.more.remove(&category);
            } else {
                // One category open at a time: opening one closes the last.
                s.expanded.clear();
                s.more.clear();
                s.expanded.insert(category);
            }
        }
    });
}

fn toggle_more(category: Category) {
    act(move || {
        if let Some(state) = shared() {
            let mut s = state.borrow_mut();
            if !s.more.remove(&category) {
                s.more.insert(category);
            }
        }
    });
}

/// The items that failed for want of administrator rights and that the administrator step
/// may try.
fn admin_paths(state: &State) -> HashSet<std::path::PathBuf> {
    winelevate::needing_admin(state.pending.failures()).0.into_iter().map(|f| f.path).collect()
}

fn back_from_confirm(apps: bool) {
    act(move || {
        if apps {
            with_review(|r| r.step = Step::Found);
        } else if let Some(state) = shared() {
            state.borrow_mut().clutter = ClutterState::Results;
        }
    });
}

fn stop_job() {
    act(|| {
        let Some(state) = shared() else { return };
        let mut s = state.borrow_mut();
        s.cancel.store(true, Ordering::Relaxed);
        if matches!(s.clutter, ClutterState::Scanning(_)) {
            s.generation += 1;
            s.inbox = None;
            s.clutter = ClutterState::Idle;
            if let Some(timer) = s.poll.take() {
                stop_timer(timer);
            }
        }
    });
}

fn rebuild() {
    if !VISIBLE.with(Cell::get) {
        return;
    }
    let (Some(state), Some(page)) = (shared(), PAGE.with(|p| p.borrow().clone())) else { return };
    let scale = state.borrow().scale;
    BAR.with(|b| b.set(0));
    page.build(scale, |c| fill(c, &state.borrow()));
}

// Drawing

fn card_wash() -> Rgba {
    themed(IDLE_TAB)
}

fn body() -> Style {
    Style::new(12.0, themed(TEXT), plain())
}

fn small() -> Style {
    Style::new(11.0, themed(SECONDARY_TEXT), plain())
}

fn warning() -> Style {
    Style::new(11.0, themed(WARNING), plain())
}

/// Text that sits on a card.
fn on_card(size: f64, color: Rgba) -> Style {
    Style::new(size, color, card_wash())
}

fn items_text(count: usize) -> String {
    if count == 1 { "1 item".to_owned() } else { format!("{count} items") }
}

fn note(c: &mut Column, text: &str, style: Style) {
    let width = c.width() - 2.0 * MARGIN;
    let (_, height) = c.text_at(text, MARGIN, c.y, width, style);
    c.y += height + 6.0;
}

fn heading(c: &mut Column, text: &str, detail: &str) {
    let width = c.width() - 2.0 * MARGIN;
    let style = Style::new(13.0, themed(TEXT), plain()).semibold();
    c.text_at(text, MARGIN, c.y, width - 90.0, style);
    if !detail.is_empty() {
        c.text_at(detail, MARGIN + width - 86.0, c.y + 1.0, 86.0, small());
    }
    c.y += 24.0;
}

/// A button on a card, with what it does.
struct Act {
    label: String,
    primary: bool,
    run: Rc<dyn Fn()>,
}

fn act_button(label: &str, primary: bool, run: impl Fn() + 'static) -> Act {
    Act { label: label.to_owned(), primary, run: Rc::new(run) }
}

/// The one button that does what the page is for: filled with the accent colour.
fn primary_button(c: &mut Column, title: &str, x: f64, action: impl Fn() + 'static) -> f64 {
    let scale = c.scale;
    let width = text_width(title, &Font::semibold(12.0 * scale)) / scale + 28.0;
    let label = title.to_owned();
    let button = Button::new(c.view.hwnd, title, move |canvas, state| {
        backdrop(canvas, card_wash());
        let radius = 6.0 * scale;
        let strength = if state.pressed {
            0.78
        } else if state.hover {
            0.9
        } else {
            1.0
        };
        canvas.round(canvas.bounds(), radius, Rgba { a: strength, ..themed(ACCENT) });
        canvas.text(&label, canvas.bounds(), &Font::semibold(12.0 * scale), rgb(0xFFFFFF), Align::Center);
        if state.focused {
            canvas.outline(canvas.bounds(), radius, themed(TEXT), 1.5 * scale.max(1.0));
        }
    })
    .on_click(action);
    c.place(button.hwnd, x, c.y, width, 26.0);
    width
}

/// A row of buttons starting at `x`, then the space it takes.
fn buttons(c: &mut Column, x: f64, acts: Vec<Act>) {
    let mut x = x;
    for item in acts {
        let run = item.run.clone();
        let width = if item.primary {
            primary_button(c, &item.label, x, move || run())
        } else {
            c.button(&item.label, x, card_wash, move || run())
        };
        x += width + 8.0;
    }
    c.y += 32.0;
}

/// A thin bar that slides back and forth while something runs. Only this bar is drawn
/// again on each tick of the job's timer.
fn busy_bar(c: &mut Column, x: f64, width: f64) {
    let bar = Surface::new(
        c.view.hwnd,
        |canvas| {
            backdrop(canvas, card_wash());
            let (w, h) = (canvas.width, canvas.height);
            let radius = f64::from(h) / 2.0;
            canvas.round(canvas.bounds(), radius, Rgba { a: 0.10, ..themed(TEXT) });
            let t = PHASE.with(Cell::get);
            let sweep = if t < 0.5 { t * 2.0 } else { 2.0 - t * 2.0 };
            let length = (f64::from(w) * 0.3).round() as i32;
            let left = (f64::from(w - length) * sweep).round() as i32;
            canvas.round(RECT { left, top: 0, right: left + length, bottom: h }, radius, themed(ACCENT));
        },
        |_, _, _, _| None,
    );
    BAR.with(|b| b.set(bar.hwnd.0 as isize));
    c.place(bar.hwnd, x, c.y, width, 4.0);
}

/// A still bar: how much of the whole `share` is.
fn share_bar(c: &mut Column, share: f64, x: f64, width: f64) {
    let bar = Surface::new(
        c.view.hwnd,
        move |canvas| {
            backdrop(canvas, card_wash());
            let radius = f64::from(canvas.height) / 2.0;
            canvas.round(canvas.bounds(), radius, Rgba { a: 0.10, ..themed(TEXT) });
            if share > 0.0 {
                let length = (f64::from(canvas.width) * share.min(1.0)).round() as i32;
                let filled = RECT { left: 0, top: 0, right: length.max(canvas.height), bottom: canvas.height };
                canvas.round(filled, radius, themed(ACCENT));
            }
        },
        |_, _, _, _| None,
    );
    c.place(bar.hwnd, x, c.y, width, 4.0);
}

/// The panel's headline card: a big title (a size, or a sentence), a line under it, an
/// optional moving bar, and the buttons.
fn hero(c: &mut Column, title: &str, size: f64, detail: &str, busy: bool, acts: Vec<Act>) {
    let width = c.width() - 2.0 * X0;
    let top = c.y;
    c.y += PAD;
    let (_, height) = c.text_at(title, X0 + PAD, c.y, width - 2.0 * PAD, on_card(size, themed(TEXT)).semibold());
    c.y += height + 4.0;
    if !detail.is_empty() {
        let (_, height) = c.text_at(detail, X0 + PAD, c.y, width - 2.0 * PAD, on_card(11.5, themed(SECONDARY_TEXT)));
        c.y += height + 8.0;
    }
    if busy {
        c.y += 2.0;
        busy_bar(c, X0 + PAD, width - 2.0 * PAD);
        c.y += 14.0;
    }
    if !acts.is_empty() {
        buttons(c, X0 + PAD, acts);
    }
    c.y += PAD - 4.0;
    c.card(X0, top, width);
    c.y += 8.0;
}

/// A button's width, as `buttons` and `primary_button` make it.
fn act_width(c: &Column, item: &Act) -> f64 {
    if item.primary {
        text_width(&item.label, &Font::semibold(12.0 * c.scale)) / c.scale + 28.0
    } else {
        text_width(&item.label, &Font::ui(12.0 * c.scale)) / c.scale + 22.0
    }
}

/// The small amber button that removes what needs administrator permission: a lock on a
/// soft tile, with the number of items on a badge. It is named and has a tooltip.
fn shield_button(c: &mut Column, count: usize, x: f64, y: f64, action: Rc<dyn Fn()>) -> f64 {
    let scale = c.scale;
    let number = if count > 99 { "99+".to_owned() } else { count.to_string() };
    let name = format!("{ADMIN_LABEL}, {}", items_text(count));
    let button = Button::new(c.view.hwnd, &name, move |canvas, state| {
        backdrop(canvas, card_wash());
        let px = |v: f64| (v * scale).round() as i32;
        let tile = RECT { left: 0, top: px(2.0), right: px(30.0), bottom: canvas.height };
        let strength = if state.pressed {
            0.30
        } else if state.hover {
            0.22
        } else {
            0.14
        };
        canvas.round(tile, 6.0 * scale, Rgba { a: strength, ..themed(WARNING) });
        canvas.text("\u{E72E}", tile, &icon_font(13.0 * scale), themed(WARNING), Align::Center);
        let badge = RECT { left: px(30.0) - px(14.0), top: 0, right: px(30.0) + px(2.0), bottom: px(13.0) };
        canvas.round(badge, 6.5 * scale, themed(WARNING));
        canvas.text(&number, badge, &Font::semibold(8.5 * scale), rgb(0xFFFFFF), Align::Center);
        if state.focused {
            canvas.outline(tile, 6.0 * scale, themed(TEXT), scale.max(1.0));
        }
    })
    .on_click(move || action());
    tooltip(button.hwnd, ADMIN_LABEL);
    c.place(button.hwnd, x, y, 32.0, 28.0);
    32.0
}

/// What the Clutter page's top card shows.
struct Top<'a> {
    /// A size or a few words, big.
    title: &'a str,
    /// One short line under it.
    caption: &'a str,
    busy: bool,
    /// How much of what was found is ticked, 0 to 1, drawn as a still bar.
    share: Option<f64>,
    /// From left to right; the one that is `primary` is last.
    acts: Vec<Act>,
    /// The administrator button, with the number of items it will remove.
    shield: Option<(usize, Rc<dyn Fn()>)>,
}

/// The Clutter page's top card, compact: the title and one line at the left, the buttons at
/// the right on the same rows (Scan or Clean, the lock for what needs administrator
/// permission, and Scan again or Stop), and a bar only while something is going on.
fn clutter_top(c: &mut Column, top_card: Top) {
    let Top { title, caption, busy, share, acts, mut shield } = top_card;
    let width = c.width() - 2.0 * X0;
    let top = c.y;
    let row = top + PAD + 2.0;
    let mut right = X0 + width - PAD;
    c.y = row;
    if !acts.iter().any(|a| a.primary)
        && let Some((count, run)) = shield.take()
    {
        right -= shield_button(c, count, right - 32.0, row - 1.0, run) + 8.0;
    }
    for item in acts.iter().rev() {
        let at = right - act_width(c, item);
        let run = item.run.clone();
        if item.primary {
            primary_button(c, &item.label, at, move || run());
        } else {
            c.button(&item.label, at, card_wash, move || run());
        }
        right = at - 8.0;
        if item.primary
            && let Some((count, run)) = shield.take()
        {
            right -= shield_button(c, count, right - 32.0, row - 1.0, run) + 8.0;
        }
    }
    let room = (right + 8.0 - (X0 + PAD) - 8.0).max(80.0);
    c.y = top + PAD;
    let (_, height) = c.text_at(title, X0 + PAD, c.y, room, on_card(22.0, themed(TEXT)).semibold());
    c.y += height + 1.0;
    if !caption.is_empty() {
        let (_, height) = c.text_at(caption, X0 + PAD, c.y, room, on_card(11.5, themed(SECONDARY_TEXT)));
        c.y += height;
    }
    if busy {
        c.y += 8.0;
        busy_bar(c, X0 + PAD, width - 2.0 * PAD);
        c.y += 4.0;
    } else if let Some(share) = share {
        c.y += 8.0;
        share_bar(c, share, X0 + PAD, width - 2.0 * PAD);
        c.y += 4.0;
    }
    c.y += PAD;
    c.card(X0, top, width);
    c.y += 6.0;
}

/// A round badge with one symbol.
fn badge(c: &mut Column, glyph: &'static str, tint: Pair, x: f64, y: f64) {
    let scale = c.scale;
    let surface = Surface::new(
        c.view.hwnd,
        move |canvas| {
            backdrop(canvas, card_wash());
            let area = canvas.bounds();
            canvas.round(area, f64::from(canvas.width) / 2.0, Rgba { a: 0.16, ..themed(tint) });
            canvas.text(glyph, area, &icon_font(14.0 * scale), themed(tint), Align::Center);
        },
        |_, _, _, _| None,
    );
    c.place(surface.hwnd, x, y, 30.0, 30.0);
}

/// A result: a badge in a colour that says how it went, a title, lines, and maybe a button.
fn status_card(c: &mut Column, glyph: &'static str, tint: Pair, title: &str, lines: &[String], acts: Vec<Act>) {
    status_card_with(c, glyph, tint, title, lines, acts, None);
}

/// The same, with the administrator button at the top right of the card.
fn status_card_with(
    c: &mut Column,
    glyph: &'static str,
    tint: Pair,
    title: &str,
    lines: &[String],
    acts: Vec<Act>,
    shield: Option<(usize, Rc<dyn Fn()>)>,
) {
    let width = c.width() - 2.0 * X0;
    let top = c.y;
    badge(c, glyph, tint, X0 + PAD, top + PAD);
    let reserved = if shield.is_some() { 40.0 } else { 0.0 };
    let (x, text_width) = (X0 + PAD + 40.0, width - 2.0 * PAD - 40.0 - reserved);
    if let Some((count, run)) = shield {
        shield_button(c, count, X0 + width - PAD - 32.0, top + PAD + 1.0, run);
    }
    c.y = top + PAD + 6.0;
    let (_, height) = c.text_at(title, x, c.y, text_width, on_card(13.0, themed(TEXT)).semibold());
    c.y += height + 3.0;
    for line in lines {
        let (_, height) = c.text_at(line, x, c.y, text_width, on_card(11.5, themed(SECONDARY_TEXT)));
        c.y += height + 3.0;
    }
    c.y = c.y.max(top + PAD + 36.0) + 4.0;
    if !acts.is_empty() {
        buttons(c, x, acts);
    }
    c.y += PAD - 6.0;
    c.card(X0, top, width);
    c.y += 8.0;
}

/// Two buttons that choose between the sections; the current one is drawn as a heading.
fn sections(c: &mut Column, current: Section) {
    let top = c.y;
    let mut x = MARGIN;
    for (section, title) in [(Section::Apps, "Apps"), (Section::Clutter, "Clutter")] {
        if section == current {
            let style = Style::new(13.0, themed(ACCENT), plain()).semibold();
            let (_, _) = c.text_at(title, x + 11.0, top + 4.0, 80.0, style);
            x += 70.0;
        } else {
            let width = c.button(title, x, plain, move || set_section(section));
            x += width + 8.0;
        }
    }
    c.y = top + 34.0;
}

fn fill(c: &mut Column, state: &State) {
    c.y = 8.0;
    sections(c, state.section);
    match state.section {
        Section::Apps => match &state.review {
            None => program_list(c, state),
            Some(review) => review_page(c, state, review),
        },
        Section::Clutter => clutter_page(c, state),
    }
    c.y += 12.0;
}

fn program_list(c: &mut Column, state: &State) {
    let width = c.width() - 2.0 * MARGIN;
    if !state.loaded {
        note(c, "Looking for programs\u{2026}", small());
        return;
    }
    let sort_now = state.sort;
    let mut x = MARGIN;
    c.text_at("Sort by", x, c.y + 4.0, 60.0, small());
    x += 56.0;
    for (sort, title) in [(Sort::Name, "Name"), (Sort::Size, "Size")] {
        if sort == sort_now {
            c.text_at(title, x + 11.0, c.y + 4.0, 60.0, Style::new(12.0, themed(ACCENT), plain()).semibold());
            x += 58.0;
        } else {
            let w = c.button(title, x, plain, move || {
                act(move || {
                    if let Some(state) = shared() {
                        state.borrow_mut().sort = sort;
                    }
                })
            });
            x += w + 6.0;
        }
    }
    c.y += 32.0;
    let mut order: Vec<usize> = (0..state.programs.len()).collect();
    order.sort_by(|&a, &b| {
        let (a, b) = (&state.programs[a], &state.programs[b]);
        let by_name = a.name.to_lowercase().cmp(&b.name.to_lowercase());
        if state.sort == Sort::Size { b.size.unwrap_or(0).cmp(&a.size.unwrap_or(0)).then(by_name) } else { by_name }
    });
    if order.is_empty() {
        note(c, "No programs were found in the list Windows keeps.", small());
    }
    for index in order {
        let program = &state.programs[index];
        let title: String = if program.name.chars().count() > 38 {
            program.name.chars().take(37).chain(std::iter::once('\u{2026}')).collect()
        } else {
            program.name.clone()
        };
        c.button(&title, MARGIN - 8.0, plain, move || open_review(index));
        c.y += 25.0;
        let mut detail: Vec<String> = Vec::new();
        if !program.publisher.is_empty() {
            detail.push(program.publisher.clone());
        }
        if let Some(bytes) = program.size {
            detail.push(format!("about {}", format_size(bytes)));
        }
        if !detail.is_empty() {
            c.text_at(&detail.join("  \u{b7}  "), MARGIN, c.y - 2.0, width, small());
            c.y += 16.0;
        }
        c.y += 6.0;
    }
    note(c, "Sizes are what each program's installer reported. Windows' own components are not listed.", small());
}

/// "Working..." with a moving bar, and what it is waiting for.
fn working(c: &mut Column, state: &State, title: &str) {
    let detail = if state.waiting {
        "Waiting for Windows to ask for your permission. Approve its prompt to go on, or close it to leave everything as it is."
    } else {
        "Moving items to the Recycle Bin. Nothing is removed that you did not tick."
    };
    hero(c, title, 15.0, detail, true, Vec::new());
}

fn review_page(c: &mut Column, state: &State, review: &Review) {
    let width = c.width() - 2.0 * MARGIN;
    let top = c.y;
    if !matches!(review.step, Step::Uninstalling | Step::Removing | Step::Searching) {
        c.button("\u{2039} Programs", MARGIN - 8.0, plain, leave_review);
    }
    c.y = top + 30.0;
    heading(c, &review.program.name, "");
    match &review.step {
        Step::Choose => {
            if review.uninstalled {
                note(
                    c,
                    "The uninstaller has finished. Some uninstallers hand over to another program, so give it a moment, then look for leftovers.",
                    small(),
                );
            } else {
                note(
                    c,
                    "Windows removes a program with the uninstaller it came with. This opens it; it may ask for your permission itself. Nothing in Program Files is deleted by hand.",
                    small(),
                );
            }
            let program = review.program.clone();
            c.button("Run the uninstaller", MARGIN - 8.0, plain, move || {
                act({
                    let program = program.clone();
                    move || start_uninstaller(&program)
                })
            });
            c.y += 32.0;
            let program = review.program.clone();
            c.button("Look for leftovers", MARGIN - 8.0, plain, move || {
                act({
                    let program = program.clone();
                    move || look_for_leftovers(&program)
                })
            });
            c.y += 32.0;
            note(
                c,
                "Leftovers are looked for in AppData (Roaming and Local) by exact folder name only, so another program's files are never matched. Do this after the program is uninstalled.",
                small(),
            );
        }
        Step::Uninstalling => {
            note(c, "Waiting for the uninstaller to finish. You can leave this page; it carries on.", small())
        }
        Step::Searching => note(c, "Looking for leftovers\u{2026} Nothing is changed.", small()),
        Step::Removing => working(c, state, "Cleaning up\u{2026}"),
        Step::Found => {
            if review.found.is_empty() {
                note(c, "No leftover folders were found by exact name.", body());
            } else {
                heading(c, "May contain your data", &format_size(review.found.iter().map(|f| f.size).sum()));
                note(
                    c,
                    "These folders carry the program's exact name. They could hold your documents, accounts or settings, so none are ticked: look before you tick.",
                    warning(),
                );
            }
            for (index, found) in review.found.iter().enumerate() {
                let title = format!("{}  \u{b7}  {}", found.name, format_size(found.size));
                let tick = Tick { title: &title, on: found.selected, size: 12.0, wash: plain };
                c.checkbox(tick, MARGIN, width, move |on| toggle_found(index, on));
                c.y += 22.0;
                let place = found.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                c.text_at(&format!("{}  \u{b7}  {place}", found.what), MARGIN + 21.0, c.y - 2.0, width - 21.0, small());
                c.y += 20.0;
            }
            if review.denied {
                note(c, "Some folders could not be read.", small());
            }
            if review.found.iter().any(|f| f.selected) {
                let label = format!("Move to {BIN} ({})\u{2026}", format_size(selected_bytes(&review.found)));
                c.button(&label, MARGIN - 8.0, plain, ask_to_remove_leftovers);
                c.y += 32.0;
            }
        }
        Step::Confirm(title, text) => {
            heading(c, title, "");
            note(c, text, body());
            c.button(&format!("Move to {BIN}"), MARGIN - 8.0, plain, || confirm_removal(true));
            c.y += 30.0;
            c.button("Cancel", MARGIN - 8.0, plain, || back_from_confirm(true));
            c.y += 30.0;
        }
        Step::Report(report) => report_view(c, state, report, Some(act_button("Done", false, leave_review))),
    }
}

fn clutter_page(c: &mut Column, state: &State) {
    match &state.clutter {
        ClutterState::Idle => {
            clutter_top(
                c,
                Top {
                    title: "Clean up",
                    caption: "Temporary files, crash dumps, the Recycle Bin",
                    busy: false,
                    share: None,
                    acts: vec![act_button("Scan", true, || act(start_scan))],
                    shield: None,
                },
            );
            note(c, "Frees disk space only. Browser caches are left alone.", small());
        }
        ClutterState::Scanning(category) => {
            let text = match category {
                Some(category) => format!("Reading {}\u{2026}", category_title(*category).to_lowercase()),
                None => "Starting\u{2026}".to_owned(),
            };
            clutter_top(
                c,
                Top {
                    title: "Scanning",
                    caption: &text,
                    busy: true,
                    share: None,
                    acts: vec![act_button("Stop", false, stop_job)],
                    shield: None,
                },
            );
        }
        ClutterState::Results => results(c, state),
        ClutterState::Confirm(title, text) => {
            let permanent_only = title.starts_with("Empty");
            let label = if permanent_only { format!("Empty the {BIN}") } else { "Clean".to_owned() };
            hero(
                c,
                title,
                15.0,
                text,
                false,
                vec![
                    act_button(&label, true, || confirm_removal(false)),
                    act_button("Cancel", false, || back_from_confirm(false)),
                ],
            );
        }
        ClutterState::Removing => {
            let caption = if state.waiting {
                "Waiting for Windows to ask for your permission\u{2026}"
            } else {
                "Moving items to the Recycle Bin\u{2026}"
            };
            clutter_top(c, Top { title: "Cleaning", caption, busy: true, share: None, acts: Vec::new(), shield: None });
        }
        ClutterState::Report(report) => {
            let Counts { moved, deleted } = report.counts;
            let removed = moved.0 + deleted.0;
            let left = report.remaining().len();
            let caption = if report.summary.is_none() {
                report.messages.first().cloned().unwrap_or_default()
            } else if left == 0 {
                format!("{} removed", items_text(removed))
            } else {
                format!("{removed} removed \u{b7} {left} left")
            };
            let mut acts = Vec::new();
            if !state.pending.retry_requests().is_empty() {
                acts.push(act_button("Try again", false, retry_failed));
            }
            acts.push(act_button("Scan again", true, || act(start_scan)));
            clutter_top(
                c,
                Top {
                    title: &format_size(moved.1 + deleted.1),
                    caption: &caption,
                    busy: false,
                    share: None,
                    acts,
                    shield: shield_for(state, None),
                },
            );
            report_view(c, state, report, None);
        }
    }
}

/// The administrator button, with how many items it will remove, when there are any (in one
/// category, or everywhere).
fn shield_for(state: &State, only: Option<HashSet<std::path::PathBuf>>) -> Option<(usize, Rc<dyn Fn()>)> {
    let waiting = admin_paths(state);
    let count = match &only {
        Some(only) => only.intersection(&waiting).count(),
        None => waiting.len().min(MAX_ITEMS),
    };
    let run: Rc<dyn Fn()> = Rc::new(move || remove_as_administrator(only.clone()));
    (count > 0).then_some((count, run))
}

// Results

fn category_title(category: Category) -> &'static str {
    if category == Category::Trash { BIN } else { category.title() }
}

fn category_blurb(category: Category) -> &'static str {
    if category == Category::Trash { "Emptying the Recycle Bin deletes these for good." } else { category.blurb() }
}

/// One symbol for each kind of clutter.
fn category_glyph(category: Category) -> &'static str {
    match category {
        Category::UserCaches => "\u{E7B8}",
        Category::TempFiles => "\u{E7C3}",
        Category::OldLogs => "\u{E81C}",
        Category::CrashReports => "\u{E7BA}",
        Category::Trash => "\u{E74D}",
        Category::Orphans => "\u{E838}",
    }
}

fn results(c: &mut Column, state: &State) {
    let totals = state.scan.totals();
    let selected = totals.to_trash_bytes + totals.delete_bytes;
    let count = totals.to_trash_count + totals.delete_count;
    let found = state.scan.found_bytes();
    let any = state.scan.categories.iter().any(|c| !c.items.is_empty());
    let title = if any { format_size(selected) } else { "All clean".to_owned() };
    let caption = if !any {
        "Nothing to clean right now".to_owned()
    } else if count == 0 {
        format!("Nothing ticked \u{b7} {} found", format_size(found))
    } else {
        format!("{} \u{b7} of {} found", items_text(count), format_size(found))
    };
    let mut acts = vec![act_button("Scan again", false, || act(start_scan))];
    if count > 0 {
        acts.push(act_button("Clean", true, ask_to_clean));
    }
    let share = (any && found > 0).then(|| selected as f64 / found as f64);
    clutter_top(c, Top { title: &title, caption: &caption, busy: false, share, acts, shield: shield_for(state, None) });
    for (index, result) in state.scan.categories.iter().enumerate() {
        if !result.items.is_empty() {
            category_card(c, state, index, result, found);
        }
    }
    if state.scan.skipped_private() {
        note(c, "Some folders were skipped because Windows keeps them private.", small());
    }
}

/// A box that is ticked, partly ticked (`1`) or not ticked, for a whole category.
fn tick_box(c: &mut Column, name: &str, state: u8, x: f64, y: f64, action: impl Fn() + 'static) {
    let scale = c.scale;
    let words = ["not selected", "partly selected", "selected"][usize::from(state.min(2))];
    let button = Button::new(c.view.hwnd, &format!("{name}, {words}"), move |canvas, st| {
        backdrop(canvas, card_wash());
        let side = (16.0 * scale).round() as i32;
        let (left, top) = ((canvas.width - side) / 2, (canvas.height - side) / 2);
        let square = RECT { left, top, right: left + side, bottom: top + side };
        if state == 0 {
            canvas.outline(square, 3.0 * scale, ink(themed(TERTIARY_TEXT)), (1.2 * scale).max(1.0));
        } else {
            canvas.round(square, 3.0 * scale, themed(ACCENT));
            if state >= 2 {
                canvas.text("\u{E73E}", square, &icon_font(10.0 * scale), rgb(0xFFFFFF), Align::Center);
            } else {
                let dash = (2.0 * scale).round().max(1.0) as i32;
                let inset = (4.0 * scale).round() as i32;
                let middle = top + side / 2;
                canvas.fill(
                    RECT {
                        left: left + inset,
                        top: middle - dash / 2,
                        right: left + side - inset,
                        bottom: middle + dash - dash / 2,
                    },
                    rgb(0xFFFFFF),
                );
            }
        }
        if st.hover {
            canvas.round(square, 3.0 * scale, Rgba { a: 0.08, ..themed(TEXT) });
        }
        if st.focused {
            canvas.outline(canvas.bounds(), 4.0 * scale, themed(ACCENT), scale.max(1.0));
        }
    })
    .on_click(action);
    c.place(button.hwnd, x, y, 24.0, 24.0);
}

/// What the row at the top of a category shows.
struct Header {
    glyph: &'static str,
    title: String,
    detail: String,
    size: String,
    /// What the category is, shown when the pointer rests on the row.
    tip: String,
    /// This category's share of everything found, 0 to 1.
    share: f64,
    open: bool,
}

/// The height of a category's row, and of an item inside it.
const HEAD: f64 = 40.0;
const ROW: f64 = 22.0;

/// The clickable top of a category card, on one compact row: symbol, name, count, a bar for
/// the share of everything found, size and the arrow. Pressing it shows or hides the items.
/// Columns are measured from the right edge, so every row lines up.
fn category_header(c: &mut Column, head: Header, x: f64, width: f64, action: impl Fn() + 'static) {
    let scale = c.scale;
    let tip = head.tip.clone();
    let name = format!("{}, {}, {}", head.title, head.detail, if head.open { "showing items" } else { "items hidden" });
    let button = Button::new(c.view.hwnd, &name, move |canvas, state| {
        backdrop(canvas, card_wash());
        let px = |v: f64| (v * scale).round() as i32;
        let (w, h) = (canvas.width, canvas.height);
        if state.hover || state.pressed {
            let strength = if state.pressed { 0.10 } else { 0.05 };
            canvas.round(canvas.bounds(), 8.0 * scale, Rgba { a: strength, ..themed(TEXT) });
        }
        let badge = RECT { left: px(2.0), top: px(7.0), right: px(28.0), bottom: px(33.0) };
        canvas.round(badge, 7.0 * scale, Rgba { a: 0.14, ..themed(ACCENT) });
        canvas.text(head.glyph, badge, &icon_font(13.0 * scale), themed(ACCENT), Align::Center);
        let left = px(38.0);
        let title = RECT { left, top: px(3.0), right: w - px(104.0), bottom: px(22.0) };
        canvas.text(&head.title, title, &Font::semibold(12.5 * scale), themed(TEXT), Align::Left);
        let detail = RECT { left, top: px(22.0), right: left + px(64.0), bottom: px(38.0) };
        canvas.text(&head.detail, detail, &Font::ui(11.0 * scale), ink(themed(SECONDARY_TEXT)), Align::Left);
        // The size, right-aligned in its own column.
        let size = RECT { left: w - px(112.0), top: px(10.0), right: w - px(58.0), bottom: px(30.0) };
        canvas.text(&head.size, size, &Font::semibold(12.0 * scale), themed(TEXT), Align::Right);
        // The share of everything found: every bar starts and ends in the same place.
        let track = RECT { left: left + px(70.0), top: px(27.0), right: w - px(118.0), bottom: px(31.0) };
        canvas.round(track, 2.0 * scale, Rgba { a: 0.10, ..themed(TEXT) });
        if head.share > 0.0 && track.right > track.left {
            let full = f64::from(track.right - track.left);
            let length = (full * head.share.min(1.0)).round().max(f64::from(px(4.0))) as i32;
            canvas.round(RECT { right: track.left + length, ..track }, 2.0 * scale, themed(ACCENT));
        }
        let arrow = RECT { left: w - px(24.0), top: px(10.0), right: w - px(6.0), bottom: px(30.0) };
        let glyph = if head.open { "\u{E70E}" } else { "\u{E70D}" };
        canvas.text(glyph, arrow, &icon_font(9.0 * scale), ink(themed(TERTIARY_TEXT)), Align::Center);
        if head.open {
            canvas.fill(RECT { left, top: h - px(1.0), right: w - px(12.0), bottom: h }, themed(SEPARATOR));
        }
        if state.focused {
            canvas.outline(canvas.bounds(), 8.0 * scale, themed(ACCENT), scale.max(1.0));
        }
    })
    .on_click(action);
    tooltip(button.hwnd, &tip);
    c.place(button.hwnd, x, c.y, width, HEAD);
}

fn category_card(c: &mut Column, state: &State, index: usize, result: &CategoryResult, found: u64) {
    let width = c.width() - 2.0 * X0;
    let top = c.y;
    let category = result.category;
    let shown = result.items.len().min(LISTED);
    let ticked = result.items.iter().take(LISTED).filter(|i| i.selected).count();
    let tick: u8 = if ticked == 0 {
        0
    } else if ticked >= shown {
        2
    } else {
        1
    };
    let open = state.expanded.contains(&category);
    let head = Header {
        glyph: category_glyph(category),
        title: category_title(category).to_owned(),
        detail: items_text(result.items.len()),
        size: format_size(result.total()),
        tip: category_blurb(category).to_owned(),
        share: if found == 0 { 0.0 } else { result.total() as f64 / found as f64 },
        open,
    };
    tick_box(c, &head.title, tick, X0 + 6.0, top + 8.0, move || toggle_category(index, tick != 2));
    category_header(c, head, X0 + 32.0, width - 32.0, move || toggle_expanded(category));
    // Items that failed for want of administrator rights: a lock on this row removes them.
    let here: HashSet<std::path::PathBuf> = {
        let waiting = admin_paths(state);
        result.items.iter().map(|i| i.path.clone()).filter(|p| waiting.contains(p)).collect()
    };
    if let Some((count, run)) = shield_for(state, Some(here)) {
        shield_button(c, count, X0 + width - 62.0, top + 6.0, run);
    }
    c.y = top + HEAD + 2.0;
    if open {
        let (x, inner) = (X0 + 42.0, width - 54.0);
        let all = state.more.contains(&category);
        let listed = if all { LISTED } else { FIRST_ITEMS };
        let waiting = admin_paths(state);
        for (at, item) in result.items.iter().take(listed).enumerate() {
            let size = format_size(item.size);
            let tick = Tick { title: &item.name, on: item.selected, size: 11.5, wash: card_wash };
            c.checkbox(tick, x, inner - 70.0, move |on| toggle_item(index, at, on));
            // The size, right-aligned (digits are all one width), and a lock if it needs
            // administrator permission.
            let (right, row, scale) = (X0 + width - PAD, c.y, c.scale);
            let size_width = text_width(&size, &Font::ui(11.5 * scale)) / scale;
            c.text_at(
                &size,
                right - size_width - 2.0,
                row + 2.0,
                size_width + 4.0,
                on_card(11.5, themed(SECONDARY_TEXT)),
            );
            if waiting.contains(&item.path) {
                let mark = Surface::new(
                    c.view.hwnd,
                    move |canvas| {
                        backdrop(canvas, card_wash());
                        canvas.text(
                            "\u{E72E}",
                            canvas.bounds(),
                            &icon_font(10.0 * scale),
                            themed(WARNING),
                            Align::Center,
                        );
                    },
                    |_, _, _, _| None,
                );
                c.place(mark.hwnd, right - 84.0, row + 2.0, 16.0, 18.0);
            }
            c.y += ROW;
        }
        if result.items.len() > FIRST_ITEMS {
            let label =
                if all { "Show fewer".to_owned() } else { format!("Show all {}", result.items.len().min(LISTED)) };
            c.button(&label, x - 8.0, card_wash, move || toggle_more(category));
            c.y += 28.0;
        }
        if all && result.items.len() > LISTED {
            let rest = result.items.len() - LISTED;
            let text = format!("{rest} smaller items are not listed and are left alone.");
            let (_, height) = c.text_at(&text, x, c.y, inner, on_card(11.0, themed(SECONDARY_TEXT)));
            c.y += height + 4.0;
        }
        c.y += 4.0;
    }
    c.card(X0, top, width);
    c.y += 6.0;
}

/// What was wrong with an item, in a sentence. Windows' "access denied" is explained here
/// rather than in the shared wording, because this page offers the way out.
fn reason_line(reason: &Reason) -> String {
    if *reason == Reason::NeedsAdmin { "Needs administrator permission.".to_owned() } else { reason.text(Os::Windows) }
}

/// How the cleanup went: moved (green), needs permission (amber, with the administrator
/// button), could not be removed (red, with the reason for each). With no `finish` button
/// (the Clutter page) it is the short form: the top card has the buttons and the numbers.
fn report_view(c: &mut Column, state: &State, report: &Report, finish: Option<Act>) {
    let compact = finish.is_none();
    let wide = c.width() - 2.0 * MARGIN;
    if !compact {
        for message in &report.messages {
            note(c, message, body());
        }
        if let Some(summary) = &report.summary {
            let (_, height) =
                c.text_at(&summary.headline, MARGIN, c.y, wide, Style::new(13.0, themed(TEXT), plain()).semibold());
            c.y += height + 10.0;
        }
    }
    let Counts { moved, deleted } = report.counts;
    if moved.0 > 0 || deleted.0 > 0 {
        let mut lines = Vec::new();
        let title = if moved.0 > 0 { "Moved to the Recycle Bin" } else { "Deleted from the Recycle Bin" };
        if moved.0 > 0 {
            lines.push(format!("{} \u{b7} {}", items_text(moved.0), format_size(moved.1)));
        }
        if deleted.0 > 0 {
            let said = if moved.0 > 0 { "Also deleted for good" } else { "Deleted for good" };
            lines.push(format!("{said}: {} \u{b7} {}", items_text(deleted.0), format_size(deleted.1)));
        }
        if moved.0 > 0 && report.other_account {
            lines.push("They are in the Recycle Bin of the administrator account you used.".to_owned());
        } else if moved.0 > 0 && !compact {
            lines.push("You can put them back from the Recycle Bin.".to_owned());
        }
        status_card(c, "\u{E73E}", GOOD, title, &lines, Vec::new());
    }
    let (needs, other): (Vec<_>, Vec<_>) = report.remaining().iter().partition(|r| r.reason == Reason::NeedsAdmin);
    let list = |lines: &mut Vec<String>, rows: &[&blankr_core::cleaner::Remaining], with_reason: bool| {
        for row in rows.iter().take(5) {
            lines.push(if with_reason {
                format!("{}: {}", row.name, reason_line(&row.reason))
            } else {
                format!("\u{2022} {}", row.name)
            });
        }
        if rows.len() > 5 {
            lines.push(format!("and {} more", rows.len() - 5));
        }
    };
    if !needs.is_empty() {
        let mut lines = Vec::new();
        if report.declined {
            lines.push("You closed the Windows prompt, so nothing was changed.".to_owned());
        }
        list(&mut lines, &needs, false);
        let title = if needs.len() == 1 {
            "1 item needs permission".to_owned()
        } else {
            format!("{} items need permission", needs.len())
        };
        if compact {
            // The lock at the card's corner does it; Windows asks for the approval itself.
            let shield = shield_for(state, None);
            status_card_with(c, "\u{E72E}", WARNING, &title, &lines, Vec::new(), shield);
        } else {
            lines.push(format!(
                "Windows asks you to approve this itself. {} never sees your password or PIN.",
                blankr_ui::product().name
            ));
            let acts = vec![act_button(ADMIN_LABEL, true, || remove_as_administrator(None))];
            status_card(c, "\u{E72E}", WARNING, &title, &lines, acts);
        }
    }
    if !other.is_empty() {
        let mut lines = Vec::new();
        list(&mut lines, &other, true);
        let acts = if state.pending.retry_requests().is_empty() || compact {
            Vec::new()
        } else {
            vec![act_button("Try again", false, retry_failed)]
        };
        status_card(c, "\u{E711}", DANGER, "Could not be removed", &lines, acts);
    }
    if report.stopped {
        note(c, "Stopped before everything was done.", small());
    }
    if let Some(finish) = finish {
        c.y += 2.0;
        buttons(c, MARGIN - 8.0, vec![finish]);
    }
}
