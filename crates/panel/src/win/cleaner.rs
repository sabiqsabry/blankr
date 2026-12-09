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

mod native;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use blankr_core::cleaner::{
    Action, AppIdentity, Category, CategoryResult, Context, Failure, Found, Item, Os, Outcome, Pending, Reason,
    Request, Scan, confirm_apps, confirm_clutter, find_leftovers, format_size, review_requests, run, scan_windows,
    selected_bytes, summarize, windows_places,
};
use blankr_core::theme::{ACCENT, Rgba, SECONDARY_TEXT, TEXT, rgb};
use blankr_ui::win::windows::Win32::Foundation::HWND;
use blankr_ui::win::{every, stop_timer, themed};
use native::{ComGuard, Program, Recycler};

use super::app::App;
use super::page::{Column, ScrollPage, Style, Tick, plain};

const BIN: &str = "Recycle Bin";
const MARGIN: f64 = 14.0;
/// More than this many items in a category are not listed one by one, and are left alone.
const LISTED: usize = 80;
const ORANGE: Rgba = rgb(0xE8871E);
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

enum Step {
    Choose,
    Uninstalling,
    Searching,
    Found,
    Confirm(String, String),
    Removing,
    Report(Vec<String>),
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
    Report(Vec<String>),
}

enum Event {
    Programs(Vec<Program>),
    UninstallerEnded,
    Leftovers(Vec<Found>, blankr_core::cleaner::Skipped),
    Progress(Category),
    Scanned(Scan),
    Removed(Outcome, Vec<Request>),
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
    /// What the Recycle Bin held when it was last read.
    generation: u64,
    cancel: Arc<AtomicBool>,
    inbox: Option<Receiver<(u64, Event)>>,
    poll: Option<usize>,
    scale: f64,
}

thread_local! {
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
                pending: Pending::default(),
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
        Event::Removed(outcome, attempted) => {
            s.pending.apply(&attempted, &outcome);
            let others: Vec<Failure> =
                s.pending.failures().into_iter().filter(|f| !attempted.iter().any(|r| r.path == f.path)).collect();
            let summary = summarize(&outcome, attempted.len(), BIN, Os::Windows, "", &others);
            let mut lines = summary.lines();
            if let Some(review) = s.review.as_mut().filter(|r| matches!(r.step, Step::Removing)) {
                if review.denied {
                    lines.push("Some folders could not be read.".to_owned());
                }
                review.step = Step::Report(lines);
            } else {
                s.clutter = ClutterState::Report(lines);
            }
        }
        Event::Failed(message) => {
            if s.review.as_ref().is_some_and(|r| matches!(r.step, Step::Uninstalling)) {
                if let Some(review) = s.review.as_mut() {
                    review.step = Step::Report(vec![message]);
                }
            } else {
                s.clutter = ClutterState::Report(vec![message]);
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
            s.borrow_mut().clutter =
                ClutterState::Report(vec!["The Cleaner couldn't find your AppData folders, so it did nothing.".into()]);
        }
        return;
    };
    let (Some(local), temp) = (native::local(), native::temp()) else { return };
    if let Some(s) = shared() {
        s.borrow_mut().clutter = ClutterState::Scanning(None);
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
        let _ = sender.send((generation, Event::Removed(outcome, attempted)));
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
        let requests = state.borrow().pending.requests();
        if requests.is_empty() {
            return;
        }
        {
            let mut s = state.borrow_mut();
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
    page.build(scale, |c| fill(c, &state.borrow()));
}

// Drawing

fn body() -> Style {
    Style::new(12.0, themed(TEXT), plain())
}

fn small() -> Style {
    Style::new(11.0, themed(SECONDARY_TEXT), plain())
}

fn warning() -> Style {
    Style::new(11.0, ORANGE, plain())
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
            Some(review) => review_page(c, review, !state.pending.is_empty()),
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

fn review_page(c: &mut Column, review: &Review, can_retry: bool) {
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
        Step::Removing => note(c, "Moving to the Recycle Bin\u{2026}", small()),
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
        Step::Report(lines) => {
            for line in lines {
                note(c, line, body());
            }
            if can_retry {
                c.button("Try again", MARGIN - 8.0, plain, retry_failed);
                c.y += 30.0;
            }
            c.button("Done", MARGIN - 8.0, plain, leave_review);
            c.y += 30.0;
        }
    }
}

fn clutter_page(c: &mut Column, state: &State) {
    match &state.clutter {
        ClutterState::Idle => {
            heading(c, "Free up disk space", "");
            note(
                c,
                "Looks for temporary files that nothing has touched for 3 days, crash reports and what is in the Recycle Bin. Nothing is changed until you press Clean and confirm.",
                body(),
            );
            note(
                c,
                "This frees disk space only. It does not make your PC faster. Browser caches are left alone.",
                small(),
            );
            c.button("Scan", MARGIN - 8.0, plain, || act(start_scan));
            c.y += 32.0;
        }
        ClutterState::Scanning(category) => {
            let text = match category {
                Some(category) => format!("Reading {}\u{2026} Nothing is changed.", category.title().to_lowercase()),
                None => "Starting\u{2026}".to_owned(),
            };
            note(c, &text, body());
            c.button("Stop", MARGIN - 8.0, plain, stop_job);
            c.y += 32.0;
        }
        ClutterState::Results => results(c, state),
        ClutterState::Confirm(title, text) => {
            heading(c, title, "");
            note(c, text, body());
            let permanent_only = title.starts_with("Empty");
            let label = if permanent_only { format!("Empty the {BIN}") } else { "Clean".to_owned() };
            c.button(&label, MARGIN - 8.0, plain, || confirm_removal(false));
            c.y += 30.0;
            c.button("Cancel", MARGIN - 8.0, plain, || back_from_confirm(false));
            c.y += 30.0;
        }
        ClutterState::Removing => note(c, "Removing\u{2026}", body()),
        ClutterState::Report(lines) => {
            for line in lines {
                note(c, line, body());
            }
            if !state.pending.is_empty() {
                c.button("Try again", MARGIN - 8.0, plain, retry_failed);
                c.y += 30.0;
            }
            c.button("Scan again", MARGIN - 8.0, plain, || act(start_scan));
            c.y += 32.0;
        }
    }
}

fn results(c: &mut Column, state: &State) {
    let width = c.width() - 2.0 * MARGIN;
    let totals = state.scan.totals();
    let selected = totals.to_trash_bytes + totals.delete_bytes;
    let count = totals.to_trash_count + totals.delete_count;
    if count > 0 {
        let label = format!("Clean {}\u{2026}", format_size(selected));
        c.button(&label, MARGIN - 8.0, plain, ask_to_clean);
    }
    c.button("Scan again", MARGIN + 110.0, plain, || act(start_scan));
    c.y += 34.0;
    let mut any = false;
    for (category, result) in state.scan.categories.iter().enumerate() {
        if result.items.is_empty() {
            continue;
        }
        any = true;
        let (ticked, _) = result.selected();
        let shown = result.items.len().min(LISTED);
        let title = format!("{}  \u{b7}  {}", result.category.title(), format_size(result.total()));
        let all = ticked >= shown && result.items.iter().take(LISTED).all(|i| i.selected);
        let tick = Tick { title: &title, on: all, size: 13.0, wash: plain };
        c.checkbox(tick, MARGIN, width, move |on| toggle_category(category, on));
        c.y += 24.0;
        note(c, result.category.blurb(), small());
        for (index, item) in result.items.iter().take(LISTED).enumerate() {
            let title = format!("{}  \u{b7}  {}", item.name, format_size(item.size));
            let tick = Tick { title: &title, on: item.selected, size: 11.5, wash: plain };
            c.checkbox(tick, MARGIN + 18.0, width - 18.0, move |on| toggle_item(category, index, on));
            c.y += 22.0;
        }
        if result.items.len() > LISTED {
            let rest = result.items.len() - LISTED;
            note(c, &format!("{rest} smaller items are not listed and are left alone."), small());
        }
        c.y += 6.0;
    }
    if !any {
        note(c, "Nothing to clean right now.", body());
    }
    note(c, &format!("About {} found in all.", format_size(state.scan.found_bytes())), small());
    if state.scan.skipped_private() {
        note(c, "Some folders were skipped because Windows keeps them private.", small());
    }
}
