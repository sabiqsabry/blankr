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

mod cards;
mod native;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use blankr_core::cleaner::{
    Access, Action, AppIdentity, Category, Class, Context, Failure, Fix, Found, Gate, Location, Os, Outcome, Pending,
    Phase, Reason, Request, Scan, Size, Skipped, Summary, Tick, authenticate, clean, confirm_apps, confirm_clutter,
    find_leftovers, format_size, mac_places, mac_system_places, measure, merge_found, review_requests, scan_mac,
    scan_mac_only, selected_bytes, share, summarize, unique_ids, unlock_and_clean, waiting_text,
};
use blankr_core::tools::Id;
use blankr_ui::mac::{Backdrop, Edge, font, label, mtm, ns, rect, symbol};
use cards::{Bar, Card, Tone, category_look, class_look};
use dispatch2::DispatchQueue;
use native::{AdminPrompt, AppInfo, Trasher};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSAttributedStringNSStringDrawing as _;
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSBezelStyle, NSButton, NSCellImagePosition, NSColor, NSControlSize,
    NSControlStateValueMixed, NSControlStateValueOff, NSControlStateValueOn, NSControlTextEditingDelegate,
    NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSImage, NSImageScaling, NSImageView,
    NSProgressIndicator, NSProgressIndicatorStyle, NSScrollView, NSScroller, NSScrollerStyle, NSSearchField,
    NSSearchFieldDelegate, NSSegmentSwitchTracking, NSSegmentedControl, NSTableColumn, NSTableView,
    NSTableViewAnimationOptions, NSTableViewDataSource, NSTableViewDelegate, NSTableViewSelectionHighlightStyle,
    NSTableViewStyle, NSTextAlignment, NSTextField, NSTextFieldDelegate, NSView, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSIndexSet, NSInteger, NSNotification, NSObject, NSObjectProtocol, NSRange, NSSize, NSTimer,
};

use super::app::App;
use super::window::{HEIGHT, WIDTH};

/// The width of what a row draws (read it with `cw()`: it follows the list's real width).
const SIDE: f64 = 12.0;
const CELL_NOMINAL: f64 = WIDTH - 24.0;

thread_local! {
    static CELL_WIDTH: Cell<f64> = const { Cell::new(CELL_NOMINAL) };
}

/// The width the rows draw at: the list's own width, whatever its scroller takes.
fn cw() -> f64 {
    CELL_WIDTH.with(Cell::get)
}
/// Space between one card and the next.
const GAP: f64 = 8.0;
const TOP: f64 = 76.0;
const FOOTER: f64 = 46.0;
/// The summary card above the list in the Clutter section.
const HERO_Y: f64 = 40.0;
const HERO_H: f64 = 66.0;
/// Space between one row and the next in the Clutter section.
const TIGHT: f64 = 5.0;
/// A collapsed category row, and an item row inside an open one.
const HEAD: f64 = 40.0;
/// A category before it has been read: a symbol and a name.
const PREVIEW: f64 = 32.0;
const ROW: f64 = 26.0;
/// Items an opened category shows before "Show all".
const FIRST_ITEMS: usize = 6;
/// Items listed in an opened card; the rest are ticked with it.
const SHOWN_ITEMS: usize = 40;
/// The icon square of a row, and where the name starts.
const CHIP: f64 = 26.0;
const NAME_X: f64 = 44.0;
/// A result card's header row.
const RESULT_HEAD: f64 = 38.0;
/// The "Unlock and remove" button of a locked item.
const UNLOCK_WIDTH: f64 = 126.0;
const PASSWORD_TIP: &str = "Remove items that need your Mac password";
const CLASSES: [Class; 4] = [Class::App, Class::Safe, Class::MayHoldData, Class::Background];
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
    /// Bytes removed, and how many items went to the Trash and were deleted from it.
    freed: u64,
    trashed: usize,
    deleted: usize,
}

impl Report {
    /// A report that is only a sentence.
    fn message(text: &str) -> Report {
        Report {
            summary: Summary { headline: text.to_owned(), ..Summary::default() },
            still: Vec::new(),
            freed: 0,
            trashed: 0,
            deleted: 0,
        }
    }
}

/// A card in the list: a category of clutter, or a class of an app's leftovers.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CardId {
    Category(Category),
    Class(Class),
}

impl CardId {
    /// The tag of the button that opens and closes it.
    fn tag(self) -> isize {
        match self {
            CardId::Category(c) => Category::ALL.iter().position(|x| *x == c).unwrap_or(0) as isize,
            CardId::Class(c) => 100 + CLASSES.iter().position(|x| *x == c).unwrap_or(0) as isize,
        }
    }

    fn from_tag(tag: isize) -> Option<CardId> {
        let at = |n: isize| usize::try_from(n).ok();
        if tag >= 100 {
            CLASSES.get(at(tag - 100)?).map(|c| CardId::Class(*c))
        } else {
            Category::ALL.get(at(tag)?).map(|c| CardId::Category(*c))
        }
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
            Act::ScanSkipped => "Scan again",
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
    app_note: Option<String>,
    /// Why the app could not be removed the last time, when trying again may still work.
    last_time: Option<String>,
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
    /// What the report on screen listed as still there, when a button on it started the job.
    carried: HashSet<PathBuf>,
    /// Which cards are open.
    expanded: HashSet<CardId>,
    /// Which open categories list all their items, not only the first few.
    more: HashSet<CardId>,
    /// What the running cleanup is doing, in words.
    status: String,
    /// What the running cleanup is removing (so the page shows only that), and its size.
    job: HashSet<PathBuf>,
    job_bytes: u64,
    /// The locked item that is being asked about before it is unlocked.
    unlocking: Option<PathBuf>,
    /// The "still waiting" notice from an earlier visit has not been dealt with.
    waiting: bool,
    stage: Stage,
}

enum Row {
    /// Nothing to show: a mark, a title and one short line, in the middle.
    Empty(&'static str, &'static str),
    /// A sentence in bold, wrapping.
    Title(String),
    Actions(Vec<Act>),
    Note(String, bool),
    App(usize),
    /// A category or class, with its items when open.
    Card(CardId),
    /// What a category is, before it has been scanned.
    Preview(Category),
    /// The confirmation: what will happen, and whether the password is involved.
    Notice {
        title: String,
        text: String,
        lock: bool,
    },
    /// Done, needs your password, or could not be removed.
    Result(Kind),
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
    Leftovers {
        found: Vec<Found>,
        skipped: Skipped,
        app_note: Option<String>,
        last_time: Option<String>,
        locked_app: bool,
    },
    MoreLeftovers {
        found: Vec<Found>,
        skipped: Skipped,
        dirs: Vec<PathBuf>,
    },
    Progress(Category),
    Phase(Phase),
    Scanned(Scan),
    Rescanned {
        scan: Scan,
        dirs: Vec<PathBuf>,
    },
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

        #[unsafe(method(blankrDisclose:))]
        fn disclose(&self, sender: &NSButton) {
            if let Some(i) = inner() {
                i.disclose(sender.tag());
            }
        }

        #[unsafe(method(blankrReveal:))]
        fn reveal(&self, sender: &NSButton) {
            if let Some(i) = inner() {
                i.reveal(sender.tag());
            }
        }

        #[unsafe(method(blankrMore:))]
        fn more(&self, sender: &NSButton) {
            if let Some(i) = inner() {
                i.more(sender.tag());
            }
        }

        #[unsafe(method(blankrLock:))]
        fn lock(&self, sender: &NSButton) {
            if let Some(i) = inner() {
                i.lock(sender.tag());
            }
        }

        #[unsafe(method(blankrUnlock:))]
        fn unlock(&self, sender: &NSButton) {
            if let Some(i) = inner() {
                i.ask_unlock(Some(sender.tag()));
            }
        }

        #[unsafe(method(blankrUnlockCancel:))]
        fn unlock_cancel(&self, _sender: Option<&AnyObject>) {
            if let Some(i) = inner() {
                i.ask_unlock(None);
            }
        }

        #[unsafe(method(blankrUnlockGo:))]
        fn unlock_go(&self, sender: &NSButton) {
            if let Some(i) = inner() {
                i.unlock_and_remove(sender.tag());
            }
        }

        #[unsafe(method(blankrSettings:))]
        fn settings(&self, _sender: Option<&AnyObject>) {
            if let Some(url) = Fix::AppManagement.settings_url() {
                native::open_settings(url);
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
const REVIEW_GROUP_TAG: isize = 1 << 51;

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
    scroll: Retained<NSScrollView>,
    table: Retained<NSTableView>,
    footer: Retained<Backdrop>,
    summary: Retained<NSTextField>,
    primary: Retained<NSButton>,
    secondary: Retained<NSButton>,
    hero: Hero,
    list: Retained<List>,
    state: RefCell<State>,
    /// Application icons by path, kept only while the tab is on screen.
    icons: RefCell<HashMap<PathBuf, Retained<NSImage>>>,
    jobs: [RefCell<(u64, Arc<AtomicBool>)>; 2],
    reload_pending: Cell<bool>,
    quit_timer: RefCell<Option<Retained<NSTimer>>>,
}

impl Hero {
    fn new(list: &List) -> Hero {
        // SAFETY: AppKit's weight constants.
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
        let card = Card::new(CELL_NOMINAL, HERO_H, Tone::Plain);
        let big = label("", &cards::digits(22.0, semibold), &NSColor::labelColor());
        big.setFrame(rect(14.0, 7.0, 150.0, 28.0));
        card.addSubview(&big);
        let caption = label("", &font(11.0, regular), &NSColor::secondaryLabelColor());
        caption.setFrame(rect(14.0, 35.0, 150.0, 15.0));
        card.addSubview(&caption);
        let info = icon_button("info.circle", 12.0, None, None, list);
        info.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
        info.setAccessibilityLabel(Some(&ns("About the Cleaner")));
        card.addSubview(&info);
        let bar = NSProgressIndicator::new(mtm());
        bar.setStyle(NSProgressIndicatorStyle::Bar);
        bar.setControlSize(NSControlSize::Small);
        bar.setMinValue(0.0);
        bar.setMaxValue(1.0);
        bar.setIndeterminate(false);
        bar.setFrame(rect(14.0, HERO_H - 13.0, CELL_NOMINAL - 28.0, 6.0));
        bar.setHidden(true);
        card.addSubview(&bar);
        let segments = cards::Segments::new();
        segments.setHidden(true);
        card.addSubview(&segments);
        let primary = button("", sel!(blankrPrimary:), list);
        primary.setControlSize(NSControlSize::Regular);
        card.addSubview(&primary);
        let lock = icon_button("lock.shield", 14.0, Some(&NSColor::systemOrangeColor()), Some(sel!(blankrLock:)), list);
        lock.setBordered(true);
        lock.setBezelStyle(NSBezelStyle::Push);
        lock.setControlSize(NSControlSize::Regular);
        lock.setTag(-1);
        lock.setToolTip(Some(&ns(PASSWORD_TIP)));
        lock.setAccessibilityLabel(Some(&ns(PASSWORD_TIP)));
        lock.setAccessibilityIdentifier(Some(&ns("cleaner-password")));
        card.addSubview(&lock);
        let badge = Card::tile(14.0, NSColor::systemOrangeColor());
        let count = label("", &font(9.0, semibold), &NSColor::whiteColor());
        count.setAlignment(NSTextAlignment::Center);
        count.setFrame(rect(0.0, 0.5, 14.0, 12.0));
        badge.addSubview(&count);
        card.addSubview(&badge);
        let secondary = button("", sel!(blankrSecondary:), list);
        secondary.setBordered(false);
        card.addSubview(&secondary);
        primary.setAccessibilityIdentifier(Some(&ns("cleaner-primary")));
        secondary.setAccessibilityIdentifier(Some(&ns("cleaner-secondary")));
        Hero { card, big, caption, info, bar, segments, primary, lock, badge, count, secondary }
    }
}

/// The summary card above the list in the Clutter section.
struct Hero {
    card: Retained<Card>,
    big: Retained<NSTextField>,
    caption: Retained<NSTextField>,
    /// What the Cleaner does, on demand (a tooltip), instead of a paragraph.
    info: Retained<NSButton>,
    bar: Retained<NSProgressIndicator>,
    /// How much of what was found is ticked, by category.
    segments: Retained<cards::Segments>,
    primary: Retained<NSButton>,
    /// Removes what needs the Mac's password, with the number of such items on it.
    lock: Retained<NSButton>,
    badge: Retained<Card>,
    count: Retained<NSTextField>,
    secondary: Retained<NSButton>,
}

/// A borderless button that is only a symbol.
fn icon_button(
    name: &str,
    size: f64,
    tint: Option<&NSColor>,
    action: Option<objc2::runtime::Sel>,
    target: &List,
) -> Retained<NSButton> {
    // SAFETY: AppKit's weight constant.
    let image = match tint {
        Some(tint) => cards::tinted(name, size, tint),
        None => symbol(name, size, unsafe { NSFontWeightSemibold }),
    };
    // SAFETY: the target implements the action and lives as long as the button.
    let button = unsafe { NSButton::buttonWithTitle_target_action(&ns(""), Some(target), action, mtm()) };
    button.setImage(image.as_deref());
    button.setImagePosition(NSCellImagePosition::ImageOnly);
    button.setBordered(false);
    button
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

        let area = rect(SIDE, TOP, cw(), height - TOP - FOOTER);
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm()), area);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        // Cards use the whole width, so the scroller floats over them instead of taking room.
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setDrawsBackground(false);
        scroll.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let table = NSTableView::initWithFrame(NSTableView::alloc(mtm()), rect(0.0, 0.0, cw(), area.size.height));
        let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm()), &ns("item"));
        column.setWidth(cw());
        table.addTableColumn(&column);
        table.setHeaderView(None);
        table.setStyle(NSTableViewStyle::Plain);
        table.setBackgroundColor(&NSColor::clearColor());
        table.setIntercellSpacing(NSSize::new(0.0, 0.0));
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

        let hero = Hero::new(&list);
        hero.card.setFrame(rect(SIDE, HERO_Y, cw(), HERO_H));
        hero.card.setHidden(true);
        view.addSubview(&hero.card);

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
            scroll,
            table,
            footer,
            summary,
            primary,
            secondary,
            hero,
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
                carried: HashSet::new(),
                expanded: HashSet::new(),
                more: HashSet::new(),
                status: String::new(),
                job: HashSet::new(),
                job_bytes: 0,
                unlocking: None,
                waiting,
                stage: Stage::Idle,
            }),
            icons: RefCell::new(HashMap::new()),
            jobs: [RefCell::new((0, Arc::default())), RefCell::new((0, Arc::default()))],
            reload_pending: Cell::new(false),
            quit_timer: RefCell::new(None),
        });
        INNER.with(|slot| *slot.borrow_mut() = Some(inner.clone()));
        view.on_layout(|_| {
            if let Some(i) = self::inner() {
                i.place();
            }
        });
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
        self.inner.render();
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
            Event::Leftovers { found, skipped, app_note, last_time, locked_app } => {
                {
                    let mut state = self.state.borrow_mut();
                    let Some(review) = state.review.as_mut() else { return };
                    review.found = found;
                    review.skipped = skipped;
                    review.last_time = last_time;
                    if app_note.is_some()
                        && let Some(first) = review.found.first_mut()
                    {
                        first.selected = false;
                    }
                    review.app_note = app_note;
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
                self.render();
            }
            Event::Phase(phase) => {
                self.state.borrow_mut().status = match phase {
                    Phase::Removing => "Moving to the Trash\u{2026}".to_owned(),
                    Phase::Authenticating(n) => format!("Waiting for your Mac password ({})\u{2026}", plural_items(n)),
                };
                self.render_chrome();
            }
            Event::Scanned(scan) => {
                {
                    let mut state = self.state.borrow_mut();
                    state.clutter.scan = scan;
                    state.clutter.state = ClutterState::Results;
                }
                self.render();
                self.fade_in();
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
                    // Still there from the report this try was started from, and not part of
                    // it. What waits from elsewhere is not mixed into this report.
                    let carried = std::mem::take(&mut state.carried);
                    let others: Vec<Failure> = state
                        .pending
                        .failures()
                        .into_iter()
                        .filter(|f| carried.contains(&f.path) && !attempted.iter().any(|r| r.path == f.path))
                        .collect();
                    let mut summary =
                        summarize(&outcome, attempted.len(), BIN, Os::Mac, native::program_name(), &others);
                    let freed = outcome.trashed_bytes() + outcome.deleted_bytes();
                    let (trashed, deleted) = (outcome.count(Action::Trash), outcome.count(Action::Delete));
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
                            review.state = ReviewState::Report(Report { summary, still, freed, trashed, deleted });
                        }
                    } else {
                        state.clutter.state = ClutterState::Report(Report { summary, still, freed, trashed, deleted });
                    }
                    state.waiting = false;
                    state.unlocking = None;
                    state.status.clear();
                }
                self.finish_removal();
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
        // The items of what was found are in view, so nothing is removed unseen.
        self.state.borrow_mut().expanded.extend(CLASSES.iter().map(|c| CardId::Class(*c)));
        self.state.borrow_mut().review = Some(Review {
            app: app.clone(),
            found: Vec::new(),
            skipped: Skipped::default(),
            app_note: None,
            last_time: None,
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
            let not_yours = refusal == Some(blankr_core::cleaner::Refusal::NotYours);
            let gate = policy.gate(&app.path);
            let before = policy.remembered(&app.path);
            let app_note = match refusal.filter(|_| !not_yours) {
                Some(refusal) => Some(refusal.text().to_owned()),
                None if gate == Gate::Never => {
                    Some(before.map_or_else(|| "macOS protects this app.".to_owned(), |r| r.text(Os::Mac)))
                }
                None => None,
            };
            let last_time = before.filter(|r| app_note.is_none() && r.retryable()).map(|r| r.text(Os::Mac));
            let locked_app = app_note.is_none() && (not_yours || gate == Gate::Password);
            post(Slot::Task, generation, Event::Leftovers { found, skipped, app_note, last_time, locked_app });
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
        {
            let mut state = self.state.borrow_mut();
            state.status.clear();
            state.job = requests.iter().map(|r| r.path.clone()).collect();
            state.job_bytes = requests.iter().map(|r| r.size).sum();
        }
        std::thread::spawn(move || {
            // One flow: what needs no password first, then (if anything announced needs it)
            // one system prompt for the rest, and one merged outcome.
            let outcome = clean(
                &policy,
                &requests,
                &Trasher::new(),
                &AdminPrompt::new(),
                &cancel,
                &|p| announced.iter().any(|a| a == p),
                &mut |phase| post(Slot::Task, generation, Event::Phase(phase)),
            );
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
        {
            let mut state = self.state.borrow_mut();
            state.job = attempted.iter().map(|r| r.path.clone()).collect();
            state.job_bytes = attempted.iter().map(|r| r.size).sum();
        }
        let (generation, cancel) = self.start(Slot::Task);
        std::thread::spawn(move || {
            let outcome = authenticate(&policy, failed, &AdminPrompt::new(), &cancel, &mut |phase| {
                post(Slot::Task, generation, Event::Phase(phase))
            });
            post(Slot::Task, generation, Event::Removed(outcome, attempted));
        });
    }

    /// The item at a place in the report on screen.
    fn reported(&self, at: isize) -> Option<Failure> {
        let state = self.state.borrow();
        let report = self.current_report(&state)?;
        report.still.get(usize::try_from(at).ok()?).cloned()
    }

    /// "Unlock and remove" was pressed (or the question cancelled): ask first.
    fn ask_unlock(&self, at: Option<isize>) {
        let path = at.and_then(|at| self.reported(at)).map(|f| f.path);
        self.state.borrow_mut().unlocking = path;
        self.reload();
    }

    /// The user confirmed one locked item: clear the lock its owner set and move it to the
    /// Trash (an item of another owner asks for the password, once).
    fn unlock_and_remove(&self, at: isize) {
        let Some(policy) = native::policy() else { return };
        // Only the item that was asked about.
        let Some(failure) = self.reported(at).filter(|f| self.state.borrow().unlocking.as_ref() == Some(&f.path))
        else {
            return;
        };
        let attempted = vec![Request { path: failure.path.clone(), size: failure.size, action: failure.action }];
        self.begin_job();
        {
            let mut state = self.state.borrow_mut();
            state.unlocking = None;
            state.status.clear();
            state.job = HashSet::from([failure.path.clone()]);
            state.job_bytes = failure.size;
        }
        let (generation, cancel) = self.start(Slot::Task);
        std::thread::spawn(move || {
            let outcome = unlock_and_clean(&policy, vec![failure], &Trasher::new(), &AdminPrompt::new(), &cancel);
            post(Slot::Task, generation, Event::Removed(outcome, attempted));
        });
        self.render();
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
        state.carried =
            self.current_report(&state).map(|r| r.still.iter().map(|f| f.path.clone()).collect()).unwrap_or_default();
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

    /// Reads again only the folders that were skipped, and merges what is found. Where the
    /// gap is private items rather than whole folders, everything is read again.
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
        if reviewing && (dirs.is_empty() || self.state.borrow().review.as_ref().is_some_and(has_private)) {
            let index = {
                let state = self.state.borrow();
                state.review.as_ref().and_then(|r| state.apps.iter().position(|a| a.info.path == r.app.path))
            };
            if let Some(index) = index {
                self.open_review(index);
            }
            return;
        }
        if dirs.is_empty() {
            return self.start_scan();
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

    /// Looks again, quietly, whether Full Disk Access is on, so that it shows as on after a
    /// restart too. True if something changed.
    fn recheck_access(&self) -> bool {
        let stage = self.state.borrow().stage.clone();
        let granted = native::disk_access() == Access::Granted;
        let next = match stage {
            Stage::Idle | Stage::Asked | Stage::NeedsRestart if granted => Stage::Granted,
            Stage::Granted if !granted => Stage::Idle,
            _ => return false,
        };
        self.state.borrow_mut().stage = next;
        true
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
                    ClutterState::Confirm(..) => {
                        let announced = state.clutter.scan.categories.iter().flat_map(|c| {
                            c.items.iter().filter(|i| i.selected && i.locked && c.category.action() == Action::Trash)
                        });
                        Next::Remove(state.clutter.scan.requests(), announced.map(|i| i.path.clone()).collect())
                    }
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
                    ClutterState::Report(_) => {
                        drop(state);
                        self.start_retry_and_draw();
                        return;
                    }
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
            let _ = (on, mixed);
            if tag >= REVIEW_GROUP_TAG {
                // The model decides, not the box's own cycle: all ticked becomes none, anything
                // else (none, or mixed) becomes all.
                let class = CLASSES.get((tag - REVIEW_GROUP_TAG) as usize).copied();
                if let (Some(class), Some(review)) = (class, state.review.as_mut()) {
                    let mine = |f: &&Found| f.class == class && !f.private;
                    let all = review.found.iter().filter(mine).any(|f| !f.selected);
                    review.found.iter_mut().filter(|f| f.class == class && !f.private).for_each(|f| f.selected = all);
                }
            } else if tag >= GROUP_TAG {
                let cat = (tag - GROUP_TAG) as usize;
                if let Some(result) = state.clutter.scan.categories.get_mut(cat) {
                    let all = result.tick() != Tick::All;
                    result.set_all(all);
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
        drop_place(self, apps);
        if !apps {
            self.render_hero(&state);
            return;
        }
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

    /// Puts the summary card, the list and the footer where the section needs them.
    fn place(&self) {
        let bounds = self.root.bounds();
        let (width, height) = (bounds.size.width, bounds.size.height);
        let clutter = self.state.borrow().section == Section::Clutter;
        self.section_control.setFrame(rect(12.0, 8.0, width - 24.0, 24.0));
        self.hero.card.setHidden(!clutter);
        self.footer.setHidden(clutter);
        self.footer.setFrame(rect(0.0, height - FOOTER, width, FOOTER));
        let (top, bottom) = if clutter { (HERO_Y + HERO_H + 8.0, 0.0) } else { (TOP, FOOTER) };
        self.scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        let wide = (width - 2.0 * SIDE).max(100.0);
        self.scroll.setFrame(rect(SIDE, top, wide, (height - top - bottom).max(0.0)));
        // What the rows may use: the list's inside, less a scroller that takes room.
        // (Not asked of the scroll view, which only knows after its next layout.)
        let real = self.scroll.verticalScroller().map_or(NSScrollerStyle::Overlay, |v| v.scrollerStyle());
        let bar = if real == NSScrollerStyle::Legacy {
            NSScroller::scrollerWidthForControlSize_scrollerStyle(
                NSControlSize::Regular,
                NSScrollerStyle::Legacy,
                mtm(),
            )
        } else {
            0.0
        };
        self.use_width((wide - bar).floor());
        // Once the scroll view has laid itself out, look again at what it really gives.
        blankr_ui::mac::after(0.0, || {
            if let Some(i) = inner() {
                i.settle();
            }
        });
    }

    fn use_width(&self, inside: f64) {
        if inside > 100.0 {
            CELL_WIDTH.with(|c| c.set(inside));
            self.hero.card.setFrame(rect(SIDE, HERO_Y, inside, HERO_H));
            self.hero_layout();
            if let Some(column) = self.table.tableColumns().firstObject() {
                column.setWidth(inside);
            }
        }
    }

    /// The list's real width, once known: if a scroller turned up and took room, the rows
    /// are drawn again at the width that is left.
    fn settle(&self) {
        let inside = self.scroll.contentSize().width.floor();
        if inside > 100.0 && (inside - cw()).abs() >= 1.0 {
            self.use_width(inside);
            self.reload();
        }
    }

    /// Items that need the Mac's password and that the lock button would remove now: ticked
    /// ones in the results, or the ones a cleanup left waiting.
    fn password_count(&self, state: &State) -> usize {
        match &state.clutter.state {
            ClutterState::Results => state
                .clutter
                .scan
                .categories
                .iter()
                .filter(|c| c.category.action() == Action::Trash)
                .map(|c| c.selected_locked().0)
                .sum(),
            ClutterState::Report(_) => state.pending.requests_for(Fix::Password, Os::Mac).len(),
            _ => 0,
        }
    }

    /// The summary row, always in view above the list: a big total, one short line, a bar
    /// while something is going on, and the buttons (Scan or Clean, Stop or Rescan, and the
    /// lock when something needs the Mac's password).
    fn render_hero(&self, state: &State) {
        let hero = &self.hero;
        let clutter = &state.clutter;
        let size = |bytes: u64| format_size(bytes);
        let (big, caption): (String, String);
        let mut tip = String::new();
        let mut full = None::<String>;
        let (mut primary, mut secondary) = (None::<(String, bool)>, None::<&str>);
        let mut bar: Option<f64> = None;
        let mut indeterminate = false;
        match &clutter.state {
            ClutterState::Idle => {
                big = "Clean up".to_owned();
                caption = "Caches, temporary files, logs".to_owned();
                tip = "Finds caches, temporary files, logs and leftovers. Nothing changes until you confirm. This frees disk space only; it does not make your Mac faster.".to_owned();
                primary = Some(("Scan".to_owned(), true));
            }
            ClutterState::Scanning(category) => {
                let at = category.and_then(|c| Category::ALL.iter().position(|x| *x == c));
                big = "Scanning".to_owned();
                caption = match category {
                    Some(c) => format!("Reading {}\u{2026}", c.title().to_lowercase()),
                    None => "Starting\u{2026}".to_owned(),
                };
                bar = Some(at.map_or(0.0, |i| i as f64) / Category::ALL.len() as f64 + 0.04);
                secondary = Some("Stop");
            }
            ClutterState::Results | ClutterState::Confirm(..) => {
                let totals = clutter.scan.totals();
                let selected = totals.to_trash_bytes + totals.delete_bytes;
                big = size(selected);
                let found = clutter.scan.found_bytes();
                caption = if found == 0 && clutter.scan.categories.iter().all(|c| c.items.is_empty()) {
                    "Nothing found".to_owned()
                } else if totals.to_trash_count + totals.delete_count == 0 {
                    format!("Nothing ticked \u{b7} {} found", size(found))
                } else if totals.delete_count > 0 && totals.to_trash_count == 0 {
                    "deleted for good from the Trash".to_owned()
                } else {
                    format!("of {} found", size(found))
                };
                tip = "Ticked items are moved to the Trash. A lock means macOS asks for your password or Touch ID. This frees disk space only.".to_owned();
                // What would otherwise be paragraphs under the list.
                let scan = &clutter.scan;
                if scan.left_in_bin > 0 {
                    tip.push_str(&format!(
                        "\n\n{} in the Trash can't be emptied from here. Finder can empty the Trash.",
                        plural_items(scan.left_in_bin)
                    ));
                }
                if let Some(text) = scan.skipped.text("macOS").filter(|_| scan.skipped.dirs.is_empty()) {
                    tip.push_str(&format!("\n\n{text}"));
                }
                if matches!(clutter.state, ClutterState::Confirm(..)) {
                    let permanent_only =
                        matches!(&clutter.state, ClutterState::Confirm(title, _) if title.starts_with("Empty"));
                    primary = Some((if permanent_only { "Empty Trash" } else { "Clean" }.to_owned(), true));
                    secondary = Some("Cancel");
                } else {
                    // With nothing found there is nothing a greyed button would explain.
                    if clutter.scan.categories.iter().any(|c| !c.items.is_empty()) {
                        primary = Some(("Clean\u{2026}".to_owned(), totals.to_trash_count + totals.delete_count > 0));
                    }
                    secondary = Some("Rescan");
                }
            }
            ClutterState::Removing => {
                let totals = clutter.scan.totals();
                big = size(if state.job_bytes > 0 {
                    state.job_bytes
                } else {
                    totals.to_trash_bytes + totals.delete_bytes
                });
                caption = if state.status.is_empty() { "Cleaning\u{2026}".to_owned() } else { state.status.clone() };
                indeterminate = true;
                secondary = Some("Stop");
            }
            ClutterState::Report(report) => {
                big = size(report.freed);
                let removed = report.trashed + report.deleted;
                caption = match (removed, report.still.len()) {
                    (0, 0) => report.summary.headline.clone(),
                    (n, 0) => format!("{} removed", plural_items(n)),
                    (n, m) => format!("{n} removed \u{b7} {m} left"),
                };
                full = Some(
                    std::iter::once(report.summary.headline.as_str())
                        .chain(report.summary.notes.iter().map(String::as_str))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                primary = Some(("Scan again".to_owned(), true));
                if can_retry(report) {
                    secondary = Some("Try again");
                }
            }
        }
        let locked = self.password_count(state);
        let parts: Vec<(f64, Retained<NSColor>)> = match &clutter.state {
            ClutterState::Results | ClutterState::Confirm(..) => {
                let found = clutter.scan.found_bytes().max(1) as f64;
                clutter
                    .scan
                    .categories
                    .iter()
                    .map(|c| (c.selected().1 as f64 / found, category_look(c.category).tint))
                    .collect()
            }
            _ => Vec::new(),
        };
        let has_parts = matches!(clutter.state, ClutterState::Results | ClutterState::Confirm(..))
            && clutter.scan.found_bytes() > 0;
        hero.segments.setHidden(!has_parts);
        hero.segments.set(parts);
        hero.big.setStringValue(&ns(&big));
        hero.caption.setStringValue(&ns(&caption));
        hero.caption.setToolTip(Some(&ns(full.as_deref().unwrap_or(&caption))));
        hero.big.setAccessibilityLabel(Some(&ns(&format!("{big}. {}", full.as_deref().unwrap_or(&caption)))));
        hero.info.setToolTip(Some(&ns(&tip)));
        hero.bar.setHidden(bar.is_none() && !indeterminate);
        hero.bar.setIndeterminate(indeterminate);
        if let Some(fraction) = bar {
            // SAFETY: plain AppKit calls on the main thread.
            unsafe { hero.bar.stopAnimation(None) };
            hero.bar.setDoubleValue(fraction.min(1.0));
        } else if indeterminate && !reduce_motion() {
            // SAFETY: as above; the system animates it with Core Animation and stops it when hidden.
            unsafe { hero.bar.startAnimation(None) };
        } else {
            // SAFETY: as above.
            unsafe { hero.bar.stopAnimation(None) };
        }
        hero.primary.setHidden(primary.is_none());
        if let Some((title, enabled)) = &primary {
            hero.primary.setTitle(&ns(title));
            hero.primary.setEnabled(*enabled);
            hero.primary.setKeyEquivalent(&ns(if *enabled { "\r" } else { "" }));
        }
        hero.secondary.setHidden(secondary.is_none());
        if let Some(title) = secondary {
            hero.secondary.setTitle(&ns(title));
        }
        // Looked up again each time, so the colour follows light and dark.
        hero.lock.setImage(cards::tinted("lock.shield", 14.0, &NSColor::systemOrangeColor()).as_deref());
        hero.lock.setHidden(locked == 0);
        hero.badge.setHidden(locked == 0);
        hero.count.setStringValue(&ns(&if locked > 99 { "99+".to_owned() } else { locked.to_string() }));
        self.hero_layout();
    }

    /// Puts the hero's controls where the width and what is showing need them: the buttons
    /// at the right edge, the text taking what is left.
    fn hero_layout(&self) {
        let hero = &self.hero;
        let width = hero.card.bounds().size.width;
        let mut right = width - 12.0;
        let top = (HERO_H - 28.0) / 2.0 - 2.0;
        if !hero.primary.isHidden() {
            hero.primary.setFrame(rect(right - 88.0, top, 88.0, 28.0));
            right -= 94.0;
        }
        if !hero.lock.isHidden() {
            hero.lock.setFrame(rect(right - 36.0, top, 36.0, 28.0));
            hero.badge.setFrame(rect(right - 12.0, top - 1.0, 14.0, 14.0));
            right -= 42.0;
        }
        if !hero.secondary.isHidden() {
            hero.secondary.setFrame(rect(right - 54.0, top + 3.0, 54.0, 22.0));
            right -= 58.0;
        }
        let room = (right - 14.0 - 8.0).max(60.0);
        hero.big.setFrame(rect(14.0, 7.0, room, 28.0));
        hero.caption.setFrame(rect(14.0, 35.0, room, 15.0));
        let text = hero.big.attributedStringValue().size().width.ceil();
        let has_tip = hero.info.toolTip().is_some_and(|t| t.length() > 0);
        hero.info.setFrame(rect(14.0 + text + 6.0, 13.0, 16.0, 16.0));
        hero.info.setHidden(!has_tip || text + 24.0 > room);
        hero.bar.setFrame(rect(14.0, HERO_H - 13.0, width - 28.0, 6.0));
        hero.segments.setFrame(rect(14.0, HERO_H - 11.0, width - 28.0, 5.0));
    }

    /// Opens or closes the rest of a category's items.
    fn more(&self, tag: isize) {
        let Some(id) = CardId::from_tag(tag) else { return };
        {
            let mut state = self.state.borrow_mut();
            if !state.more.remove(&id) {
                state.more.insert(id);
            }
        }
        self.reload();
    }

    /// The lock button: removes what needs the Mac's password, in one category (its index)
    /// or everywhere (-1). The system's own dialog is the confirmation, and it is shown once
    /// for the whole batch. After a cleanup it retries what is waiting for the password.
    fn lock(&self, tag: isize) {
        enum Next {
            Remove(Vec<Request>, Vec<PathBuf>),
            Waiting,
            Nothing,
        }
        let next = {
            let state = self.state.borrow();
            match &state.clutter.state {
                ClutterState::Results if state.section == Section::Clutter => {
                    let mut requests = Vec::new();
                    for (index, result) in state.clutter.scan.categories.iter().enumerate() {
                        if (tag >= 0 && index as isize != tag) || result.category.action() != Action::Trash {
                            continue;
                        }
                        for item in result.items.iter().filter(|i| i.selected && i.locked) {
                            requests.push(Request {
                                path: item.path.clone(),
                                size: item.size,
                                action: result.category.action(),
                            });
                        }
                    }
                    let announced = requests.iter().map(|r| r.path.clone()).collect();
                    if requests.is_empty() { Next::Nothing } else { Next::Remove(requests, announced) }
                }
                ClutterState::Report(_) => Next::Waiting,
                _ => Next::Nothing,
            }
        };
        match next {
            Next::Nothing => {}
            Next::Waiting => self.start_password_and_draw(),
            Next::Remove(requests, announced) => {
                self.state.borrow_mut().clutter.state = ClutterState::Removing;
                self.start_removal(requests, announced);
                self.render();
            }
        }
    }

    /// Fades the list in once, so that new results do not just appear. Core Animation does
    /// it; nothing runs afterwards, and nothing at all for someone who asked for less motion.
    fn fade_in(&self) {
        if reduce_motion() || blankr_ui::mac::offscreen() {
            return;
        }
        self.scroll.setAlphaValue(0.0);
        // SAFETY: the animator proxy takes the same messages as the view it stands for.
        let proxy: Retained<NSScrollView> = unsafe { msg_send![&*self.scroll, animator] };
        proxy.setAlphaValue(1.0);
    }

    /// Shows the report. In the Clutter section the cards that were being cleaned slide away
    /// and fade out first (Core Animation, in the table itself; nothing runs per frame), unless
    /// the person asked the system for less motion.
    fn finish_removal(&self) {
        let (count, clutter) = {
            let state = self.state.borrow();
            (state.entries.len(), state.section == Section::Clutter)
        };
        if reduce_motion() || !clutter || count == 0 {
            return self.render();
        }
        self.render_chrome();
        self.state.borrow_mut().entries.clear();
        let rows = NSIndexSet::indexSetWithIndexesInRange(NSRange::new(0, count));
        self.table.removeRowsAtIndexes_withAnimation(
            &rows,
            NSTableViewAnimationOptions::EffectFade | NSTableViewAnimationOptions::SlideRight,
        );
        blankr_ui::mac::after(0.32, || {
            if let Some(i) = inner() {
                i.render();
            }
        });
    }

    /// Opens or closes a card.
    fn disclose(&self, tag: isize) {
        let Some(id) = CardId::from_tag(tag) else { return };
        {
            let mut state = self.state.borrow_mut();
            if state.expanded.remove(&id) {
                state.more.remove(&id);
            } else {
                // One category open at a time in Clutter: opening one closes the last.
                if matches!(id, CardId::Category(_)) {
                    state.expanded.retain(|c| !matches!(c, CardId::Category(_)));
                    state.more.clear();
                }
                state.expanded.insert(id);
            }
        }
        self.reload();
        // Whatever opened is brought fully into view.
        let at = self.state.borrow().entries.iter().position(|e| matches!(&e.row, Row::Card(c) if *c == id));
        if let Some(at) = at {
            self.table.scrollRectToVisible(self.table.rectOfRow(at as NSInteger));
        }
    }

    fn entries(&self) -> Vec<Entry> {
        let state = self.state.borrow();
        let mut out: Vec<Row> = Vec::new();
        if state.section == Section::Apps {
            match &state.review {
                None => {
                    self.waiting_rows(&state, &mut out);
                    if state.shown.is_empty() {
                        out.push(Row::Note(
                            if state.apps_loaded {
                                "No matching apps in Applications. Apple's own apps are never listed."
                            } else {
                                "Looking for apps\u{2026}"
                            }
                            .to_owned(),
                            false,
                        ));
                    }
                    out.extend(state.shown.iter().map(|&i| Row::App(i)));
                }
                Some(review) => self.review_rows(&state, review, &mut out),
            }
        } else {
            self.clutter_rows(&state, &mut out);
        }
        out.into_iter().map(|row| Entry { height: self.height_of(&state, &row), row }).collect()
    }

    fn review_rows(&self, state: &State, review: &Review, out: &mut Vec<Row>) {
        match &review.state {
            ReviewState::Loading => out.push(Row::Note("Looking for leftovers\u{2026}".to_owned(), false)),
            ReviewState::Confirm(title, text) => {
                out.push(Row::Notice {
                    title: title.clone(),
                    text: text.clone(),
                    lock: review.found.iter().any(|f| f.selected && f.locked),
                });
            }
            ReviewState::Removing => out.push(Row::Note("Moving to the Trash\u{2026}".to_owned(), false)),
            ReviewState::Report(report) => self.report_rows(state, report, true, out),
            ReviewState::Ready => {
                if review.running {
                    out.push(Row::Quit(format!("{} is open. Quit it before removing it.", review.app.name)));
                }
                if review.app.from_store {
                    out.push(Row::Note("From the Mac App Store.".to_owned(), false));
                }
                for class in CLASSES {
                    if !review.found.iter().any(|f| f.class == class) {
                        continue;
                    }
                    out.push(Row::Card(CardId::Class(class)));
                    if class == Class::App
                        && let Some(why) = &review.app_note
                    {
                        out.push(Row::Note(format!("{why} Drag the app to the Trash in Finder instead."), true));
                    }
                }
                if review.found.iter().any(|f| f.locked && f.selected) {
                    out.push(Row::Note(
                        "A lock means macOS asks for your password once, after you confirm.".to_owned(),
                        false,
                    ));
                }
                if let Some(why) = &review.last_time {
                    out.push(Row::Note(format!("Last time: {why}"), true));
                }
                if review.found.len() == 1 && review.app_note.is_none() {
                    out.push(Row::Note("No leftover files were found.".to_owned(), false));
                }
                out.extend(review.skipped.protected_text("macOS").map(|t| Row::Note(t, false)));
                out.extend(review.skipped.text("macOS").map(|t| Row::Note(t, false)));
                let private = review.found.iter().filter(|f| f.private).count();
                if private > 0 || !review.skipped.dirs.is_empty() {
                    let why =
                        format!("Private items need Full Disk Access for {}, not a password.", native::program_name());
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
                out.extend(Category::ALL.iter().map(|c| Row::Preview(*c)));
            }
            ClutterState::Scanning(_) => out.extend(Category::ALL.iter().map(|c| Row::Preview(*c))),
            ClutterState::Confirm(title, text) => {
                out.push(Row::Notice {
                    title: title.clone(),
                    text: text.clone(),
                    lock: clutter.scan.selected_locked().0 > 0,
                });
            }
            ClutterState::Report(report) => self.report_rows(state, report, false, out),
            ClutterState::Removing | ClutterState::Results => {
                let scan = &clutter.scan;
                let removing = matches!(clutter.state, ClutterState::Removing);
                let mut any = false;
                for (cat, result) in scan.categories.iter().enumerate() {
                    let part = |r: &blankr_core::cleaner::CategoryResult| {
                        if state.job.is_empty() {
                            r.selected().0 > 0
                        } else {
                            r.items.iter().any(|i| state.job.contains(&i.path))
                        }
                    };
                    if result.items.is_empty() || (removing && !part(result)) {
                        continue;
                    }
                    any = true;
                    out.push(Row::Card(CardId::Category(result.category)));
                    let _ = cat;
                }
                if removing {
                    return;
                }
                if !any {
                    out.push(Row::Empty("All clean", "Nothing to clean right now."));
                }
                // Offered only where there is a folder that it would open.
                if let Some(text) = scan.skipped.text("macOS").filter(|_| !scan.skipped.dirs.is_empty()) {
                    self.access_rows(state, &text, Act::ScanSkipped, out);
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
                out.push(Row::Note(
                    format!(
                        "1. In System Settings, choose Privacy & Security, then Full Disk Access.\n2. Switch on \u{201c}{program}\u{201d}. If it is not in the list, press + and add it, or use Show in Finder and drag it in.\n3. Come back here and press I've turned it on."
                    ),
                    false,
                ));
                out.push(Row::Actions(vec![Act::OpenAccess, Act::ShowProgram]));
                out.push(Row::Actions(vec![Act::Enabled]));
            }
            Stage::Granted => {
                out.push(Row::Note(format!("Full Disk Access for {program} is on."), false));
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

    /// What was removed and what is still there: three kinds of card (done, needs your
    /// password, could not be removed), then the one thing that can help each.
    fn report_rows(&self, state: &State, report: &Report, with_title: bool, out: &mut Vec<Row>) {
        let summary = &report.summary;
        if with_title {
            out.push(Row::Title(summary.headline.clone()));
        }
        if !summary.removed.is_empty() {
            out.push(Row::Result(Kind::Done));
        }
        for kind in [Kind::Permission, Kind::AppManagement, Kind::Locked, Kind::Problem] {
            if report.still.iter().any(|f| Kind::of(&f.reason) == kind) {
                out.push(Row::Result(kind));
            }
        }
        // In Clutter the notes are the top row's tooltip instead.
        if with_title {
            out.extend(summary.notes.iter().map(|n| Row::Note(n.clone(), false)));
        }
        for fix in &summary.fixes {
            if fix.fix == Fix::FullDiskAccess {
                self.access_rows(state, &fix.why, Act::TryAgain, out);
            }
        }
        // Try again is for what a second go can help: not what waits for a permission. In
        // Clutter it is a button in the top row instead.
        if with_title && can_retry(report) {
            out.push(Row::Actions(vec![Act::TryAgain]));
        }
    }

    fn height_of(&self, state: &State, row: &Row) -> f64 {
        let h = match row {
            Row::Title(text) => wrapped(text, cw() - 8.0, 13.0).1 + 10.0,
            Row::Actions(_) => 34.0,
            Row::App(_) => 46.0,
            Row::Note(text, _) => wrapped(text, cw() - 8.0, 11.0).1 + 6.0,
            Row::Quit(text) => wrapped(text, cw() - 8.0, 12.0).1 + 38.0,
            Row::Preview(_) => PREVIEW,
            Row::Empty(..) => 112.0,
            Row::Notice { title, text, .. } => {
                16.0 + wrapped(title, cw() - 24.0, 14.0).1 + 8.0 + wrapped(text, cw() - 24.0, 11.5).1 + 14.0
            }
            Row::Card(id) => self.card_spec(state, *id).map_or(0.0, |s| s.height()),
            Row::Result(kind) => self.result_spec(state, *kind).map_or(0.0, |s| s.height()),
        };
        h + gap_of(state, row)
    }

    fn icon(&self, path: &std::path::Path) -> Option<Retained<NSImage>> {
        if let Some(icon) = self.icons.borrow().get(path) {
            return Some(icon.clone());
        }
        let icon = NSWorkspace::sharedWorkspace().iconForFile(&ns(path.to_str()?));
        self.icons.borrow_mut().insert(path.to_path_buf(), icon.clone());
        Some(icon)
    }

    // Cards

    /// A category of clutter, or a class of an app's leftovers, as a card.
    fn card_spec(&self, state: &State, id: CardId) -> Option<CardSpec> {
        let expanded = state.expanded.contains(&id);
        let busy = matches!(state.clutter.state, ClutterState::Removing);
        match id {
            CardId::Category(category) => {
                let scan = &state.clutter.scan;
                let result = scan.categories.iter().find(|c| c.category == category)?;
                let look = category_look(category);
                let subtitle = plural_items(result.items.len());
                let lock_total = result.items.iter().filter(|i| i.locked).count();
                let lock_ticked = if category.action() == Action::Trash { result.selected_locked().0 } else { 0 };
                let showing_all = state.more.contains(&id);
                let cap = if showing_all { SHOWN_ITEMS } else { FIRST_ITEMS };
                let total_items = result.items.len();
                let index = scan.categories.iter().position(|c| c.category == category)?;
                let items = result
                    .items
                    .iter()
                    .enumerate()
                    .take(cap)
                    .map(|(idx, item)| ItemSpec {
                        tag: item_tag(index, idx),
                        name: item.name.clone(),
                        detail: None,
                        size: format_size(item.size),
                        selected: item.selected,
                        lock: if item.locked { Lock::Password } else { Lock::None },
                        tickable: !busy,
                        is_dir: item.path.is_dir(),
                        path: item.path.clone(),
                    })
                    .collect();
                let hidden = total_items.saturating_sub(cap);
                Some(CardSpec {
                    id,
                    symbol: look.symbol,
                    tint: look.tint,
                    title: category.title().to_owned(),
                    subtitle,
                    size: format_size(result.total()),
                    share: scan.share_of(result),
                    tick: tick_state(result.tick()),
                    group_tag: GROUP_TAG + index as isize,
                    blurb: category.blurb().to_owned(),
                    expanded,
                    items,
                    hidden,
                    ticks_enabled: !busy && !result.items.is_empty(),
                    compact: true,
                    index,
                    lock_total,
                    lock_ticked,
                    busy,
                    more_label: (total_items > FIRST_ITEMS)
                        .then(|| if showing_all { "Show fewer".to_owned() } else { format!("Show all {total_items}") }),
                    showing_all,
                })
            }
            CardId::Class(class) => {
                let review = state.review.as_ref()?;
                let found: Vec<(usize, &Found)> =
                    review.found.iter().enumerate().filter(|(_, f)| f.class == class).collect();
                if found.is_empty() {
                    return None;
                }
                let look = class_look(class);
                let total: u64 = review.found.iter().map(|f| f.size).sum();
                let mine: u64 = found.iter().map(|(_, f)| f.size).sum();
                let ticked = found.iter().filter(|(_, f)| f.selected).count();
                let tickable = found.iter().filter(|(_, f)| !f.private).count();
                let tick = if ticked == 0 {
                    NSControlStateValueOff
                } else if ticked == tickable {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueMixed
                };
                let (title, blurb) = match class {
                    Class::App => ("Application", ""),
                    Class::Safe => ("Safe to remove", "Caches, logs and saved window state. Ticked for you."),
                    Class::Background => (
                        "Background services",
                        "These keep running for every user of this Mac. Not ticked: remove them only if the app is gone for good. They stop working at the next restart.",
                    ),
                    Class::MayHoldData => (
                        "May contain your data",
                        "These could hold your documents, accounts or settings. Not ticked: look before you tick.",
                    ),
                };
                let items = found
                    .iter()
                    .take(SHOWN_ITEMS)
                    .map(|(index, f)| {
                        let parent = f.path.parent().map(|p| tilde(&p.to_string_lossy())).unwrap_or_default();
                        ItemSpec {
                            tag: *index as isize,
                            name: f.name.clone(),
                            detail: Some(format!("{}  \u{b7}  {parent}", f.what)),
                            size: if f.private { "private".to_owned() } else { format_size(f.size) },
                            selected: f.selected,
                            lock: if f.private {
                                Lock::Private
                            } else if f.locked {
                                Lock::Password
                            } else {
                                Lock::None
                            },
                            tickable: !f.private,
                            is_dir: false,
                            path: f.path.clone(),
                        }
                    })
                    .collect();
                Some(CardSpec {
                    id,
                    symbol: look.symbol,
                    tint: look.tint,
                    title: title.to_owned(),
                    subtitle: plural_items(found.len()),
                    size: format_size(mine),
                    share: share(mine, total),
                    tick,
                    group_tag: REVIEW_GROUP_TAG + CLASSES.iter().position(|c| *c == class).unwrap_or(0) as isize,
                    blurb: blurb.to_owned(),
                    expanded,
                    items,
                    hidden: found.len().saturating_sub(SHOWN_ITEMS),
                    ticks_enabled: true,
                    compact: false,
                    index: 0,
                    lock_total: 0,
                    lock_ticked: 0,
                    busy: false,
                    more_label: None,
                    showing_all: false,
                })
            }
        }
    }

    /// The report on screen, if there is one.
    fn current_report<'a>(&self, state: &'a State) -> Option<&'a Report> {
        match (&state.review, state.section) {
            (Some(Review { state: ReviewState::Report(report), .. }), Section::Apps) => Some(report),
            _ => match &state.clutter.state {
                ClutterState::Report(report) => Some(report),
                _ => None,
            },
        }
    }

    /// One of the three result cards.
    fn result_spec(&self, state: &State, kind: Kind) -> Option<ResultSpec> {
        let report = self.current_report(state)?;
        let summary = &report.summary;
        let compact = state.section == Section::Clutter;
        match kind {
            Kind::Done => {
                let count = summary.removed.len() + summary.removed_more;
                let title = match (report.trashed, report.deleted) {
                    (0, d) if d > 0 => "Deleted from the Trash",
                    (t, 0) if t > 0 => "Moved to the Trash",
                    _ => "Removed",
                };
                let mut lines: Vec<ResultLine> = summary
                    .removed
                    .iter()
                    .map(|r| ResultLine {
                        name: r.clone(),
                        place: String::new(),
                        why: String::new(),
                        path: None,
                        offer: Offer::None,
                    })
                    .collect();
                if summary.removed_more > 0 {
                    lines.push(ResultLine {
                        name: format!("and {} more", summary.removed_more),
                        place: String::new(),
                        why: String::new(),
                        path: None,
                        offer: Offer::None,
                    });
                }
                let tip = if compact {
                    lines.iter().map(|l| l.name.as_str()).collect::<Vec<_>>().join("\n")
                } else {
                    String::new()
                };
                if compact {
                    lines.clear();
                }
                Some(ResultSpec {
                    kind,
                    title: title.to_owned(),
                    subtitle: format!("{} \u{b7} {}", plural_items(count), format_size(report.freed)),
                    note: String::new(),
                    lines,
                    button: None,
                    compact,
                    count,
                    tip,
                })
            }
            Kind::AppManagement => {
                let lines: Vec<ResultLine> = report
                    .still
                    .iter()
                    .filter(|f| Kind::of(&f.reason) == kind)
                    .take(FIRST_ITEMS)
                    .map(|f| ResultLine {
                        name: f.name(),
                        place: String::new(),
                        why: String::new(),
                        path: Some(f.path.clone()),
                        offer: Offer::None,
                    })
                    .collect();
                let count = report.still.iter().filter(|f| Kind::of(&f.reason) == kind).count();
                let tip = summary.fixes.iter().find(|x| x.fix == Fix::AppManagement).map(|x| x.why.clone());
                (count > 0).then(|| ResultSpec {
                    kind,
                    title: "Needs App Management".to_owned(),
                    subtitle: plural_items(count),
                    note: "macOS only lets apps you allow remove apps.".to_owned(),
                    lines,
                    button: None,
                    compact: true,
                    tip: tip.unwrap_or_default(),
                    count,
                })
            }
            Kind::Locked => {
                let lines: Vec<ResultLine> = report
                    .still
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| Kind::of(&f.reason) == kind)
                    .take(SHOWN_ITEMS)
                    .map(|(at, f)| ResultLine {
                        name: f.name(),
                        place: String::new(),
                        why: String::new(),
                        path: Some(f.path.clone()),
                        offer: if state.unlocking.as_ref() == Some(&f.path) {
                            Offer::Confirm(at)
                        } else {
                            Offer::Unlock(at)
                        },
                    })
                    .collect();
                let count = report.still.iter().filter(|f| Kind::of(&f.reason) == kind).count();
                let tip = summary.fixes.iter().find(|x| x.fix == Fix::Unlock).map(|x| x.why.clone());
                (count > 0).then(|| ResultSpec {
                    kind,
                    title: "Locked".to_owned(),
                    subtitle: plural_items(count),
                    note: "Their owner locked them, not macOS.".to_owned(),
                    lines,
                    button: None,
                    compact: true,
                    tip: tip.unwrap_or_default(),
                    count,
                })
            }
            Kind::Permission | Kind::Problem => {
                let wanted = |f: &&Failure| Kind::of(&f.reason) == kind;
                let failures: Vec<&Failure> = report.still.iter().filter(wanted).collect();
                if failures.is_empty() {
                    return None;
                }
                let mut lines: Vec<ResultLine> = failures
                    .iter()
                    .map(|f| ResultLine {
                        name: f.name(),
                        place: f.path.parent().map(|p| tilde(&p.to_string_lossy())).unwrap_or_default(),
                        why: if kind == Kind::Problem { f.reason.text(Os::Mac) } else { String::new() },
                        path: Some(f.path.clone()),
                        offer: Offer::None,
                    })
                    .collect();
                if compact && lines.len() > FIRST_ITEMS {
                    let more = lines.len() - FIRST_ITEMS;
                    lines.truncate(FIRST_ITEMS);
                    lines.push(ResultLine {
                        name: format!("and {more} more"),
                        place: String::new(),
                        why: String::new(),
                        path: None,
                        offer: Offer::None,
                    });
                }
                let (title, note, button) = if kind == Kind::Permission {
                    let why = summary.fixes.iter().find(|x| x.fix == Fix::Password).map(|x| x.why.clone());
                    ("Needs your password", why.unwrap_or_default(), Some(Act::Password))
                } else {
                    ("Could not be removed", String::new(), None)
                };
                let tip = if compact { note.clone() } else { String::new() };
                let (note, button) = if compact { (String::new(), None) } else { (note, button) };
                Some(ResultSpec {
                    kind,
                    title: title.to_owned(),
                    subtitle: plural_items(failures.len()),
                    note,
                    lines,
                    button,
                    compact,
                    count: failures.len(),
                    tip,
                })
            }
        }
    }

    fn row_view(&self, row: usize) -> Option<Retained<NSView>> {
        // SAFETY: AppKit's weight constants.
        let (regular, medium, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightMedium, NSFontWeightSemibold) };
        let state = self.state.borrow();
        let entry = state.entries.get(row)?;
        let height = entry.height - gap_of(&state, &entry.row);
        let cell = Backdrop::new(None, &[]);
        cell.setFrame(rect(0.0, 0.0, cw(), entry.height));
        match &entry.row {
            Row::Card(id) => {
                let spec = self.card_spec(&state, *id)?;
                if spec.compact {
                    self.build_category(&cell, &spec);
                } else {
                    self.build_card(&cell, &spec);
                }
            }
            Row::Result(kind) => {
                let spec = self.result_spec(&state, *kind)?;
                self.build_result(&cell, &spec);
            }
            Row::Preview(category) => {
                let card = Card::new(cw(), height, Tone::Plain);
                cell.addSubview(&card);
                let look = category_look(*category);
                self.chip(&card, look.symbol, &look.tint, 10.0, (height - CHIP) / 2.0);
                let name = label(category.title(), &font(12.5, medium), &NSColor::labelColor());
                name.setFrame(rect(NAME_X, (height - 16.0) / 2.0, cw() - NAME_X - 40.0, 16.0));
                card.addSubview(&name);
                card.setToolTip(Some(&ns(category.blurb())));
                // While scanning: a check for what is read, a spinner for what is being read.
                if let ClutterState::Scanning(current) = &state.clutter.state {
                    let at = |c: &Category| Category::ALL.iter().position(|x| x == c);
                    let (me, now) = (at(category), current.as_ref().and_then(at));
                    if let (Some(me), Some(now)) = (me, now) {
                        if me < now {
                            let tick = NSImageView::new(mtm());
                            tick.setImage(
                                cards::tinted("checkmark.circle.fill", 14.0, &NSColor::systemGreenColor()).as_deref(),
                            );
                            tick.setFrame(rect(cw() - 28.0, (height - 18.0) / 2.0, 18.0, 18.0));
                            card.addSubview(&tick);
                        } else if me == now {
                            let spin = NSProgressIndicator::new(mtm());
                            spin.setStyle(NSProgressIndicatorStyle::Spinning);
                            spin.setControlSize(NSControlSize::Small);
                            spin.setIndeterminate(true);
                            spin.setFrame(rect(cw() - 28.0, (height - 16.0) / 2.0, 16.0, 16.0));
                            if !reduce_motion() {
                                // SAFETY: plain AppKit call on the main thread.
                                unsafe { spin.startAnimation(None) };
                            }
                            card.addSubview(&spin);
                        }
                    }
                }
            }
            Row::Notice { title, text, lock } => {
                let _ = lock;
                let card = Card::new(cw(), height, Tone::Plain);
                cell.addSubview(&card);
                let head = wrapped(title, cw() - 24.0, 14.0);
                head.0.setFont(Some(&font(14.0, semibold)));
                head.0.setTextColor(Some(&NSColor::labelColor()));
                head.0.setFrame(rect(12.0, 12.0, cw() - 24.0, head.1));
                card.addSubview(&head.0);
                let body = wrapped(text, cw() - 24.0, 11.5);
                body.0.setFrame(rect(12.0, 12.0 + head.1 + 8.0, cw() - 24.0, body.1));
                card.addSubview(&body.0);
            }
            Row::Empty(title, line) => {
                let mark = NSImageView::new(mtm());
                mark.setImage(cards::tinted("checkmark.circle.fill", 34.0, &NSColor::systemGreenColor()).as_deref());
                mark.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
                mark.setFrame(rect((cw() - 40.0) / 2.0, 16.0, 40.0, 40.0));
                cell.addSubview(&mark);
                let head = label(title, &font(14.0, semibold), &NSColor::labelColor());
                head.setAlignment(NSTextAlignment::Center);
                head.setFrame(rect(0.0, 64.0, cw(), 18.0));
                cell.addSubview(&head);
                let sub = label(line, &font(11.0, regular), &NSColor::secondaryLabelColor());
                sub.setAlignment(NSTextAlignment::Center);
                sub.setFrame(rect(0.0, 84.0, cw(), 15.0));
                cell.addSubview(&sub);
            }
            Row::Title(text) => {
                let (field, h) = wrapped(text, cw() - 8.0, 13.0);
                field.setFont(Some(&font(13.0, semibold)));
                field.setTextColor(Some(&NSColor::labelColor()));
                field.setFrame(rect(4.0, 4.0, cw() - 8.0, h));
                cell.addSubview(&field);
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
                let (field, h) = wrapped(text, cw() - 8.0, 11.0);
                field.setTextColor(Some(&color));
                field.setFrame(rect(4.0, 2.0, cw() - 8.0, h));
                cell.addSubview(&field);
            }
            Row::Quit(text) => {
                let (field, h) = wrapped(text, cw() - 8.0, 12.0);
                field.setTextColor(Some(&NSColor::systemOrangeColor()));
                field.setFrame(rect(4.0, 4.0, cw() - 8.0, h));
                cell.addSubview(&field);
                let quit = button("Quit app", sel!(blankrQuit:), &self.list);
                quit.setFrame(rect(4.0, h + 8.0, 84.0, 24.0));
                cell.addSubview(&quit);
            }
            Row::App(index) => {
                let app = state.apps.get(*index)?;
                let card = Card::new(cw(), height, Tone::Plain);
                cell.addSubview(&card);
                let picture = self.icon_for(&app.info);
                let image = NSImageView::new(mtm());
                image.setImage(picture.as_deref());
                image.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
                image.setFrame(rect(10.0, 7.0, 32.0, 32.0));
                card.addSubview(&image);
                let name = label(&app.info.name, &font(13.0, medium), &NSColor::labelColor());
                name.setFrame(rect(52.0, 7.0, cw() - 150.0, 17.0));
                card.addSubview(&name);
                let mut detail: Vec<String> = Vec::new();
                detail.extend(app.info.version.clone());
                if app.info.from_store {
                    detail.push("Mac App Store".to_owned());
                }
                let sub = label(&detail.join("  \u{b7}  "), &font(10.5, regular), &NSColor::secondaryLabelColor());
                sub.setFrame(rect(52.0, 25.0, cw() - 150.0, 14.0));
                card.addSubview(&sub);
                let size = match app.size {
                    Some(bytes) => format_size(bytes),
                    None => "\u{2026}".to_owned(),
                };
                let size = label(&size, &font(12.0, medium), &NSColor::secondaryLabelColor());
                size.setAlignment(NSTextAlignment::Right);
                size.setFrame(rect(cw() - 96.0, 15.0, 66.0, 16.0));
                card.addSubview(&size);
                let more = label("\u{203a}", &font(15.0, medium), &NSColor::tertiaryLabelColor());
                more.setFrame(rect(cw() - 22.0, 13.0, 12.0, 18.0));
                card.addSubview(&more);
                cell.setAccessibilityLabel(Some(&ns(&format!(
                    "{}, {}",
                    app.info.name,
                    app.size.map_or_else(String::new, format_size)
                ))));
            }
        }
        Some(Retained::into_super(cell))
    }

    /// A tinted rounded square with a symbol in it.
    fn badge(&self, card: &Card, name: &str, tint: &NSColor, x: f64, y: f64) {
        let tile = Card::tile(28.0, tint.colorWithAlphaComponent(0.16));
        tile.setFrame(rect(x, y, 28.0, 28.0));
        card.addSubview(&tile);
        let image = NSImageView::new(mtm());
        image.setImage(cards::tinted(name, 14.0, tint).as_deref());
        image.setFrame(rect(x + 5.0, y + 5.0, 18.0, 18.0));
        card.addSubview(&image);
    }

    /// A tinted rounded square with a symbol in it: the Clutter section's one icon style.
    fn chip(&self, card: &Card, name: &str, tint: &NSColor, x: f64, y: f64) {
        let tile = Card::tile(CHIP, tint.colorWithAlphaComponent(0.16));
        tile.setFrame(rect(x, y, CHIP, CHIP));
        card.addSubview(&tile);
        let image = NSImageView::new(mtm());
        image.setImage(cards::tinted(name, 13.0, tint).as_deref());
        image.setFrame(rect(x + 4.0, y + 4.0, CHIP - 8.0, CHIP - 8.0));
        card.addSubview(&image);
    }

    /// A category or class: header (tick, symbol, name, count, size, share bar, disclosure)
    /// and, when open, its explanation and its items.
    fn build_card(&self, cell: &Backdrop, spec: &CardSpec) {
        // SAFETY: AppKit's weight constants.
        let (regular, medium, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightMedium, NSFontWeightSemibold) };
        let height = spec.height();
        let card = Card::new(cw(), height, Tone::Plain);
        cell.addSubview(&card);
        let head = spec.head_height();
        // The whole header opens and closes the card; the tick sits on top of it.
        let disclose = NSButton::new(mtm());
        disclose.setTitle(&ns(""));
        disclose.setBordered(false);
        disclose.setTag(spec.id.tag());
        // SAFETY: the list implements the action and lives as long as the button.
        unsafe {
            disclose.setTarget(Some(&self.list));
            disclose.setAction(Some(sel!(blankrDisclose:)));
        }
        disclose.setFrame(rect(0.0, 0.0, cw(), head));
        disclose.setAccessibilityLabel(Some(&ns(&format!(
            "{}, {}. {}",
            spec.title,
            spec.size,
            if spec.expanded { "Hide items" } else { "Show items" }
        ))));
        card.addSubview(&disclose);
        let check = self.checkbox(spec.group_tag, spec.tick, true);
        check.setFrame(rect(10.0, 12.0, 18.0, 18.0));
        check.setEnabled(spec.ticks_enabled);
        check.setAccessibilityLabel(Some(&ns(&format!("Select {}", spec.title))));
        card.addSubview(&check);
        self.badge(&card, spec.symbol, &spec.tint, 34.0, 8.0);
        let left = 70.0;
        let name = label(&spec.title, &font(13.0, semibold), &NSColor::labelColor());
        name.setFrame(rect(left, 7.0, cw() - left - 96.0, 17.0));
        card.addSubview(&name);
        let sub = label(&spec.subtitle, &font(10.5, regular), &NSColor::secondaryLabelColor());
        sub.setFrame(rect(left, 24.0, cw() - left - 96.0, 14.0));
        card.addSubview(&sub);
        let size = label(&spec.size, &font(13.0, medium), &NSColor::labelColor());
        size.setAlignment(NSTextAlignment::Right);
        size.setFrame(rect(cw() - 90.0, 7.0, 62.0, 17.0));
        card.addSubview(&size);
        let percent =
            label(&format!("{:.0}%", spec.share * 100.0), &font(10.5, regular), &NSColor::tertiaryLabelColor());
        percent.setAlignment(NSTextAlignment::Right);
        percent.setFrame(rect(cw() - 90.0, 24.0, 62.0, 14.0));
        card.addSubview(&percent);
        let chevron = NSImageView::new(mtm());
        chevron.setImage(cards::plain(if spec.expanded { "chevron.down" } else { "chevron.right" }, 10.0).as_deref());
        chevron.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
        chevron.setFrame(rect(cw() - 24.0, 14.0, 14.0, 14.0));
        card.addSubview(&chevron);
        let bar = Bar::new(cw() - left - 14.0, spec.share, spec.tint.clone());
        bar.setFrame(rect(left, 44.0, cw() - left - 14.0, 4.0));
        card.addSubview(&bar);
        if !spec.expanded {
            return;
        }
        let mut y = head + 2.0;
        if !spec.blurb.is_empty() {
            let (field, h) = wrapped(&spec.blurb, cw() - 28.0, 10.5);
            field.setFrame(rect(14.0, y, cw() - 28.0, h));
            card.addSubview(&field);
            y += h + 6.0;
        }
        for item in &spec.items {
            let h = item.height();
            let line = Backdrop::new(None, &[Edge::Top]);
            line.setFrame(rect(10.0, y, cw() - 20.0, h));
            card.addSubview(&line);
            let check = self.checkbox(item.tag, isize::from(item.selected), false);
            check.setFrame(rect(2.0, (h - 18.0) / 2.0, 18.0, 18.0));
            check.setEnabled(item.tickable);
            check.setAccessibilityLabel(Some(&ns(&format!("Select {}", item.name))));
            line.addSubview(&check);
            let icon = NSImageView::new(mtm());
            icon.setImage(self.icon(&item.path).as_deref());
            icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            icon.setFrame(rect(26.0, (h - 18.0) / 2.0, 18.0, 18.0));
            line.addSubview(&icon);
            let right = 56.0 + if item.lock != Lock::None { 16.0 } else { 0.0 };
            let name = label(&item.name, &font(12.0, regular), &NSColor::labelColor());
            name.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
            let top = if item.detail.is_some() { 5.0 } else { (h - 16.0) / 2.0 };
            name.setFrame(rect(52.0, top, cw() - 20.0 - 52.0 - right - 24.0, 16.0));
            line.addSubview(&name);
            if let Some(detail) = &item.detail {
                let sub = label(detail, &font(10.0, regular), &NSColor::secondaryLabelColor());
                sub.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
                sub.setFrame(rect(52.0, 22.0, cw() - 20.0 - 52.0 - right - 24.0, 13.0));
                line.addSubview(&sub);
            }
            let size = label(&item.size, &font(11.0, regular), &NSColor::secondaryLabelColor());
            size.setAlignment(NSTextAlignment::Right);
            size.setFrame(rect(cw() - 20.0 - 24.0 - 60.0, (h - 15.0) / 2.0, 58.0, 15.0));
            line.addSubview(&size);
            if item.lock != Lock::None {
                let lock = NSImageView::new(mtm());
                // Orange where the password opens it; grey where it would not.
                let colour = if item.lock == Lock::Password {
                    NSColor::systemOrangeColor()
                } else {
                    NSColor::tertiaryLabelColor()
                };
                lock.setImage(cards::tinted("lock.fill", 10.0, &colour).as_deref());
                lock.setFrame(rect(cw() - 20.0 - 24.0 - 60.0 - 16.0, (h - 12.0) / 2.0, 12.0, 12.0));
                let tip = if item.lock == Lock::Password {
                    "Belongs to another user or the administrator. macOS will ask for your password or Touch ID."
                } else {
                    "macOS keeps this private. It needs Full Disk Access; a password does not help."
                };
                lock.setToolTip(Some(&ns(tip)));
                lock.setAccessibilityLabel(Some(&ns(tip)));
                line.addSubview(&lock);
            }
            self.reveal_button(&line, item.tag, cw() - 20.0 - 22.0, (h - 20.0) / 2.0);
            line.setToolTip(Some(&ns(&item.path.to_string_lossy())));
            y += h;
        }
        if spec.hidden > 0 {
            let note = label(
                &format!("and {} smaller items. They are included when you tick the whole card.", spec.hidden),
                &font(10.5, regular),
                &NSColor::tertiaryLabelColor(),
            );
            note.setFrame(rect(14.0, y + 4.0, cw() - 28.0, 14.0));
            card.addSubview(&note);
        }
    }

    /// A category in the Clutter section, on one compact row: symbol, name and count, a bar
    /// for its share, size, a lock button when something needs the password, the tick and
    /// the disclosure. Opened, it lists the first few items (the rest on "Show all").
    /// Columns are measured from the right edge, so every row lines up.
    fn build_category(&self, cell: &Backdrop, spec: &CardSpec) {
        // SAFETY: AppKit's weight constants.
        let (regular, medium, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightMedium, NSFontWeightSemibold) };
        let w = cw();
        let (size_x, lock_x, tick_x, chevron_x) = (w - 134.0, w - 72.0, w - 46.0, w - 24.0);
        let card = Card::new(w, spec.height(), Tone::Plain);
        cell.addSubview(&card);
        // The whole header opens and closes the category; the controls sit on top of it.
        let disclose = NSButton::new(mtm());
        disclose.setTitle(&ns(""));
        disclose.setBordered(false);
        disclose.setTag(spec.id.tag());
        // SAFETY: the list implements the action and lives as long as the button.
        unsafe {
            disclose.setTarget(Some(&self.list));
            disclose.setAction(Some(sel!(blankrDisclose:)));
        }
        disclose.setFrame(rect(0.0, 0.0, w, HEAD));
        let mut said = format!("{}, {}, {}", spec.title, spec.subtitle, spec.size);
        if spec.lock_total > 0 {
            said.push_str(&format!(", {} need your password", spec.lock_total));
        }
        disclose.setAccessibilityLabel(Some(&ns(&format!(
            "{said}. {}",
            if spec.expanded { "Hide items" } else { "Show items" }
        ))));
        disclose.setToolTip(Some(&ns(&spec.blurb)));
        card.addSubview(&disclose);
        self.chip(&card, spec.symbol, &spec.tint, 10.0, (HEAD - CHIP) / 2.0);
        let name = label(&spec.title, &font(12.5, semibold), &NSColor::labelColor());
        name.setFrame(rect(NAME_X, 5.0, size_x - 2.0 - NAME_X, 16.0));
        card.addSubview(&name);
        let count = label(&spec.subtitle, &font(10.5, regular), &NSColor::secondaryLabelColor());
        count.setFrame(rect(NAME_X, 22.0, 64.0, 13.0));
        card.addSubview(&count);
        let bar_x = NAME_X + 70.0;
        let bar = Bar::new((size_x - 8.0 - bar_x).max(20.0), spec.share, spec.tint.clone());
        bar.setFrame(rect(bar_x, 26.5, (size_x - 8.0 - bar_x).max(20.0), 4.0));
        card.addSubview(&bar);
        let size = label(&spec.size, &cards::digits(12.5, medium), &NSColor::labelColor());
        size.setAlignment(NSTextAlignment::Right);
        size.setFrame(rect(size_x, (HEAD - 16.0) / 2.0, 56.0, 16.0));
        card.addSubview(&size);
        if spec.lock_total > 0 {
            self.lock_button(&card, lock_x, (HEAD - 22.0) / 2.0, spec.index as isize, spec.lock_ticked, !spec.busy);
        }
        let check = self.checkbox(spec.group_tag, spec.tick, true);
        check.setFrame(rect(tick_x, (HEAD - 18.0) / 2.0, 18.0, 18.0));
        check.setEnabled(spec.ticks_enabled);
        check.setAccessibilityLabel(Some(&ns(&format!("Select {}", spec.title))));
        card.addSubview(&check);
        let chevron = NSImageView::new(mtm());
        chevron.setImage(cards::plain(if spec.expanded { "chevron.down" } else { "chevron.right" }, 10.0).as_deref());
        chevron.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
        chevron.setFrame(rect(chevron_x, (HEAD - 14.0) / 2.0, 14.0, 14.0));
        card.addSubview(&chevron);
        if !spec.expanded {
            return;
        }
        let mut y = HEAD;
        for item in &spec.items {
            let line = Backdrop::new(None, &[Edge::Top]);
            line.setFrame(rect(10.0, y, w - 20.0, ROW));
            card.addSubview(&line);
            let tint = if item.tickable { NSColor::secondaryLabelColor() } else { NSColor::tertiaryLabelColor() };
            let icon = NSImageView::new(mtm());
            icon.setImage(cards::plain(if item.is_dir { "folder.fill" } else { "doc.fill" }, 11.0).as_deref());
            icon.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
            icon.setFrame(rect(10.0 + (CHIP - 16.0) / 2.0, y + (ROW - 16.0) / 2.0, 16.0, 16.0));
            card.addSubview(&icon);
            let name = label(&item.name, &font(12.0, regular), &NSColor::labelColor());
            name.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
            name.setFrame(rect(NAME_X, y + (ROW - 16.0) / 2.0, size_x - 6.0 - NAME_X, 16.0));
            name.setToolTip(Some(&ns(&item.path.to_string_lossy())));
            card.addSubview(&name);
            let size = label(&item.size, &cards::digits(11.5, regular), &tint);
            size.setAlignment(NSTextAlignment::Right);
            size.setFrame(rect(size_x, y + (ROW - 15.0) / 2.0, 56.0, 15.0));
            card.addSubview(&size);
            if item.lock != Lock::None {
                let (tint, tip) = if item.lock == Lock::Password {
                    (NSColor::systemOrangeColor(), "Needs your Mac password")
                } else {
                    (NSColor::tertiaryLabelColor(), "Private to macOS. Needs Full Disk Access.")
                };
                let lock = NSImageView::new(mtm());
                lock.setImage(cards::tinted("lock.fill", 10.0, &tint).as_deref());
                lock.setFrame(rect(lock_x + 5.0, y + (ROW - 12.0) / 2.0, 12.0, 12.0));
                lock.setToolTip(Some(&ns(tip)));
                lock.setAccessibilityLabel(Some(&ns(tip)));
                card.addSubview(&lock);
            }
            let check = self.checkbox(item.tag, isize::from(item.selected), false);
            check.setFrame(rect(tick_x, y + (ROW - 18.0) / 2.0, 18.0, 18.0));
            check.setEnabled(item.tickable);
            check.setAccessibilityLabel(Some(&ns(&format!("Select {}", item.name))));
            card.addSubview(&check);
            self.reveal_button(&card, item.tag, chevron_x - 3.0, y + (ROW - 20.0) / 2.0);
            y += ROW;
        }
        if let Some(text) = &spec.more_label {
            let more = button(text, sel!(blankrMore:), &self.list);
            more.setBordered(false);
            more.setTag(spec.id.tag());
            more.setAlignment(NSTextAlignment::Left);
            more.setFrame(rect(NAME_X - 6.0, y + 1.0, 130.0, 22.0));
            card.addSubview(&more);
            y += 24.0;
        }
        if spec.showing_all && spec.hidden > 0 {
            let note = label(
                &format!("+{} smaller items, included when the category is ticked", spec.hidden),
                &font(10.5, regular),
                &NSColor::tertiaryLabelColor(),
            );
            note.setFrame(rect(NAME_X, y + 2.0, w - NAME_X - 14.0, 14.0));
            card.addSubview(&note);
        }
    }

    /// The small amber lock button of a row (a category, or a card of results): a lock
    /// with a shield on a soft tile, and the number of items it will remove on a badge.
    fn lock_button(&self, card: &Card, x: f64, y: f64, tag: isize, count: usize, enabled: bool) {
        let tile = Card::tile(22.0, NSColor::systemOrangeColor().colorWithAlphaComponent(0.16));
        tile.setFrame(rect(x, y, 22.0, 22.0));
        card.addSubview(&tile);
        let button =
            icon_button("lock.shield", 12.0, Some(&NSColor::systemOrangeColor()), Some(sel!(blankrLock:)), &self.list);
        button.setTag(tag);
        button.setEnabled(enabled && count > 0);
        button.setToolTip(Some(&ns(PASSWORD_TIP)));
        button.setAccessibilityLabel(Some(&ns(PASSWORD_TIP)));
        button.setAccessibilityIdentifier(Some(&ns(&format!("cleaner-password-{tag}"))));
        button.setFrame(rect(x, y, 22.0, 22.0));
        card.addSubview(&button);
        if count > 0 {
            let text = if count > 99 { "99+".to_owned() } else { count.to_string() };
            let width = if text.len() > 1 { 17.0 } else { 13.0 };
            let badge = Card::tile(13.0, NSColor::systemOrangeColor());
            badge.setFrame(rect(x + 22.0 - width + 4.0, y - 4.0, width, 13.0));
            let number = label(&text, &font(8.5, unsafe { NSFontWeightSemibold }), &NSColor::whiteColor());
            number.setAlignment(NSTextAlignment::Center);
            number.setFrame(rect(0.0, 0.0, width, 12.5));
            badge.addSubview(&number);
            card.addSubview(&badge);
        }
    }

    /// A result card in the Clutter section: one header row (symbol, title, count and size)
    /// and, for what remains, a short list. Needs-password results carry the lock button.
    fn build_result_compact(&self, cell: &Backdrop, spec: &ResultSpec) {
        // SAFETY: AppKit's weight constants.
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
        let w = cw();
        let tone = match spec.kind {
            Kind::Done => Tone::Good,
            Kind::Permission | Kind::AppManagement | Kind::Locked => Tone::Permission,
            Kind::Problem => Tone::Problem,
        };
        let card = Card::new(w, spec.height(), tone);
        cell.addSubview(&card);
        let (symbol, said) = match spec.kind {
            Kind::Done => ("checkmark.circle.fill", "Done"),
            Kind::Permission => ("lock.fill", "Needs permission"),
            Kind::AppManagement => ("hand.raised.fill", "Needs App Management"),
            Kind::Locked => ("lock.fill", "Locked"),
            Kind::Problem => ("exclamationmark.circle.fill", "Could not be removed"),
        };
        let icon = NSImageView::new(mtm());
        icon.setImage(cards::tinted(symbol, 15.0, &tone.color()).as_deref());
        icon.setFrame(rect(10.0, (RESULT_HEAD - 20.0) / 2.0, 20.0, 20.0));
        icon.setAccessibilityLabel(Some(&ns(said)));
        card.addSubview(&icon);
        let lock = spec.kind == Kind::Permission;
        let right = if lock { w - 12.0 - 30.0 } else { w - 12.0 };
        let sub = label(&spec.subtitle, &cards::digits(11.0, regular), &NSColor::secondaryLabelColor());
        sub.setAlignment(NSTextAlignment::Right);
        sub.setFrame(rect(right - 110.0, (RESULT_HEAD - 14.0) / 2.0, 110.0, 14.0));
        card.addSubview(&sub);
        let title = label(&spec.title, &font(13.0, semibold), &NSColor::labelColor());
        title.setFrame(rect(NAME_X - 10.0 + 4.0, (RESULT_HEAD - 16.0) / 2.0, right - 114.0 - NAME_X, 16.0));
        card.addSubview(&title);
        if !spec.tip.is_empty() {
            card.setToolTip(Some(&ns(&spec.tip)));
        }
        if lock {
            self.lock_button(&card, w - 34.0, (RESULT_HEAD - 22.0) / 2.0, -1, spec.count, true);
        }
        let mut y = RESULT_HEAD;
        if !spec.note.is_empty() {
            let caption = label(&spec.note, &font(10.5, regular), &NSColor::secondaryLabelColor());
            caption.setFrame(rect(NAME_X - 6.0, y - 3.0, w - NAME_X - 6.0, 14.0));
            if !spec.tip.is_empty() {
                caption.setToolTip(Some(&ns(&spec.tip)));
            }
            card.addSubview(&caption);
            y += 18.0;
        }
        for line in &spec.lines {
            let h = spec.line_height(line);
            let row = Backdrop::new(None, &[Edge::Top]);
            row.setFrame(rect(10.0, y, w - 20.0, h));
            card.addSubview(&row);
            let name = label(&line.name, &font(12.0, regular), &NSColor::labelColor());
            name.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
            let narrow = matches!(line.offer, Offer::Unlock(_));
            let name_width = w - NAME_X - 20.0 - if narrow { UNLOCK_WIDTH } else { 0.0 };
            name.setFrame(rect(NAME_X - 6.0, y + if narrow { 6.0 } else { 4.0 }, name_width, 16.0));
            card.addSubview(&name);
            match line.offer {
                Offer::Unlock(at) => {
                    let unlock = button("Unlock and remove", sel!(blankrUnlock:), &self.list);
                    unlock.setTag(at as isize);
                    unlock.setAccessibilityLabel(Some(&ns(&format!("Unlock and remove {}", line.name))));
                    unlock.setFrame(rect(w - 10.0 - UNLOCK_WIDTH, y + 3.0, UNLOCK_WIDTH, 22.0));
                    card.addSubview(&unlock);
                }
                Offer::Confirm(at) => {
                    let ask = label("Unlock and move to Trash?", &font(10.5, semibold), &tone.color());
                    ask.setFrame(rect(NAME_X - 6.0, y + 28.0, w - NAME_X - 12.0 - 136.0, 14.0));
                    ask.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
                    card.addSubview(&ask);
                    let cancel = button("Cancel", sel!(blankrUnlockCancel:), &self.list);
                    cancel.setFrame(rect(w - 10.0 - 66.0 - 62.0, y + 24.0, 60.0, 22.0));
                    card.addSubview(&cancel);
                    let go = button("Unlock", sel!(blankrUnlockGo:), &self.list);
                    go.setTag(at as isize);
                    go.setHasDestructiveAction(true);
                    go.setAccessibilityLabel(Some(&ns(&format!("Confirm: unlock and remove {}", line.name))));
                    go.setFrame(rect(w - 10.0 - 66.0, y + 24.0, 66.0, 22.0));
                    card.addSubview(&go);
                }
                Offer::None => {}
            }
            if !line.why.is_empty() {
                let why = label(&line.why, &font(10.5, regular), &NSColor::secondaryLabelColor());
                why.setFrame(rect(NAME_X - 6.0, y + 20.0, w - NAME_X - 20.0, 13.0));
                why.setToolTip(Some(&ns(&line.why)));
                card.addSubview(&why);
            }
            if let Some(path) = &line.path {
                name.setToolTip(Some(&ns(&path.to_string_lossy())));
            }
            y += h;
        }
        if spec.kind == Kind::AppManagement {
            let settings = button("Open Settings", sel!(blankrSettings:), &self.list);
            settings.setFrame(rect(NAME_X - 6.0, y + 4.0, 104.0, 22.0));
            card.addSubview(&settings);
            let retry = button(Act::TryAgain.label(), sel!(blankrAct:), &self.list);
            retry.setTag(Act::ALL.iter().position(|a| *a == Act::TryAgain).unwrap_or(0) as isize);
            retry.setFrame(rect(NAME_X - 6.0 + 110.0, y + 4.0, 78.0, 22.0));
            card.addSubview(&retry);
        }
    }

    /// A result card: success (green), needs permission (amber, with its button) or could
    /// not be removed (red, with the reason under each item).
    fn build_result(&self, cell: &Backdrop, spec: &ResultSpec) {
        if spec.compact {
            return self.build_result_compact(cell, spec);
        }
        // SAFETY: AppKit's weight constants.
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
        let height = spec.height();
        let tone = match spec.kind {
            Kind::Done => Tone::Good,
            Kind::Permission | Kind::AppManagement | Kind::Locked => Tone::Permission,
            Kind::Problem => Tone::Problem,
        };
        let card = Card::new(cw(), height, tone);
        cell.addSubview(&card);
        let tint = tone.color();
        let symbol = match spec.kind {
            Kind::Done => "checkmark.circle.fill",
            Kind::Permission | Kind::AppManagement | Kind::Locked => "lock.fill",
            Kind::Problem => "exclamationmark.triangle.fill",
        };
        let icon = NSImageView::new(mtm());
        icon.setImage(cards::tinted(symbol, 18.0, &tint).as_deref());
        icon.setFrame(rect(12.0, 10.0, 24.0, 24.0));
        icon.setAccessibilityLabel(Some(&ns(match spec.kind {
            Kind::Done => "Done",
            Kind::Permission | Kind::AppManagement | Kind::Locked => "Needs permission",
            Kind::Problem => "Could not be removed",
        })));
        card.addSubview(&icon);
        let title = label(&spec.title, &font(13.0, semibold), &NSColor::labelColor());
        title.setFrame(rect(46.0, 8.0, cw() - 60.0, 17.0));
        card.addSubview(&title);
        let sub = label(&spec.subtitle, &font(10.5, regular), &NSColor::secondaryLabelColor());
        sub.setFrame(rect(46.0, 25.0, cw() - 60.0, 14.0));
        card.addSubview(&sub);
        let mut y = 48.0;
        if !spec.note.is_empty() {
            let (field, h) = wrapped(&spec.note, cw() - 28.0, 10.5);
            field.setFrame(rect(14.0, y, cw() - 28.0, h));
            card.addSubview(&field);
            y += h + 6.0;
        }
        for line in &spec.lines {
            let h = spec.line_height(line);
            let row = Backdrop::new(None, &[Edge::Top]);
            row.setFrame(rect(10.0, y, cw() - 20.0, h));
            card.addSubview(&row);
            let name = label(&line.name, &font(12.0, regular), &NSColor::labelColor());
            name.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
            name.setFrame(rect(4.0, 4.0, cw() - 20.0 - 8.0, 16.0));
            row.addSubview(&name);
            let mut at = 21.0;
            if !line.place.is_empty() {
                let place = label(&line.place, &font(10.0, regular), &NSColor::tertiaryLabelColor());
                place.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
                place.setFrame(rect(4.0, at, cw() - 20.0 - 8.0, 13.0));
                row.addSubview(&place);
                at += 15.0;
            }
            if !line.why.is_empty() {
                let (reason, rh) = wrapped(&line.why, cw() - 28.0, 10.5);
                reason.setTextColor(Some(&NSColor::secondaryLabelColor()));
                reason.setFrame(rect(4.0, at, cw() - 28.0, rh));
                row.addSubview(&reason);
            }
            if let Some(path) = &line.path {
                row.setToolTip(Some(&ns(&path.to_string_lossy())));
            }
            y += h;
        }
        if let Some(act) = spec.button {
            let index = Act::ALL.iter().position(|a| *a == act).unwrap_or(0);
            let button = button(act.label(), sel!(blankrAct:), &self.list);
            button.setTag(index as isize);
            button.setFrame(rect(12.0, y + 6.0, 22.0 + 6.4 * act.label().chars().count() as f64, 24.0));
            card.addSubview(&button);
        }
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

    fn reveal_button(&self, cell: &NSView, tag: isize, x: f64, y: f64) {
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
        button.setAccessibilityLabel(Some(&ns("Show in Finder")));
        button.setFrame(rect(x, y, 20.0, 20.0));
        cell.addSubview(&button);
    }
}

/// How a locked item is marked.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lock {
    None,
    /// Moving it to the Trash asks for the Mac's password.
    Password,
    /// macOS keeps it private: it cannot be ticked without Full Disk Access.
    Private,
}

struct ItemSpec {
    tag: isize,
    name: String,
    detail: Option<String>,
    size: String,
    selected: bool,
    lock: Lock,
    tickable: bool,
    is_dir: bool,
    path: PathBuf,
}

impl ItemSpec {
    fn height(&self) -> f64 {
        if self.detail.is_some() { 40.0 } else { 28.0 }
    }
}

/// Everything a category or class card shows.
struct CardSpec {
    id: CardId,
    symbol: &'static str,
    tint: Retained<NSColor>,
    title: String,
    subtitle: String,
    size: String,
    share: f64,
    tick: isize,
    group_tag: isize,
    blurb: String,
    expanded: bool,
    items: Vec<ItemSpec>,
    /// Items that are not listed (but are ticked with the card).
    hidden: usize,
    ticks_enabled: bool,
    /// The Clutter section's one-line rows (the apps' classes keep the roomy card).
    compact: bool,
    /// Where the category is in the scan (what its lock button acts on).
    index: usize,
    /// Items that need the password, and how many of them are ticked.
    lock_total: usize,
    lock_ticked: usize,
    busy: bool,
    /// "Show all N" or "Show fewer", when there is more than the first few.
    more_label: Option<String>,
    showing_all: bool,
}

impl CardSpec {
    fn head_height(&self) -> f64 {
        if self.compact { HEAD } else { 56.0 }
    }

    fn height(&self) -> f64 {
        let mut h = self.head_height();
        if self.compact {
            if self.expanded {
                h += self.items.len() as f64 * ROW;
                h += if self.more_label.is_some() { 24.0 } else { 0.0 };
                h += if self.showing_all && self.hidden > 0 { 20.0 } else { 0.0 };
                h += 6.0;
            }
            return h;
        }
        if self.expanded {
            h += 2.0;
            if !self.blurb.is_empty() {
                h += wrapped(&self.blurb, cw() - 28.0, 10.5).1 + 6.0;
            }
            h += self.items.iter().map(ItemSpec::height).sum::<f64>();
            if self.hidden > 0 {
                h += 22.0;
            }
            h += 6.0;
        }
        h
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Done,
    Permission,
    /// macOS "App Management": switched on in System Settings, then tried again.
    AppManagement,
    /// Locked by its owner: unlocked and removed one at a time, after a confirmation.
    Locked,
    Problem,
}

impl Kind {
    /// The card a failure belongs to.
    fn of(reason: &Reason) -> Kind {
        match reason {
            Reason::NeedsAdmin => Kind::Permission,
            Reason::AppManagement => Kind::AppManagement,
            Reason::Locked => Kind::Locked,
            _ => Kind::Problem,
        }
    }
}

/// What a line of a locked item offers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Offer {
    None,
    /// "Unlock and remove", for the item at this place in the report.
    Unlock(usize),
    /// The same, asking to be sure.
    Confirm(usize),
}

struct ResultLine {
    name: String,
    place: String,
    why: String,
    path: Option<PathBuf>,
    offer: Offer,
}

struct ResultSpec {
    kind: Kind,
    title: String,
    subtitle: String,
    note: String,
    lines: Vec<ResultLine>,
    button: Option<Act>,
    /// The Clutter section's short card (no paragraph; the details are a tooltip).
    compact: bool,
    tip: String,
    /// How many items the card is about.
    count: usize,
}

impl ResultSpec {
    fn line_height(&self, line: &ResultLine) -> f64 {
        if self.compact {
            return match line.offer {
                Offer::Confirm(_) => 52.0,
                Offer::Unlock(_) => 28.0,
                Offer::None if line.why.is_empty() => 24.0,
                Offer::None => 38.0,
            };
        }
        let mut h = 24.0;
        if !line.place.is_empty() {
            h += 15.0;
        }
        if !line.why.is_empty() {
            h += wrapped(&line.why, cw() - 28.0, 10.5).1 + 2.0;
        }
        h
    }

    fn height(&self) -> f64 {
        if self.compact {
            let lines: f64 = self.lines.iter().map(|l| self.line_height(l)).sum();
            let caption = if self.note.is_empty() { 0.0 } else { 18.0 };
            let buttons = if self.kind == Kind::AppManagement { 30.0 } else { 0.0 };
            return RESULT_HEAD + caption + lines + buttons + if lines > 0.0 { 6.0 } else { 0.0 };
        }
        let mut h = 48.0;
        if !self.note.is_empty() {
            h += wrapped(&self.note, cw() - 28.0, 10.5).1 + 6.0;
        }
        h += self.lines.iter().map(|l| self.line_height(l)).sum::<f64>();
        if self.button.is_some() {
            h += 36.0;
        }
        h + 8.0
    }
}

/// Space after a row: the Clutter section's rows sit closer together.
fn gap_of(state: &State, row: &Row) -> f64 {
    match row {
        Row::Card(CardId::Category(_)) | Row::Preview(_) => TIGHT,
        Row::Result(_) if state.section == Section::Clutter => TIGHT,
        _ => GAP,
    }
}

/// Whether a second go could help with something that is still there.
/// Whether the review holds items that only Full Disk Access would open.
fn has_private(review: &Review) -> bool {
    review.found.iter().any(|f| f.private)
}

fn can_retry(report: &Report) -> bool {
    report.still.iter().any(|f| matches!(f.reason, Reason::InUse | Reason::ReadOnly | Reason::Other(_)))
}

fn plural_items(n: usize) -> String {
    if n == 1 { "1 item".to_owned() } else { format!("{n} items") }
}

fn tick_state(tick: Tick) -> isize {
    match tick {
        Tick::None => NSControlStateValueOff,
        Tick::Some => NSControlStateValueMixed,
        Tick::All => NSControlStateValueOn,
    }
}

/// Whether the person asked the system for less motion.
fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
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
/// `place` needs the section; the chrome already knows it.
fn drop_place(inner: &Inner, _apps: bool) {
    inner.place();
}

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
/// `secondary`, `tickall`, `bottom`, `more:<category>` (show all its items), `lock:<category index or -1>`, `unlock:<place in the report>` (asks), `unlockgo:<place>`, `act:OpenAccess` (or any other button's name) and `stage:granted|idle`.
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
                "expand" => {
                    let mut state = i.state.borrow_mut();
                    state.expanded.clear();
                    if value == "all" {
                        state.expanded.extend(Category::ALL.iter().map(|c| CardId::Category(*c)));
                        state.expanded.extend(CLASSES.iter().map(|c| CardId::Class(*c)));
                    } else if let Some(c) = Category::ALL.iter().find(|c| c.title().to_lowercase().contains(value)) {
                        state.expanded.insert(CardId::Category(*c));
                    }
                    drop(state);
                    i.reload();
                }
                "untick" => {
                    for result in i.state.borrow_mut().clutter.scan.categories.iter_mut() {
                        if result.category.title().to_lowercase().contains(value)
                            && let Some(item) = result.items.iter_mut().find(|x| x.selected)
                        {
                            item.selected = false;
                        }
                    }
                    i.render();
                }
                "tickall" => {
                    if let Some(review) = i.state.borrow_mut().review.as_mut() {
                        review.found.iter_mut().filter(|f| !f.private).for_each(|f| f.selected = true);
                    }
                    i.render();
                }
                "open" => {
                    if let Some(c) = Category::ALL.iter().find(|c| c.title().to_lowercase().contains(value)) {
                        i.disclose(CardId::Category(*c).tag());
                    }
                }
                "scanning" => {
                    let at = Category::ALL.iter().find(|c| c.title().to_lowercase().contains(value)).copied();
                    i.state.borrow_mut().clutter.state = ClutterState::Scanning(at);
                    i.render();
                }
                "more" => {
                    if let Some(c) = Category::ALL.iter().find(|c| c.title().to_lowercase().contains(value)) {
                        i.state.borrow_mut().more.insert(CardId::Category(*c));
                        i.reload();
                    }
                }
                "unlock" => i.ask_unlock(value.parse().ok()),
                "unlockgo" => i.unlock_and_remove(value.parse().unwrap_or(0)),
                "lock" => i.lock(value.parse().unwrap_or(-1)),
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
