//! The "Cleaner" tab: an honest way to remove an app together with what it left behind,
//! and to clear out clutter the Mac collects. Nothing here scans, measures or runs while
//! the tab is hidden, and nothing is removed without a confirmation that lists it.
//!
//! The rules (what may be touched, what belongs to an app, what counts as clutter, the
//! wording of reports) live in `blankr_core::cleaner`, with their tests. This file draws
//! the tab and moves the work onto a background thread; results come back to the main
//! thread through the main dispatch queue.
//!
//! `app.rs` only calls `new`, `layout`, `on_show`, `on_hide` and `refresh_appearance`.

mod native;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use blankr_core::cleaner::{
    Access, Action, AppIdentity, Category, Class, Context, Failure, Fix, Found, Location, Os, Outcome, Pending, Reason,
    Request, Scan, Size, Skipped, Summary, confirm_apps, confirm_clutter, escalate, find_leftovers, format_size,
    mac_places, mac_system_places, measure, merge_found, review_requests, run, scan_mac, scan_mac_only, selected_bytes,
    summarize, unique_ids, waiting_text,
};
use blankr_core::tools::Id;
use blankr_ui::mac::{Backdrop, Edge, font, label, mtm, ns, rect, symbol};
use dispatch2::DispatchQueue;
use native::{AppInfo, FinderElevator, Trasher};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBezelStyle, NSButton, NSColor, NSControlSize, NSControlStateValueMixed, NSControlStateValueOff,
    NSControlStateValueOn, NSControlTextEditingDelegate, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
    NSImage, NSImageScaling, NSImageView, NSScrollView, NSSearchField, NSSearchFieldDelegate, NSSegmentSwitchTracking,
    NSSegmentedControl, NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate,
    NSTableViewSelectionHighlightStyle, NSTableViewStyle, NSTextAlignment, NSTextField, NSTextFieldDelegate, NSView,
    NSWorkspace,
};
use objc2_foundation::{NSArray, NSInteger, NSNotification, NSObject, NSObjectProtocol, NSSize, NSTimer};

use super::app::App;
use super::window::{HEIGHT, WIDTH};

/// The width of what a row draws.
const CELL: f64 = WIDTH - 56.0;
const TOP: f64 = 76.0;
const FOOTER: f64 = 46.0;
const BIN: &str = "Trash";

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

enum ReviewState {
    Loading,
    Ready,
    Confirm(String, String),
    Removing,
    Report(Report),
}

/// What the last removal did, and what is still there.
struct Report {
    summary: Summary,
    /// Everything that is still there, with its reason.
    still: Vec<Failure>,
}

impl Report {
    /// A report that is only a sentence.
    fn message(text: &str) -> Report {
        Report { summary: Summary { headline: text.to_owned(), ..Summary::default() }, still: Vec::new() }
    }
}

/// How far the user is with Full Disk Access.
#[derive(Clone, PartialEq, Eq)]
enum Stage {
    /// Not asked for: nothing has failed that needs it, or it has not been offered yet.
    Idle,
    /// System Settings was opened; waiting for the user.
    Asked,
    /// The quiet check says this program may now look into private folders.
    Granted,
    /// The user says it is on, but this program does not have it yet: it needs a restart.
    NeedsRestart,
    /// A restart would end something that is running; says what.
    Busy(String),
}

/// Buttons that rows can carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    OpenAccess,
    ShowProgram,
    Enabled,
    CheckAgain,
    Restart,
    RestartAnyway,
    NotNow,
    TryAgain,
    Password,
    ScanSkipped,
    TryWaiting,
    DismissWaiting,
}

impl Act {
    const ALL: [Act; 12] = [
        Act::OpenAccess,
        Act::ShowProgram,
        Act::Enabled,
        Act::CheckAgain,
        Act::Restart,
        Act::RestartAnyway,
        Act::NotNow,
        Act::TryAgain,
        Act::Password,
        Act::ScanSkipped,
        Act::TryWaiting,
        Act::DismissWaiting,
    ];

    fn label(self) -> &'static str {
        match self {
            Act::OpenAccess => "Open Privacy Settings",
            Act::ShowProgram => "Show in Finder",
            Act::Enabled => "I've turned it on",
            Act::CheckAgain => "Check again",
            Act::Restart => "Restart to apply",
            Act::RestartAnyway => "Restart anyway",
            Act::NotNow => "Not now",
            Act::TryAgain | Act::TryWaiting => "Try again",
            Act::Password => "Remove with password\u{2026}",
            Act::ScanSkipped => "Scan skipped folders",
            Act::DismissWaiting => "Dismiss",
        }
    }

    fn from_tag(tag: isize) -> Option<Act> {
        usize::try_from(tag).ok().and_then(|i| Act::ALL.get(i).copied())
    }

    #[cfg(feature = "test-hooks")]
    fn from_name(name: &str) -> Option<Act> {
        Act::ALL.iter().copied().find(|a| format!("{a:?}").eq_ignore_ascii_case(name))
    }
}

struct AppRow {
    info: AppInfo,
    size: Option<u64>,
}

struct Review {
    app: AppInfo,
    found: Vec<Found>,
    /// Folders that could not be read because macOS keeps them private.
    skipped: Skipped,
    /// Why the application itself can't be moved from here.
    app_note: Option<&'static str>,
    running: bool,
    state: ReviewState,
}

enum ClutterState {
    Idle,
    Scanning(Option<Category>),
    Results,
    Confirm(String, String),
    Removing,
    Report(Report),
}

struct Clutter {
    state: ClutterState,
    scan: Scan,
}

struct State {
    section: Section,
    sort: Sort,
    apps: Vec<AppRow>,
    apps_loaded: bool,
    /// Indexes into `apps`, filtered and sorted.
    shown: Vec<usize>,
    installed_ids: Vec<String>,
    review: Option<Review>,
    clutter: Clutter,
    entries: Vec<Entry>,
    /// What could not be removed and is still waiting (also saved to a file).
    pending: Pending,
    /// The "still waiting" notice from an earlier visit has not been dealt with.
    waiting: bool,
    stage: Stage,
}

enum Row {
    Head(String, String),
    /// A sentence in bold, wrapping.
    Title(String),
    /// One short line of a list.
    Line(String),
    /// An item that is still there.
    Still(usize),
    Actions(Vec<Act>),
    Group {
        cat: usize,
        title: String,
        detail: String,
        state: isize,
    },
    Note(String, bool),
    App(usize),
    Found(usize),
    Item {
        cat: usize,
        idx: usize,
    },
    Quit(String),
}

struct Entry {
    row: Row,
    height: f64,
}

/// One background job at a time per slot; a newer one makes the older one stop.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Apps = 0,
    Task = 1,
}

enum Event {
    Apps(Vec<AppInfo>, Vec<String>),
    Size(PathBuf, u64),
    Leftovers { found: Vec<Found>, skipped: Skipped, app_note: Option<&'static str>, locked_app: bool },
    MoreLeftovers { found: Vec<Found>, skipped: Skipped, dirs: Vec<PathBuf> },
    Progress(Category),
    Scanned(Scan),
    Rescanned { scan: Scan, dirs: Vec<PathBuf> },
    Removed(Outcome, Vec<Request>),
}

thread_local! {
    static INNER: RefCell<Option<Rc<Inner>>> = const { RefCell::new(None) };
}

fn inner() -> Option<Rc<Inner>> {
    INNER.with(|slot| slot.borrow().clone())
}

fn post(slot: Slot, generation: u64, event: Event) {
    DispatchQueue::main().exec_async(move || {
        if let Some(inner) = inner() {
            inner.handle(slot, generation, event);
        }
    });
}

define_class!(
    // SAFETY: NSObject allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrCleanerList"]
    struct List;

    unsafe impl NSObjectProtocol for List {}

    unsafe impl NSTableViewDataSource for List {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn rows(&self, _table: &NSTableView) -> NSInteger {
            inner().map_or(0, |i| i.state.borrow().entries.len() as NSInteger)
        }
    }

    unsafe impl NSTableViewDelegate for List {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(
            &self,
            _table: &NSTableView,
            _column: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<NSView>> {
            match inner() {
                Some(i) => i.row_view(row as usize),
                None => None,
            }
        }

        #[unsafe(method(tableView:heightOfRow:))]
        fn height_of_row(&self, _table: &NSTableView, row: NSInteger) -> f64 {
            inner().and_then(|i| i.state.borrow().entries.get(row as usize).map(|e| e.height)).unwrap_or(20.0)
        }
    }

    unsafe impl NSControlTextEditingDelegate for List {
        #[unsafe(method(controlTextDidChange:))]
        fn search_changed(&self, _notification: &NSNotification) {
            if let Some(i) = inner() {
                i.refilter();
            }
        }
    }

    unsafe impl NSTextFieldDelegate for List {}
    unsafe impl NSSearchFieldDelegate for List {}

    impl List {
        #[unsafe(method(blankrRowClicked:))]
        fn row_clicked(&self, _sender: Option<&AnyObject>) {
            if let Some(i) = inner() {
                let row = i.table.clickedRow();
                if row >= 0 {
                    i.row_clicked(row as usize);
                }
            }
        }

        #[unsafe(method(blankrToggle:))]
        fn toggle(&self, sender: &NSButton) {
            let tag = sender.tag();
            let on = sender.state() == NSControlStateValueOn;
            let mixed = sender.state() == NSControlStateValueMixed;
            if let Some(i) = inner() {
                i.toggle(tag, on, mixed);
            }
        }

        #[unsafe(method(blankrReveal:))]
        fn reveal(&self, sender: &NSButton) {
            if let Some(i) = inner() {
                i.reveal(sender.tag());
            }
        }

        #[unsafe(method(blankrSection:))]
        fn section(&self, sender: &NSSegmentedControl) {
            if let Some(i) = inner() {
                i.set_section(if sender.selectedSegment() == 1 { Section::Clutter } else { Section::Apps });
            }
        }

        #[unsafe(method(blankrSort:))]
        fn sort(&self, sender: &NSSegmentedControl) {
            if let Some(i) = inner() {
                i.state.borrow_mut().sort = if sender.selectedSegment() == 1 { Sort::Size } else { Sort::Name };
                i.refilter();
            }
        }

        #[unsafe(method(blankrPrimary:))]
        fn primary(&self, _sender: Option<&AnyObject>) {
            if let Some(i) = inner() {
                i.primary();
            }
        }

        #[unsafe(method(blankrSecondary:))]
        fn secondary(&self, _sender: Option<&AnyObject>) {
            if let Some(i) = inner() {
                i.secondary();
            }
        }

        #[unsafe(method(blankrAct:))]
        fn act(&self, sender: &NSButton) {
            if let (Some(i), Some(act)) = (inner(), Act::from_tag(sender.tag())) {
                i.act(act);
            }
        }

        #[unsafe(method(blankrBack:))]
        fn back(&self, _sender: Option<&AnyObject>) {
            if let Some(i) = inner() {
                i.leave_review();
            }
        }

        #[unsafe(method(blankrQuit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            if let Some(i) = inner() {
                i.quit_app();
            }
        }
    }
);

/// Where an app's leftovers are looked for: the user's folders, and the shared ones, which
/// are matched exactly.
fn places(home: &std::path::Path) -> Vec<(Location, PathBuf)> {
    let mut places = mac_places(home);
    places.extend(mac_system_places());
    places
}

/// The tag that tells a checkbox which item it belongs to.
fn item_tag(cat: usize, idx: usize) -> isize {
    (((cat + 1) as isize) << 40) | idx as isize
}

const GROUP_TAG: isize = 1 << 50;

pub struct CleanerView {
    pub view: Retained<Backdrop>,
    inner: Rc<Inner>,
}

struct Inner {
    /// Only test builds draw it to a picture.
    #[cfg_attr(not(feature = "test-hooks"), allow(dead_code))]
    root: Retained<Backdrop>,
    section_control: Retained<NSSegmentedControl>,
    search: Retained<NSSearchField>,
    sort_control: Retained<NSSegmentedControl>,
    back: Retained<NSButton>,
    heading: Retained<NSTextField>,
    table: Retained<NSTableView>,
    summary: Retained<NSTextField>,
    primary: Retained<NSButton>,
    secondary: Retained<NSButton>,
    list: Retained<List>,
    state: RefCell<State>,
    /// Application icons by path, kept only while the tab is on screen.
    icons: RefCell<HashMap<PathBuf, Retained<NSImage>>>,
    jobs: [RefCell<(u64, Arc<AtomicBool>)>; 2],
    reload_pending: Cell<bool>,
    quit_timer: RefCell<Option<Retained<NSTimer>>>,
}

fn button(title: &str, action: objc2::runtime::Sel, target: &List) -> Retained<NSButton> {
    // SAFETY: the target implements the action and lives as long as the button.
    let button = unsafe { NSButton::buttonWithTitle_target_action(&ns(title), Some(target), Some(action), mtm()) };
    button.setControlSize(NSControlSize::Small);
    button.setBezelStyle(NSBezelStyle::Push);
    button
}

impl CleanerView {
    pub fn new() -> CleanerView {
        let height = HEIGHT - 44.0;
        let view = Backdrop::new(None, &[]);
        view.setFrame(rect(0.0, 0.0, WIDTH, height));
        // SAFETY: plain NSObject initialization.
        let list: Retained<List> = unsafe { msg_send![List::alloc(mtm()), init] };
        // SAFETY: AppKit's weight constants.
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };

        let labels = NSArray::from_retained_slice(&[ns("Apps"), ns("Clutter")]);
        // SAFETY: the list implements the action and lives as long as the control.
        let section_control = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &labels,
                NSSegmentSwitchTracking::SelectOne,
                Some(&list),
                Some(sel!(blankrSection:)),
                mtm(),
            )
        };
        section_control.setSelectedSegment(0);
        section_control.setFrame(rect(12.0, 8.0, WIDTH - 24.0, 24.0));
        view.addSubview(&section_control);

        let search = NSSearchField::initWithFrame(NSSearchField::alloc(mtm()), rect(12.0, 42.0, 236.0, 26.0));
        search.setPlaceholderString(Some(&ns("Search apps")));
        // SAFETY: the list lives as long as the field.
        unsafe { search.setDelegate(Some(ProtocolObject::from_ref(&*list))) };
        view.addSubview(&search);

        let sort_labels = NSArray::from_retained_slice(&[ns("Name"), ns("Size")]);
        // SAFETY: the list implements the action and lives as long as the control.
        let sort_control = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &sort_labels,
                NSSegmentSwitchTracking::SelectOne,
                Some(&list),
                Some(sel!(blankrSort:)),
                mtm(),
            )
        };
        sort_control.setSelectedSegment(0);
        sort_control.setControlSize(NSControlSize::Small);
        sort_control.setFrame(rect(WIDTH - 12.0 - 104.0, 43.0, 104.0, 24.0));
        view.addSubview(&sort_control);

        let back = button("\u{2039} Apps", sel!(blankrBack:), &list);
        back.setFrame(rect(8.0, 43.0, 72.0, 24.0));
        view.addSubview(&back);
        let heading = label("", &font(13.0, semibold), &NSColor::labelColor());
        heading.setFrame(rect(88.0, 47.0, WIDTH - 100.0, 17.0));
        view.addSubview(&heading);

        let area = rect(0.0, TOP, WIDTH, height - TOP - FOOTER);
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm()), area);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        let table = NSTableView::initWithFrame(NSTableView::alloc(mtm()), rect(0.0, 0.0, WIDTH, area.size.height));
        let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm()), &ns("item"));
        column.setWidth(WIDTH - 20.0);
        table.addTableColumn(&column);
        table.setHeaderView(None);
        table.setStyle(NSTableViewStyle::Inset);
        table.setBackgroundColor(&NSColor::clearColor());
        table.setIntercellSpacing(NSSize::new(0.0, 2.0));
        table.setSelectionHighlightStyle(NSTableViewSelectionHighlightStyle::None);
        table.setRefusesFirstResponder(true);
        // SAFETY: the data source, delegate and target live as long as this view.
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(&*list)));
            table.setDelegate(Some(ProtocolObject::from_ref(&*list)));
            table.setTarget(Some(&list));
            table.setAction(Some(sel!(blankrRowClicked:)));
        }
        scroll.setDocumentView(Some(&table));
        view.addSubview(&scroll);

        let footer = Backdrop::new(None, &[Edge::Top]);
        footer.setFrame(rect(0.0, height - FOOTER, WIDTH, FOOTER));
        let summary = label("", &font(11.0, regular), &NSColor::secondaryLabelColor());
        summary.setFrame(rect(12.0, 15.0, 170.0, 16.0));
        footer.addSubview(&summary);
        let primary = button("", sel!(blankrPrimary:), &list);
        primary.setFrame(rect(WIDTH - 12.0 - 112.0, 10.0, 112.0, 26.0));
        footer.addSubview(&primary);
        let secondary = button("", sel!(blankrSecondary:), &list);
        secondary.setFrame(rect(WIDTH - 12.0 - 112.0 - 8.0 - 76.0, 10.0, 76.0, 26.0));
        footer.addSubview(&secondary);
        view.addSubview(&footer);

        // What an earlier visit left waiting, gated again before it is shown.
        let pending = native::policy().map(|p| Pending::load(&native::pending_file(), &p)).unwrap_or_default();
        let waiting = !pending.is_empty();
        let inner = Rc::new(Inner {
            root: view.clone(),
            section_control,
            search,
            sort_control,
            back,
            heading,
            table,
            summary,
            primary,
            secondary,
            list,
            state: RefCell::new(State {
                section: Section::Apps,
                sort: Sort::Name,
                apps: Vec::new(),
                apps_loaded: false,
                shown: Vec::new(),
                installed_ids: Vec::new(),
                review: None,
                clutter: Clutter { state: ClutterState::Idle, scan: Scan::default() },
                entries: Vec::new(),
                pending,
                waiting,
                stage: Stage::Idle,
            }),
            icons: RefCell::new(HashMap::new()),
            jobs: [RefCell::new((0, Arc::default())), RefCell::new((0, Arc::default()))],
            reload_pending: Cell::new(false),
            quit_timer: RefCell::new(None),
        });
        INNER.with(|slot| *slot.borrow_mut() = Some(inner.clone()));
        inner.render();
        CleanerView { view, inner }
    }

    #[allow(dead_code)]
    pub fn layout(&self, frame: objc2_foundation::NSRect) {
        self.view.setFrame(frame);
    }

    /// The tab came into view: read the apps again (a short list of folders), and check
    /// whether an app that had to be quit is still open.
    pub fn on_show(&self, _app: &App) {
        let i = &self.inner;
        i.icons.borrow_mut().clear();
        if i.state.borrow().section == Section::Apps && i.state.borrow().review.is_none() {
            i.load_apps();
        }
        i.update_running();
        i.recheck_access();
        i.render();
        #[cfg(feature = "test-hooks")]
        test_script();
    }

    /// The panel got the keyboard back, perhaps from System Settings: look again, quietly,
    /// whether Full Disk Access has been switched on.
    pub fn on_focus(&self) {
        if self.inner.recheck_access() {
            self.inner.render();
        }
    }

    /// Nothing may run while the tab is hidden: scans and reads stop, timers are removed.
    /// A removal already under way is left to finish, as stopping halfway helps nobody.
    pub fn on_hide(&self) {
        let i = &self.inner;
        i.cancel(Slot::Apps);
        let busy_removing = {
            let state = i.state.borrow();
            matches!(state.clutter.state, ClutterState::Removing)
                || state.review.as_ref().is_some_and(|r| matches!(r.state, ReviewState::Removing))
        };
        if !busy_removing {
            i.cancel(Slot::Task);
            let mut state = i.state.borrow_mut();
            if matches!(state.clutter.state, ClutterState::Scanning(_)) {
                state.clutter.state = ClutterState::Idle;
            }
            if state.review.as_ref().is_some_and(|r| matches!(r.state, ReviewState::Loading)) {
                state.review = None;
            }
        }
        i.stop_quit_timer();
        i.icons.borrow_mut().clear();
    }

    pub fn refresh_appearance(&self) {
        self.inner.reload();
    }
}

impl Inner {
    // Jobs

    /// Starts a new job in the slot, stopping the one before it.
    fn start(&self, slot: Slot) -> (u64, Arc<AtomicBool>) {
        let mut job = self.jobs[slot as usize].borrow_mut();
        job.1.store(true, Ordering::Relaxed);
        *job = (job.0 + 1, Arc::new(AtomicBool::new(false)));
        (job.0, job.1.clone())
    }

    fn cancel(&self, slot: Slot) {
        let mut job = self.jobs[slot as usize].borrow_mut();
        job.1.store(true, Ordering::Relaxed);
        job.0 += 1;
    }

    fn handle(&self, slot: Slot, generation: u64, event: Event) {
        if self.jobs[slot as usize].borrow().0 != generation {
            return;
        }
        match event {
            Event::Apps(apps, ids) => {
                {
                    let mut state = self.state.borrow_mut();
                    let known: HashMap<PathBuf, u64> =
                        state.apps.iter().filter_map(|a| Some((a.info.path.clone(), a.size?))).collect();
                    state.apps =
                        apps.into_iter().map(|info| AppRow { size: known.get(&info.path).copied(), info }).collect();
                    state.apps_loaded = true;
                    state.installed_ids = ids;
                }
                self.refilter();
            }
            Event::Size(path, bytes) => {
                if let Some(row) = self.state.borrow_mut().apps.iter_mut().find(|a| a.info.path == path) {
                    row.size = Some(bytes);
                }
                self.reload_soon();
            }
            Event::Leftovers { found, skipped, app_note, locked_app } => {
                {
                    let mut state = self.state.borrow_mut();
                    let Some(review) = state.review.as_mut() else { return };
                    review.found = found;
                    review.skipped = skipped;
                    review.app_note = app_note;
                    if app_note.is_some()
                        && let Some(first) = review.found.first_mut()
                    {
                        first.selected = false;
                    }
                    if locked_app && let Some(first) = review.found.first_mut() {
                        first.locked = true;
                    }
                    review.state = ReviewState::Ready;
                }
                self.render();
            }
            Event::MoreLeftovers { found, skipped, dirs } => {
                {
                    let mut state = self.state.borrow_mut();
                    let Some(review) = state.review.as_mut() else { return };
                    merge_found(&mut review.found, found);
                    review.skipped.update(&dirs, skipped);
                    review.state = ReviewState::Ready;
                }
                self.render();
            }
            Event::Progress(category) => {
                self.state.borrow_mut().clutter.state = ClutterState::Scanning(Some(category));
                self.render_chrome();
            }
            Event::Scanned(scan) => {
                {
                    let mut state = self.state.borrow_mut();
                    state.clutter.scan = scan;
                    state.clutter.state = ClutterState::Results;
                }
                self.render();
            }
            Event::Rescanned { scan, dirs } => {
                {
                    let mut state = self.state.borrow_mut();
                    state.clutter.scan.merge(scan, &dirs);
                    state.clutter.state = ClutterState::Results;
                }
                self.render();
            }
            Event::Removed(outcome, attempted) => {
                {
                    let mut state = self.state.borrow_mut();
                    state.pending.apply(&attempted, &outcome);
                    if let Err(e) = state.pending.save(&native::pending_file()) {
                        eprintln!("saving the list of waiting items failed: {e}");
                    }
                    // Still waiting from before, and not part of this try.
                    let others: Vec<Failure> = state
                        .pending
                        .failures()
                        .into_iter()
                        .filter(|f| !attempted.iter().any(|r| r.path == f.path))
                        .collect();
                    let mut summary =
                        summarize(&outcome, attempted.len(), BIN, Os::Mac, native::program_name(), &others);
                    let mut still = outcome.failed.clone();
                    still.extend(others);
                    // Access that was thought to be on but did not help needs the restart.
                    if state.stage == Stage::Granted && still.iter().any(|f| f.reason == Reason::Privacy) {
                        state.stage = Stage::NeedsRestart;
                    }
                    let reviewing = state.review.as_ref().is_some_and(|r| matches!(r.state, ReviewState::Removing));
                    if reviewing {
                        let gone = state.review.as_ref().map(|r| r.app.path.clone());
                        if let Some(path) =
                            gone.filter(|p| outcome.done.iter().any(|d| &d.path == p) || outcome.gone.contains(p))
                        {
                            state.apps.retain(|a| a.info.path != path);
                        }
                        if let Some(review) = state.review.as_mut() {
                            summary.notes.extend(review.skipped.text("macOS"));
                            review.state = ReviewState::Report(Report { summary, still });
                        }
                    } else {
                        state.clutter.state = ClutterState::Report(Report { summary, still });
                    }
                    state.waiting = false;
                }
                self.render();
            }
        }
    }

    // Apps

    fn load_apps(&self) {
        let (generation, cancel) = self.start(Slot::Apps);
        let sizes: HashMap<PathBuf, u64> = {
            let state = self.state.borrow();
            state.apps.iter().filter_map(|a| Some((a.info.path.clone(), a.size?))).collect()
        };
        let home = native::home();
        std::thread::spawn(move || {
            let (apps, ids) = native::list_apps(&home, &cancel);
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let paths: Vec<PathBuf> = apps.iter().map(|a| a.path.clone()).filter(|p| !sizes.contains_key(p)).collect();
            post(Slot::Apps, generation, Event::Apps(apps, ids));
            for path in paths {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let size: Size = measure(&path, &cancel);
                post(Slot::Apps, generation, Event::Size(path, size.bytes));
            }
        });
    }

    fn refilter(&self) {
        let query = self.search.stringValue().to_string().to_lowercase();
        {
            let mut state = self.state.borrow_mut();
            let mut shown: Vec<usize> = (0..state.apps.len())
                .filter(|&i| query.is_empty() || state.apps[i].info.name.to_lowercase().contains(query.trim()))
                .collect();
            let by_size = state.sort == Sort::Size;
            shown.sort_by(|&a, &b| {
                let (a, b) = (&state.apps[a], &state.apps[b]);
                let by_name = a.info.name.to_lowercase().cmp(&b.info.name.to_lowercase());
                if by_size { b.size.unwrap_or(0).cmp(&a.size.unwrap_or(0)).then(by_name) } else { by_name }
            });
            state.shown = shown;
        }
        self.render();
    }

    fn open_review(&self, app_index: usize) {
        let (app, size, others) = {
            let state = self.state.borrow();
            let Some(row) = state.apps.get(app_index) else { return };
            (row.info.clone(), row.size, state.installed_ids.clone())
        };
        let Some(policy) = native::policy() else { return };
        let running = native::running_copy(&app).is_some();
        self.state.borrow_mut().review = Some(Review {
            app: app.clone(),
            found: Vec::new(),
            skipped: Skipped::default(),
            app_note: None,
            running,
            state: ReviewState::Loading,
        });
        self.render();
        let (generation, cancel) = self.start(Slot::Task);
        let home = native::home();
        std::thread::spawn(move || {
            let identity: AppIdentity = app.identity(&others);
            let (mut found, skipped) = find_leftovers(&policy, &places(&home), &identity, &cancel);
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let bytes = size.unwrap_or_else(|| measure(&app.path, &cancel).bytes);
            found.insert(0, Found::app(app.path.clone(), bytes));
            // An app that belongs to somebody else is removed with the password, not skipped.
            let refusal = policy.authorize(&app.path, Action::Trash).err();
            let locked_app = refusal == Some(blankr_core::cleaner::Refusal::NotYours);
            let app_note = refusal.filter(|_| !locked_app).map(|r| r.text());
            post(Slot::Task, generation, Event::Leftovers { found, skipped, app_note, locked_app });
        });
        self.start_quit_timer_if_running();
    }

    fn leave_review(&self) {
        self.cancel(Slot::Task);
        self.stop_quit_timer();
        self.state.borrow_mut().review = None;
        self.load_apps();
        self.render();
    }

    /// Asks the app to quit, the normal way, then watches for it to be gone.
    fn quit_app(&self) {
        let app = self.state.borrow().review.as_ref().map(|r| r.app.clone());
        if let Some(open) = app.as_ref().and_then(native::running_copy) {
            open.terminate();
        }
        self.start_quit_timer_if_running();
    }

    fn start_quit_timer_if_running(&self) {
        self.stop_quit_timer();
        let running = self.state.borrow().review.as_ref().is_some_and(|r| r.running);
        if !running {
            return;
        }
        let ticks = Cell::new(0);
        let timer = blankr_ui::mac::timer(0.8, true, move || {
            ticks.set(ticks.get() + 1);
            if let Some(i) = inner() {
                i.update_running();
                // Stops by itself once the app has quit, or after a while.
                let waiting = i.state.borrow().review.as_ref().is_some_and(|r| r.running);
                if !waiting || ticks.get() > 40 {
                    i.stop_quit_timer();
                }
            }
        });
        *self.quit_timer.borrow_mut() = Some(timer);
    }

    fn stop_quit_timer(&self) {
        if let Some(timer) = self.quit_timer.borrow_mut().take() {
            timer.invalidate();
        }
    }

    fn update_running(&self) {
        let changed = {
            let mut state = self.state.borrow_mut();
            let Some(review) = state.review.as_mut() else { return };
            let now = native::running_copy(&review.app).is_some();
            review.running != std::mem::replace(&mut review.running, now)
        };
        if changed {
            self.render();
        }
    }

    // Clutter

    fn start_scan(&self) {
        let (Some(policy), true) = (native::policy(), true) else {
            self.state.borrow_mut().clutter.state =
                ClutterState::Report(Report::message("The Cleaner couldn't find your home folder, so it did nothing."));
            self.render();
            return;
        };
        self.state.borrow_mut().clutter.state = ClutterState::Scanning(None);
        self.render();
        let (generation, cancel) = self.start(Slot::Task);
        let running = native::running_summary();
        let (home, temp) = (native::home(), native::user_temp());
        std::thread::spawn(move || {
            let (_, ids) = native::list_apps(&home, &cancel);
            let mut installed = ids;
            installed.extend(running.iter().filter_map(|r| r.bundle_id.clone()));
            let installed = unique_ids(installed);
            let ctx = Context { now: std::time::SystemTime::now(), running: &running, installed_ids: &installed };
            let scan = scan_mac(&policy, &home, temp.as_deref(), &ctx, &cancel, &mut |category| {
                post(Slot::Task, generation, Event::Progress(category));
            });
            if !cancel.load(Ordering::Relaxed) {
                post(Slot::Task, generation, Event::Scanned(scan));
            }
        });
    }

    /// Removes what is ticked, off the main thread, checking every item again first. The
    /// paths in `announced` were said, in the confirmation, to need the password: if they
    /// fail for that, the system is asked once for the whole batch.
    fn start_removal(&self, requests: Vec<Request>, announced: Vec<PathBuf>) {
        let Some(policy) = native::policy() else { return };
        let (generation, cancel) = self.start(Slot::Task);
        std::thread::spawn(move || {
            let mut outcome = run(&policy, &requests, &Trasher::new(), &cancel);
            if !announced.is_empty() {
                outcome = escalate(&policy, outcome, &FinderElevator, &cancel, &|p| announced.iter().any(|a| a == p));
            }
            post(Slot::Task, generation, Event::Removed(outcome, requests));
        });
    }

    /// After the user pressed "Remove with password": the waiting items that need it, one batch.
    fn start_password(&self) {
        let Some(policy) = native::policy() else { return };
        let failed: Vec<Failure> = {
            let state = self.state.borrow();
            let wanted = state.pending.requests_for(Fix::Password, Os::Mac);
            state.pending.failures().into_iter().filter(|f| wanted.iter().any(|r| r.path == f.path)).collect()
        };
        if failed.is_empty() {
            return;
        }
        let attempted: Vec<Request> =
            failed.iter().map(|f| Request { path: f.path.clone(), size: f.size, action: f.action }).collect();
        self.begin_job();
        let (generation, cancel) = self.start(Slot::Task);
        std::thread::spawn(move || {
            let outcome =
                escalate(&policy, Outcome { failed, ..Outcome::default() }, &FinderElevator, &cancel, &|_| true);
            post(Slot::Task, generation, Event::Removed(outcome, attempted));
        });
    }

    /// Tries again with only what is waiting (or only what the button was for).
    fn start_retry(&self) {
        let requests = self.state.borrow().pending.requests();
        if requests.is_empty() {
            return;
        }
        self.begin_job();
        self.start_removal(requests, Vec::new());
    }

    /// Shows "Removing..." wherever the last report was.
    fn begin_job(&self) {
        let mut state = self.state.borrow_mut();
        let in_review = state.section == Section::Apps && state.review.is_some();
        if in_review {
            if let Some(review) = state.review.as_mut() {
                review.state = ReviewState::Removing;
            }
        } else {
            state.section = Section::Clutter;
            state.clutter.state = ClutterState::Removing;
        }
    }

    /// Reads again only the folders that were skipped, and merges what is found.
    fn scan_skipped(&self) {
        let Some(policy) = native::policy() else { return };
        let (reviewing, dirs, app) = {
            let state = self.state.borrow();
            let reviewing = state.section == Section::Apps && state.review.is_some();
            let dirs = match (&state.review, reviewing) {
                (Some(r), true) => r.skipped.dirs.clone(),
                _ => state.clutter.scan.skipped.dirs.clone(),
            };
            (reviewing, dirs, state.review.as_ref().map(|r| (r.app.clone(), state.installed_ids.clone())))
        };
        if dirs.is_empty() {
            return;
        }
        let (home, temp) = (native::home(), native::user_temp());
        let (generation, cancel) = self.start(Slot::Task);
        if reviewing {
            let Some((app, others)) = app else { return };
            if let Some(review) = self.state.borrow_mut().review.as_mut() {
                review.state = ReviewState::Loading;
            }
            std::thread::spawn(move || {
                let identity = app.identity(&others);
                let again: Vec<(Location, PathBuf)> =
                    places(&home).into_iter().filter(|(_, d)| dirs.contains(d)).collect();
                let (found, skipped) = find_leftovers(&policy, &again, &identity, &cancel);
                if !cancel.load(Ordering::Relaxed) {
                    post(Slot::Task, generation, Event::MoreLeftovers { found, skipped, dirs });
                }
            });
        } else {
            self.state.borrow_mut().clutter.state = ClutterState::Scanning(None);
            let running = native::running_summary();
            std::thread::spawn(move || {
                let (_, ids) = native::list_apps(&home, &cancel);
                let mut installed = ids;
                installed.extend(running.iter().filter_map(|r| r.bundle_id.clone()));
                let installed = unique_ids(installed);
                let ctx = Context { now: std::time::SystemTime::now(), running: &running, installed_ids: &installed };
                let scan = scan_mac_only(&policy, &home, temp.as_deref(), &ctx, &cancel, &mut |_| {}, &dirs);
                if !cancel.load(Ordering::Relaxed) {
                    post(Slot::Task, generation, Event::Rescanned { scan, dirs });
                }
            });
        }
        self.render();
    }

    // Permission help

    /// Looks again, quietly, while the user is being guided. True if something changed.
    fn recheck_access(&self) -> bool {
        let stage = self.state.borrow().stage.clone();
        if !matches!(stage, Stage::Asked | Stage::NeedsRestart) {
            return false;
        }
        if native::disk_access() == Access::Granted {
            self.state.borrow_mut().stage = Stage::Granted;
            return true;
        }
        false
    }

    fn act(&self, act: Act) {
        match act {
            Act::OpenAccess => {
                native::open_full_disk_access();
                self.state.borrow_mut().stage = Stage::Asked;
            }
            Act::ShowProgram => native::reveal_program(),
            Act::Enabled | Act::CheckAgain => {
                // If it still says no, the change waits for a restart.
                let stage = if native::disk_access() == Access::Denied { Stage::NeedsRestart } else { Stage::Granted };
                self.state.borrow_mut().stage = stage;
            }
            Act::Restart => return self.restart(false),
            Act::RestartAnyway => return self.restart(true),
            Act::NotNow => self.state.borrow_mut().stage = Stage::NeedsRestart,
            Act::TryAgain | Act::TryWaiting => return self.start_retry_and_draw(),
            Act::Password => return self.start_password_and_draw(),
            Act::ScanSkipped => return self.scan_skipped(),
            Act::DismissWaiting => {
                let mut state = self.state.borrow_mut();
                state.pending.clear();
                state.waiting = false;
                if let Err(e) = state.pending.save(&native::pending_file()) {
                    eprintln!("saving the list of waiting items failed: {e}");
                }
            }
        }
        self.render();
    }

    fn start_retry_and_draw(&self) {
        self.start_retry();
        self.render();
    }

    fn start_password_and_draw(&self) {
        self.start_password();
        self.render();
    }

    /// Starts this program again so macOS applies Full Disk Access to it. A recording, Keep
    /// Awake or Cleaning Mode that is running is said out loud first, and the user may wait.
    fn restart(&self, anyway: bool) {
        let running = super::with(|app| {
            let mut running = Vec::new();
            if app.capture().busy() {
                running.push("the recording");
            }
            if app.tool_on(Id::KeepAwake) {
                running.push("Keep Awake");
            }
            if app.tool_on(Id::Cleaning) {
                running.push("Cleaning Mode");
            }
            running
        })
        .unwrap_or_default();
        if !running.is_empty() && !anyway {
            let text = format!(
                "Restarting would end {}. Finish that first, or restart anyway. What is still waiting here is kept.",
                running.join(" and ")
            );
            self.state.borrow_mut().stage = Stage::Busy(text);
            self.render();
            return;
        }
        // What is waiting was saved when it failed, so the restart loses nothing.
        if native::relaunch() {
            super::with(|app| app.quit());
        } else {
            self.state.borrow_mut().stage = Stage::NeedsRestart;
            self.render();
        }
    }

    // Buttons

    fn set_section(&self, section: Section) {
        self.state.borrow_mut().section = section;
        if section == Section::Apps && self.state.borrow().review.is_none() {
            self.load_apps();
        }
        self.render();
    }

    fn primary(&self) {
        enum Next {
            Confirm,
            Remove(Vec<Request>, Vec<PathBuf>),
            Scan,
            Done,
            Nothing,
        }
        let next = {
            let mut state = self.state.borrow_mut();
            if state.section == Section::Apps {
                let Some(review) = state.review.as_mut() else { return };
                match &review.state {
                    ReviewState::Ready if !review.running => {
                        review.state = ReviewState::Confirm(String::new(), String::new());
                        Next::Confirm
                    }
                    ReviewState::Confirm(..) => {
                        let announced = review.found.iter().filter(|f| f.selected && f.locked).map(|f| f.path.clone());
                        Next::Remove(review_requests(&review.found), announced.collect())
                    }
                    ReviewState::Report(_) => Next::Done,
                    _ => Next::Nothing,
                }
            } else {
                match &state.clutter.state {
                    ClutterState::Idle => Next::Scan,
                    ClutterState::Results => Next::Confirm,
                    ClutterState::Confirm(..) => Next::Remove(state.clutter.scan.requests(), Vec::new()),
                    ClutterState::Report(_) => Next::Scan,
                    _ => Next::Nothing,
                }
            }
        };
        match next {
            Next::Nothing => {}
            Next::Scan => self.start_scan(),
            Next::Done => self.leave_review(),
            Next::Confirm => {
                let mut state = self.state.borrow_mut();
                if state.section == Section::Apps {
                    let text = state.review.as_ref().map(|r| confirm_apps(&r.found, BIN)).unwrap_or_default();
                    if let Some(review) = state.review.as_mut() {
                        review.state = ReviewState::Confirm(text.0, text.1);
                    }
                } else {
                    let text = confirm_clutter(&state.clutter.scan, BIN);
                    state.clutter.state = ClutterState::Confirm(text.0, text.1);
                }
                drop(state);
                self.render();
            }
            Next::Remove(requests, announced) => {
                // An app that is still open must be quit first, however it got here.
                let open = {
                    let mut state = self.state.borrow_mut();
                    if state.section == Section::Apps {
                        let Some(review) = state.review.as_mut() else { return };
                        review.running = native::running_copy(&review.app).is_some();
                        review.state = if review.running { ReviewState::Ready } else { ReviewState::Removing };
                        review.running
                    } else {
                        state.clutter.state = ClutterState::Removing;
                        false
                    }
                };
                if open {
                    self.start_quit_timer_if_running();
                } else {
                    self.start_removal(requests, announced);
                }
                self.render();
            }
        }
    }

    fn secondary(&self) {
        let mut rescan = false;
        {
            let mut state = self.state.borrow_mut();
            if state.section == Section::Apps {
                if let Some(review) = state.review.as_mut() {
                    match review.state {
                        ReviewState::Confirm(..) => review.state = ReviewState::Ready,
                        ReviewState::Removing => {
                            self.jobs[Slot::Task as usize].borrow().1.store(true, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                }
            } else {
                match state.clutter.state {
                    ClutterState::Confirm(..) => state.clutter.state = ClutterState::Results,
                    ClutterState::Scanning(_) => {
                        drop(state);
                        self.cancel(Slot::Task);
                        self.state.borrow_mut().clutter.state = ClutterState::Idle;
                        self.render();
                        return;
                    }
                    ClutterState::Removing => {
                        self.jobs[Slot::Task as usize].borrow().1.store(true, Ordering::Relaxed);
                    }
                    ClutterState::Results => rescan = true,
                    _ => {}
                }
            }
        }
        if rescan {
            self.start_scan();
        } else {
            self.render();
        }
    }

    fn row_clicked(&self, row: usize) {
        let app = match self.state.borrow().entries.get(row).map(|e| &e.row) {
            Some(Row::App(i)) => Some(*i),
            _ => None,
        };
        if let Some(index) = app {
            self.open_review(index);
        }
    }

    fn reveal(&self, tag: isize) {
        let state = self.state.borrow();
        let path = if tag >= 1 << 40 {
            let (cat, idx) = (((tag >> 40) - 1) as usize, (tag & ((1 << 40) - 1)) as usize);
            state.clutter.scan.categories.get(cat).and_then(|c| c.items.get(idx)).map(|i| i.path.clone())
        } else {
            state.review.as_ref().and_then(|r| r.found.get(tag as usize)).map(|f| f.path.clone())
        };
        if let Some(path) = path {
            native::reveal(&path);
        }
    }

    fn toggle(&self, tag: isize, on: bool, mixed: bool) {
        {
            let mut state = self.state.borrow_mut();
            if tag >= GROUP_TAG {
                let cat = (tag - GROUP_TAG) as usize;
                if let Some(result) = state.clutter.scan.categories.get_mut(cat) {
                    // A mixed box that was just clicked becomes all ticked.
                    let all = on || mixed;
                    result.items.iter_mut().for_each(|i| i.selected = all);
                }
            } else if tag >= 1 << 40 {
                let (cat, idx) = (((tag >> 40) - 1) as usize, (tag & ((1 << 40) - 1)) as usize);
                if let Some(item) = state.clutter.scan.categories.get_mut(cat).and_then(|c| c.items.get_mut(idx)) {
                    item.selected = on;
                }
            } else if let Some(found) = state.review.as_mut().and_then(|r| r.found.get_mut(tag as usize)) {
                found.selected = on;
            }
        }
        self.render();
    }

    // Drawing

    /// Rebuilds the rows and the controls around them.
    fn render(&self) {
        self.render_chrome();
        self.reload();
    }

    fn reload(&self) {
        let entries = self.entries();
        self.state.borrow_mut().entries = entries;
        self.table.reloadData();
    }

    /// Redraws the list a moment from now, however many sizes arrive in between.
    fn reload_soon(&self) {
        if self.reload_pending.replace(true) {
            return;
        }
        blankr_ui::mac::after(0.3, || {
            if let Some(i) = inner() {
                i.reload_pending.set(false);
                i.reload();
            }
        });
    }

    fn render_chrome(&self) {
        let state = self.state.borrow();
        let apps = state.section == Section::Apps;
        let reviewing = apps && state.review.is_some();
        self.section_control.setSelectedSegment(if apps { 0 } else { 1 });
        self.search.setHidden(!apps || reviewing);
        self.sort_control.setHidden(!apps || reviewing);
        self.back.setHidden(!reviewing);
        self.heading.setHidden(!reviewing);
        let (mut summary, mut primary, mut secondary) = (String::new(), None::<(String, bool)>, None::<&str>);
        if apps {
            match &state.review {
                None => {
                    summary = match state.apps.len() {
                        0 if state.apps_loaded => "No apps found".to_owned(),
                        0 => "Looking for apps\u{2026}".to_owned(),
                        1 => "1 app".to_owned(),
                        n => format!("{n} apps"),
                    };
                }
                Some(review) => {
                    self.heading.setStringValue(&ns(&review.app.name));
                    match &review.state {
                        ReviewState::Loading => summary = "Looking for leftovers\u{2026}".to_owned(),
                        ReviewState::Ready => {
                            let bytes = selected_bytes(&review.found);
                            summary = format!("Recoverable: {}", format_size(bytes));
                            let ready = !review.running && review.found.iter().any(|f| f.selected);
                            primary = Some(("Move to Trash\u{2026}".to_owned(), ready));
                        }
                        ReviewState::Confirm(..) => {
                            primary = Some(("Move to Trash".to_owned(), true));
                            secondary = Some("Cancel");
                        }
                        ReviewState::Removing => {
                            summary = "Working\u{2026}".to_owned();
                            secondary = Some("Stop");
                        }
                        ReviewState::Report(_) => primary = Some(("Done".to_owned(), true)),
                    }
                }
            }
        } else {
            match &state.clutter.state {
                ClutterState::Idle => primary = Some(("Scan".to_owned(), true)),
                ClutterState::Scanning(category) => {
                    summary = match category {
                        Some(c) => format!("Reading {}\u{2026}", c.title().to_lowercase()),
                        None => "Starting\u{2026}".to_owned(),
                    };
                    secondary = Some("Stop");
                }
                ClutterState::Results => {
                    let totals = state.clutter.scan.totals();
                    let bytes = totals.to_trash_bytes + totals.delete_bytes;
                    summary = format!("Selected: {}", format_size(bytes));
                    primary = Some(("Clean\u{2026}".to_owned(), totals.to_trash_count + totals.delete_count > 0));
                    secondary = Some("Scan again");
                }
                ClutterState::Confirm(title, _) => {
                    let permanent_only = title.starts_with("Empty");
                    primary = Some((if permanent_only { "Empty Trash" } else { "Clean" }.to_owned(), true));
                    secondary = Some("Cancel");
                }
                ClutterState::Removing => {
                    summary = "Working\u{2026}".to_owned();
                    secondary = Some("Stop");
                }
                ClutterState::Report(_) => primary = Some(("Scan again".to_owned(), true)),
            }
        }
        self.summary.setStringValue(&ns(&summary));
        self.primary.setHidden(primary.is_none());
        if let Some((title, enabled)) = &primary {
            self.primary.setTitle(&ns(title));
            self.primary.setEnabled(*enabled);
            self.primary.setHasDestructiveAction(
                title.starts_with("Move") && !title.contains('\u{2026}') || title == "Empty Trash",
            );
        }
        self.secondary.setHidden(secondary.is_none());
        if let Some(title) = secondary {
            self.secondary.setTitle(&ns(title));
        }
    }

    fn entries(&self) -> Vec<Entry> {
        let state = self.state.borrow();
        let mut out: Vec<Row> = Vec::new();
        let note = |text: &str| Row::Note(text.to_owned(), false);
        let warn = |text: &str| Row::Note(text.to_owned(), true);
        if state.section == Section::Apps {
            match &state.review {
                None => {
                    self.waiting_rows(&state, &mut out);
                    if state.shown.is_empty() {
                        out.push(note(if state.apps_loaded {
                            "No matching apps in Applications. Apple's own apps are never listed."
                        } else {
                            "Looking for apps\u{2026}"
                        }));
                    }
                    out.extend(state.shown.iter().map(|&i| Row::App(i)));
                }
                Some(review) => self.review_rows(&state, review, &mut out),
            }
        } else {
            self.clutter_rows(&state, &mut out);
        }
        let _ = warn;
        let _ = &state;
        out.into_iter().map(|row| Entry { height: self.height_of(&row), row }).collect()
    }

    fn review_rows(&self, state: &State, review: &Review, out: &mut Vec<Row>) {
        match &review.state {
            ReviewState::Loading => out.push(Row::Note("Looking for leftovers\u{2026}".to_owned(), false)),
            ReviewState::Confirm(title, text) => {
                out.push(Row::Head(title.clone(), String::new()));
                out.push(Row::Note(text.clone(), false));
            }
            ReviewState::Removing => out.push(Row::Note("Moving to the Trash\u{2026}".to_owned(), false)),
            ReviewState::Report(report) => self.report_rows(state, report, out),
            ReviewState::Ready => {
                if review.running {
                    out.push(Row::Quit(format!("{} is open. Quit it before removing it.", review.app.name)));
                }
                if review.app.from_store {
                    out.push(Row::Note("From the Mac App Store.".to_owned(), false));
                }
                let mut last: Option<Class> = None;
                for (i, found) in review.found.iter().enumerate() {
                    if last != Some(found.class) {
                        last = Some(found.class);
                        match found.class {
                            Class::App => out.push(Row::Head("Application".to_owned(), String::new())),
                            Class::Safe => {
                                out.push(Row::Head("Safe to remove".to_owned(), String::new()));
                                out.push(Row::Note(
                                    "Caches, logs and saved window state. Ticked for you.".to_owned(),
                                    false,
                                ));
                            }
                            Class::Background => {
                                out.push(Row::Head("Background services".to_owned(), String::new()));
                                out.push(Row::Note(
                                    "These keep running for every user of this Mac. Not ticked: remove them only if the app is gone for good. They stop working at the next restart."
                                        .to_owned(),
                                    true,
                                ));
                            }
                            Class::MayHoldData => {
                                out.push(Row::Head("May contain your data".to_owned(), String::new()));
                                out.push(Row::Note(
                                    "These could hold your documents, accounts or settings. Not ticked: look before you tick."
                                        .to_owned(),
                                    true,
                                ));
                            }
                        }
                    }
                    out.push(Row::Found(i));
                    if i == 0
                        && found.class == Class::App
                        && let Some(why) = review.app_note
                    {
                        out.push(Row::Note(format!("{why} Drag the app to the Trash in Finder instead."), true));
                    }
                }
                if review.found.iter().any(|f| f.locked && f.selected) {
                    out.push(Row::Note(
                        "Items with a lock belong to another user or the administrator. Your password is asked once, by macOS, after you confirm."
                            .to_owned(),
                        false,
                    ));
                }
                if review.found.len() == 1 && review.app_note.is_none() {
                    out.push(Row::Note("No leftover files were found.".to_owned(), false));
                }
                if let Some(text) = review.skipped.text("macOS") {
                    out.push(Row::Note(text, false));
                    let why = format!(
                        "Full Disk Access lets {} read these folders. It is only needed for them.",
                        native::program_name()
                    );
                    self.access_rows(state, &why, Act::ScanSkipped, out);
                }
            }
        }
    }

    fn clutter_rows(&self, state: &State, out: &mut Vec<Row>) {
        let clutter = &state.clutter;
        match &clutter.state {
            ClutterState::Idle => {
                self.waiting_rows(state, out);
                out.push(Row::Head("Free up disk space".to_owned(), String::new()));
                out.push(Row::Note(
                    "Looks for app caches, temporary files, old logs, crash reports, what is in the Trash and leftovers of apps you removed. Nothing is changed until you press Clean and confirm.".to_owned(),
                    false,
                ));
                out.push(Row::Note("This frees disk space only. It does not make your Mac faster.".to_owned(), false));
            }
            ClutterState::Scanning(_) => out.push(Row::Note("Reading folders. Nothing is changed.".to_owned(), false)),
            ClutterState::Removing => out.push(Row::Note("Removing\u{2026}".to_owned(), false)),
            ClutterState::Confirm(title, text) => {
                out.push(Row::Head(title.clone(), String::new()));
                out.push(Row::Note(text.clone(), false));
            }
            ClutterState::Report(report) => self.report_rows(state, report, out),
            ClutterState::Results => {
                let scan = &clutter.scan;
                let mut any = false;
                for (cat, result) in scan.categories.iter().enumerate() {
                    if result.items.is_empty() {
                        continue;
                    }
                    any = true;
                    let (count, _) = result.selected();
                    let state = if count == 0 {
                        NSControlStateValueOff
                    } else if count == result.items.len() {
                        NSControlStateValueOn
                    } else {
                        NSControlStateValueMixed
                    };
                    out.push(Row::Group {
                        cat,
                        title: result.category.title().to_owned(),
                        detail: format_size(result.total()),
                        state,
                    });
                    out.push(Row::Note(result.category.blurb().to_owned(), false));
                    out.extend((0..result.items.len()).map(|idx| Row::Item { cat, idx }));
                }
                if !any {
                    out.push(Row::Note("Nothing to clean right now.".to_owned(), false));
                }
                out.push(Row::Note(format!("About {} found in all.", format_size(scan.found_bytes())), false));
                if let Some(text) = scan.skipped.text("macOS") {
                    out.push(Row::Note(text, false));
                    let why = format!(
                        "Full Disk Access lets {} read these folders. It is only needed for them.",
                        native::program_name()
                    );
                    self.access_rows(state, &why, Act::ScanSkipped, out);
                }
                if scan.cancelled {
                    out.push(Row::Note("The scan was stopped early.".to_owned(), false));
                }
            }
        }
    }

    /// "N items from your last cleanup are still waiting."
    fn waiting_rows(&self, state: &State, out: &mut Vec<Row>) {
        if state.waiting && !state.pending.is_empty() {
            out.push(Row::Note(waiting_text(state.pending.len()), true));
            out.push(Row::Actions(vec![Act::TryWaiting, Act::DismissWaiting]));
        }
    }

    /// Full Disk Access, step by step. Offered only here, after something needed it.
    fn access_rows(&self, state: &State, why: &str, when_granted: Act, out: &mut Vec<Row>) {
        let program = native::program_name();
        match &state.stage {
            Stage::Idle => {
                out.push(Row::Note(why.to_owned(), false));
                out.push(Row::Actions(vec![Act::OpenAccess]));
            }
            Stage::Asked => {
                let helper = if blankr_ui::product().has_editor {
                    format!(" It is the menu bar helper inside the {} app.", blankr_ui::product().name)
                } else {
                    String::new()
                };
                out.push(Row::Note(
                    format!(
                        "1. In System Settings, choose Privacy & Security, then Full Disk Access.\n2. Switch on \u{201c}{program}\u{201d}.{helper} If it is not in the list, press + and add it, or use Show in Finder and drag it in.\n3. Come back here and press I've turned it on."
                    ),
                    false,
                ));
                out.push(Row::Actions(vec![Act::OpenAccess, Act::ShowProgram]));
                out.push(Row::Actions(vec![Act::Enabled]));
            }
            Stage::Granted => {
                out.push(Row::Note(format!("Full Disk Access is on for {program}."), false));
                out.push(Row::Actions(vec![when_granted]));
            }
            Stage::NeedsRestart => {
                out.push(Row::Note(
                    format!(
                        "macOS gives {program} this access only after it restarts. Nothing here is lost: what is waiting is kept."
                    ),
                    false,
                ));
                out.push(Row::Actions(vec![Act::Restart, Act::CheckAgain]));
            }
            Stage::Busy(text) => {
                out.push(Row::Note(text.clone(), true));
                out.push(Row::Actions(vec![Act::RestartAnyway, Act::NotNow]));
            }
        }
    }

    /// What was removed and what is still there, with the one thing that can help each kind.
    fn report_rows(&self, state: &State, report: &Report, out: &mut Vec<Row>) {
        let summary = &report.summary;
        out.push(Row::Title(summary.headline.clone()));
        if !summary.removed.is_empty() {
            out.push(Row::Head("Removed".to_owned(), String::new()));
            out.extend(summary.removed.iter().map(|r| Row::Line(r.clone())));
            if summary.removed_more > 0 {
                out.push(Row::Line(format!("and {} more", summary.removed_more)));
            }
        }
        if !report.still.is_empty() {
            out.push(Row::Head("Still here".to_owned(), String::new()));
            out.extend((0..report.still.len()).map(Row::Still));
        }
        out.extend(summary.notes.iter().map(|n| Row::Note(n.clone(), false)));
        for fix in &summary.fixes {
            match fix.fix {
                Fix::FullDiskAccess => self.access_rows(state, &fix.why, Act::TryAgain, out),
                Fix::Password => {
                    out.push(Row::Note(fix.why.clone(), false));
                    out.push(Row::Actions(vec![Act::Password]));
                }
            }
        }
        // Try again is for what a second go can help: not what waits for a permission.
        let retry =
            report.still.iter().any(|f| matches!(f.reason, Reason::InUse | Reason::ReadOnly | Reason::Other(_)));
        if retry {
            out.push(Row::Actions(vec![Act::TryAgain]));
        }
    }

    fn height_of(&self, row: &Row) -> f64 {
        match row {
            Row::Head(..) => 28.0,
            Row::Title(text) => wrapped(text, CELL - 8.0, 13.0).1 + 10.0,
            Row::Line(_) => 18.0,
            Row::Still(i) => {
                let state = self.state.borrow();
                let text = self.still_of(&state, *i).map(|f| f.reason.text(Os::Mac)).unwrap_or_default();
                wrapped(&text, CELL - 8.0, 10.5).1 + 44.0
            }
            Row::Actions(_) => 34.0,
            Row::Group { .. } => 26.0,
            Row::App(_) => 40.0,
            Row::Found(_) => 42.0,
            Row::Item { .. } => 30.0,
            Row::Note(text, _) => wrapped(text, CELL - 8.0, 11.0).1 + 6.0,
            Row::Quit(text) => wrapped(text, CELL - 8.0, 12.0).1 + 38.0,
        }
    }

    fn icon(&self, path: &std::path::Path) -> Option<Retained<NSImage>> {
        if let Some(icon) = self.icons.borrow().get(path) {
            return Some(icon.clone());
        }
        let icon = NSWorkspace::sharedWorkspace().iconForFile(&ns(path.to_str()?));
        self.icons.borrow_mut().insert(path.to_path_buf(), icon.clone());
        Some(icon)
    }

    fn row_view(&self, row: usize) -> Option<Retained<NSView>> {
        // SAFETY: AppKit's weight constants.
        let (regular, medium, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightMedium, NSFontWeightSemibold) };
        let state = self.state.borrow();
        let entry = state.entries.get(row)?;
        let height = entry.height;
        let cell = Backdrop::new(None, &[]);
        cell.setFrame(rect(0.0, 0.0, CELL, height));
        match &entry.row {
            Row::Head(text, detail) => {
                let title = label(text, &font(13.0, semibold), &NSColor::labelColor());
                title.setFrame(rect(4.0, 8.0, CELL - 80.0, 17.0));
                cell.addSubview(&title);
                if !detail.is_empty() {
                    let size = label(detail, &font(12.0, regular), &NSColor::secondaryLabelColor());
                    size.setAlignment(NSTextAlignment::Right);
                    size.setFrame(rect(CELL - 76.0, 9.0, 72.0, 16.0));
                    cell.addSubview(&size);
                }
            }
            Row::Group { cat, title, detail, state: tick } => {
                let check = self.checkbox(GROUP_TAG + *cat as isize, *tick, true);
                check.setFrame(rect(2.0, 4.0, 18.0, 18.0));
                cell.addSubview(&check);
                let name = label(title, &font(13.0, semibold), &NSColor::labelColor());
                name.setFrame(rect(26.0, 4.0, CELL - 110.0, 17.0));
                cell.addSubview(&name);
                let size = label(detail, &font(12.0, regular), &NSColor::secondaryLabelColor());
                size.setAlignment(NSTextAlignment::Right);
                size.setFrame(rect(CELL - 76.0, 5.0, 72.0, 16.0));
                cell.addSubview(&size);
            }
            Row::Title(text) => {
                let (field, h) = wrapped(text, CELL - 8.0, 13.0);
                field.setFont(Some(&font(13.0, semibold)));
                field.setTextColor(Some(&NSColor::labelColor()));
                field.setFrame(rect(4.0, 4.0, CELL - 8.0, h));
                cell.addSubview(&field);
            }
            Row::Line(text) => {
                let line = label(&format!("\u{2022} {text}"), &font(11.0, regular), &NSColor::secondaryLabelColor());
                line.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
                line.setFrame(rect(8.0, 1.0, CELL - 12.0, 15.0));
                cell.addSubview(&line);
            }
            Row::Still(index) => {
                let failure = self.still_of(&state, *index)?;
                let name = label(&failure.name(), &font(13.0, regular), &NSColor::labelColor());
                name.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
                name.setFrame(rect(4.0, 2.0, CELL - 8.0, 17.0));
                cell.addSubview(&name);
                let parent = failure.path.parent().map(|p| tilde(&p.to_string_lossy())).unwrap_or_default();
                let place = label(&parent, &font(10.5, regular), &NSColor::tertiaryLabelColor());
                place.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
                place.setFrame(rect(4.0, 19.0, CELL - 8.0, 14.0));
                cell.addSubview(&place);
                let (reason, h) = wrapped(&failure.reason.text(Os::Mac), CELL - 8.0, 10.5);
                let colour = if failure.reason.fix(Os::Mac).is_some() {
                    NSColor::systemOrangeColor()
                } else {
                    NSColor::secondaryLabelColor()
                };
                reason.setTextColor(Some(&colour));
                reason.setFrame(rect(4.0, 34.0, CELL - 8.0, h));
                cell.addSubview(&reason);
                cell.setToolTip(Some(&ns(&failure.path.to_string_lossy())));
            }
            Row::Actions(acts) => {
                let mut x = 4.0;
                for act in acts {
                    let index = Act::ALL.iter().position(|a| a == act).unwrap_or(0);
                    let button = button(act.label(), sel!(blankrAct:), &self.list);
                    button.setTag(index as isize);
                    let width = 22.0 + 6.4 * act.label().chars().count() as f64;
                    button.setFrame(rect(x, 4.0, width, 24.0));
                    cell.addSubview(&button);
                    x += width + 6.0;
                }
            }
            Row::Note(text, warning) => {
                let color = if *warning { NSColor::systemOrangeColor() } else { NSColor::secondaryLabelColor() };
                let (field, h) = wrapped(text, CELL - 8.0, 11.0);
                field.setTextColor(Some(&color));
                field.setFrame(rect(4.0, 2.0, CELL - 8.0, h));
                cell.addSubview(&field);
            }
            Row::Quit(text) => {
                let (field, h) = wrapped(text, CELL - 8.0, 12.0);
                field.setTextColor(Some(&NSColor::systemOrangeColor()));
                field.setFrame(rect(4.0, 4.0, CELL - 8.0, h));
                cell.addSubview(&field);
                let quit = button("Quit app", sel!(blankrQuit:), &self.list);
                quit.setFrame(rect(4.0, h + 8.0, 84.0, 24.0));
                cell.addSubview(&quit);
            }
            Row::App(index) => {
                let app = state.apps.get(*index)?;
                let picture = self.icon_for(&app.info);
                let image = NSImageView::new(mtm());
                image.setImage(picture.as_deref());
                image.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
                image.setFrame(rect(4.0, 6.0, 28.0, 28.0));
                cell.addSubview(&image);
                let name = label(&app.info.name, &font(13.0, regular), &NSColor::labelColor());
                name.setFrame(rect(40.0, 4.0, CELL - 130.0, 17.0));
                cell.addSubview(&name);
                let mut detail: Vec<String> = Vec::new();
                detail.extend(app.info.version.clone());
                if app.info.from_store {
                    detail.push("Mac App Store".to_owned());
                }
                let sub = label(&detail.join("  \u{b7}  "), &font(10.5, regular), &NSColor::secondaryLabelColor());
                sub.setFrame(rect(40.0, 21.0, CELL - 130.0, 14.0));
                cell.addSubview(&sub);
                let size = match app.size {
                    Some(bytes) => format_size(bytes),
                    None => "\u{2026}".to_owned(),
                };
                let size = label(&size, &font(12.0, regular), &NSColor::secondaryLabelColor());
                size.setAlignment(NSTextAlignment::Right);
                size.setFrame(rect(CELL - 86.0, 12.0, 66.0, 16.0));
                cell.addSubview(&size);
                let more = label("\u{203a}", &font(15.0, medium), &NSColor::tertiaryLabelColor());
                more.setFrame(rect(CELL - 16.0, 10.0, 12.0, 18.0));
                cell.addSubview(&more);
            }
            Row::Found(index) => {
                let review = state.review.as_ref()?;
                let found = review.found.get(*index)?;
                let check = self.checkbox(*index as isize, isize::from(found.selected), false);
                check.setFrame(rect(2.0, 12.0, 18.0, 18.0));
                cell.addSubview(&check);
                let name = label(&found.name, &font(13.0, regular), &NSColor::labelColor());
                name.setFrame(rect(26.0, 4.0, CELL - 120.0, 17.0));
                cell.addSubview(&name);
                let parent = found.path.parent().map(|p| tilde(&p.to_string_lossy())).unwrap_or_default();
                let place = if found.locked {
                    format!("{}  \u{b7}  needs your password  \u{b7}  {parent}", found.what)
                } else {
                    format!("{}  \u{b7}  {parent}", found.what)
                };
                if found.locked {
                    // SAFETY: AppKit's weight constant.
                    let lock = symbol("lock.fill", 10.0, unsafe { NSFontWeightRegular });
                    let mark = NSImageView::new(mtm());
                    mark.setImage(lock.as_deref());
                    mark.setFrame(rect(CELL - 114.0, 7.0, 12.0, 12.0));
                    cell.addSubview(&mark);
                }
                let sub = label(&place, &font(10.5, regular), &NSColor::secondaryLabelColor());
                sub.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
                sub.setFrame(rect(26.0, 22.0, CELL - 70.0, 14.0));
                cell.addSubview(&sub);
                let size = label(&format_size(found.size), &font(12.0, regular), &NSColor::secondaryLabelColor());
                size.setAlignment(NSTextAlignment::Right);
                size.setFrame(rect(CELL - 96.0, 5.0, 66.0, 16.0));
                cell.addSubview(&size);
                self.reveal_button(&cell, *index as isize, CELL - 24.0, 8.0);
                cell.setToolTip(Some(&ns(&found.path.to_string_lossy())));
            }
            Row::Item { cat, idx } => {
                let item = state.clutter.scan.categories.get(*cat)?.items.get(*idx)?;
                let check = self.checkbox(item_tag(*cat, *idx), isize::from(item.selected), false);
                check.setFrame(rect(22.0, 6.0, 18.0, 18.0));
                cell.addSubview(&check);
                let name = label(&item.name, &font(12.0, regular), &NSColor::labelColor());
                name.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
                name.setFrame(rect(46.0, 6.0, CELL - 146.0, 16.0));
                cell.addSubview(&name);
                let size = label(&format_size(item.size), &font(11.0, regular), &NSColor::secondaryLabelColor());
                size.setAlignment(NSTextAlignment::Right);
                size.setFrame(rect(CELL - 96.0, 7.0, 66.0, 15.0));
                cell.addSubview(&size);
                self.reveal_button(&cell, item_tag(*cat, *idx), CELL - 24.0, 5.0);
                cell.setToolTip(Some(&ns(&item.path.to_string_lossy())));
            }
        }
        Some(Retained::into_super(cell))
    }

    /// The failure the report on screen lists at `index`.
    fn still_of<'a>(&self, state: &'a State, index: usize) -> Option<&'a Failure> {
        let report = match (&state.review, state.section) {
            (Some(Review { state: ReviewState::Report(report), .. }), Section::Apps) => Some(report),
            _ => match &state.clutter.state {
                ClutterState::Report(report) => Some(report),
                _ => None,
            },
        };
        report?.still.get(index)
    }

    fn icon_for(&self, app: &AppInfo) -> Option<Retained<NSImage>> {
        self.icon(&app.path)
    }

    fn checkbox(&self, tag: isize, tick: isize, mixed: bool) -> Retained<NSButton> {
        // SAFETY: the list implements the action and lives as long as the button.
        let button = unsafe {
            NSButton::checkboxWithTitle_target_action(&ns(""), Some(&self.list), Some(sel!(blankrToggle:)), mtm())
        };
        button.setControlSize(NSControlSize::Small);
        button.setAllowsMixedState(mixed);
        button.setTag(tag);
        button.setState(tick);
        button
    }

    fn reveal_button(&self, cell: &Backdrop, tag: isize, x: f64, y: f64) {
        // SAFETY: AppKit's weight constant.
        let weight = unsafe { NSFontWeightRegular };
        let image = symbol("magnifyingglass", 11.0, weight);
        // SAFETY: the list implements the action and lives as long as the button.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(&ns(""), Some(&self.list), Some(sel!(blankrReveal:)), mtm())
        };
        button.setImage(image.as_deref());
        button.setBordered(false);
        button.setTag(tag);
        button.setToolTip(Some(&ns("Show in Finder")));
        button.setFrame(rect(x, y, 20.0, 20.0));
        cell.addSubview(&button);
    }
}

/// A wrapping label and the height it needs at `width`.
fn wrapped(text: &str, width: f64, size: f64) -> (Retained<NSTextField>, f64) {
    let field = NSTextField::wrappingLabelWithString(&ns(text), mtm());
    // SAFETY: AppKit's weight constant.
    field.setFont(Some(&font(size, unsafe { NSFontWeightRegular })));
    field.setTextColor(Some(&NSColor::secondaryLabelColor()));
    field.setSelectable(false);
    field.setPreferredMaxLayoutWidth(width);
    let height = field.sizeThatFits(NSSize::new(width, 2000.0)).height.ceil();
    (field, height)
}

/// "/Users/me/Library" as "~/Library".
fn tilde(path: &str) -> String {
    let home = native::home();
    let home = home.to_string_lossy();
    match path.strip_prefix(home.as_ref()) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_owned(),
    }
}

/// Test builds only: `BLANKR_TEST_CLEANER=dir;step,step,...` drives the tab and saves
/// pictures of it, so that it can be checked without a person clicking. Steps: `shot:name`,
/// `section:apps|clutter`, `sort:size|name`, `review:App name`, `scan`, `back`, `primary`,
/// `secondary`, `tickall`, `bottom`, `act:OpenAccess` (or any other button's name) and `stage:granted|idle`.
#[cfg(feature = "test-hooks")]
fn test_script() {
    thread_local!(static STARTED: Cell<bool> = const { Cell::new(false) });
    let Ok(script) = std::env::var("BLANKR_TEST_CLEANER") else { return };
    if STARTED.with(|s| s.replace(true)) {
        return;
    }
    let Some((dir, steps)) = script.split_once(';') else { return };
    let steps: Vec<String> = steps.split(',').map(str::to_owned).collect();
    run_step(dir.to_owned(), steps, 0);
}

#[cfg(feature = "test-hooks")]
fn run_step(dir: String, steps: Vec<String>, at: usize) {
    blankr_ui::mac::after(2.5, move || {
        let Some(step) = steps.get(at).cloned() else { return };
        if let Some(i) = inner() {
            let (word, value) = step.split_once(':').unwrap_or((step.as_str(), ""));
            match word {
                "shot" => blankr_ui::mac::snapshot(&i.root, &format!("{dir}/{value}.png")),
                "section" => i.set_section(if value == "clutter" { Section::Clutter } else { Section::Apps }),
                "sort" => {
                    i.state.borrow_mut().sort = if value == "size" { Sort::Size } else { Sort::Name };
                    i.sort_control.setSelectedSegment(if value == "size" { 1 } else { 0 });
                    i.refilter();
                }
                "review" => {
                    let found = i
                        .state
                        .borrow()
                        .apps
                        .iter()
                        .position(|a| a.info.name.to_lowercase().contains(&value.to_lowercase()));
                    if let Some(index) = found {
                        i.open_review(index);
                    }
                }
                "scan" => i.start_scan(),
                "back" => i.leave_review(),
                "bottom" => {
                    let rows = i.state.borrow().entries.len() as isize;
                    i.table.scrollRowToVisible(rows - 1);
                }
                "tickall" => {
                    if let Some(review) = i.state.borrow_mut().review.as_mut() {
                        review.found.iter_mut().for_each(|f| f.selected = true);
                    }
                    i.render();
                }
                "primary" => i.primary(),
                "secondary" => i.secondary(),
                "act" => {
                    if let Some(act) = Act::from_name(value) {
                        i.act(act);
                    }
                }
                "stage" => {
                    i.state.borrow_mut().stage = if value == "granted" { Stage::Granted } else { Stage::Idle };
                    i.render();
                }
                _ => {}
            }
        }
        run_step(dir, steps, at + 1);
    });
}
