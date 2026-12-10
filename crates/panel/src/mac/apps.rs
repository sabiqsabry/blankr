//! The "App Manager" tab: the apps you have open, how much memory each one (with all its
//! helper processes) uses, and buttons to quit them. Also the "Quit Apps on Close" switch
//! and its "Keep running" list. THE SEAM with `app.rs`:
//!
//! - `AppsView::new()` builds the page once; `on_show` draws the last list read at once and
//!   starts a read right away, then every 3 seconds; `on_hide` stops the timer, so nothing
//!   runs while the tab is hidden. The list itself is read off the main thread (`read.rs`,
//!   one read at a time, low priority); `blankr_core::list_state` decides when an answer
//!   counts and when the "Updating..." sign shows. The last answer is kept (a few KB) while
//!   the program runs; the rows with their icons are let go a minute after the tab was
//!   hidden, or when the Mac reports memory pressure (`pressure.rs`).
//! - `start_background` (called once at start-up) resumes "Quit Apps on Close" if it was on.
//!
//! What is decided (grouping, ordering, wording, when to quit) lives in
//! `blankr_core::apps`; `read.rs` and `windows.rs` read the Mac; `close.rs` is the watcher.

mod ax;
mod close;
mod memory;
mod pressure;
mod read;
mod windows;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Instant;

use blankr_core::apps::{
    Entry, Order, Watching, format_percent, format_size, is_listed, is_protected, keep, percent, release, sort,
};
use blankr_core::list_state::ListState;
use blankr_ui::mac::{Backdrop, IconButton, Style, after, font, label, mtm, ns, rect, timer};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained, DispatchSource};
use objc2::rc::Retained;
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSColor, NSControlSize, NSControlStateValueOn,
    NSEvent, NSEventModifierFlags, NSFontWeightRegular, NSFontWeightSemibold, NSImageScaling, NSImageView, NSMenu,
    NSMenuItem, NSModalResponse, NSProgressIndicator, NSProgressIndicatorStyle, NSRunningApplication, NSScrollView,
    NSSwitch, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSSize, NSTimer};

use super::app::App;
use super::permissions::Accessibility;
use super::window::{HEIGHT, WIDTH};

const MARGIN: f64 = 12.0;
const CARD: f64 = WIDTH - 2.0 * MARGIN;
const ROW: f64 = 40.0;
const GAP: f64 = 5.0;
/// Where the scrolling list starts.
const LIST_TOP: f64 = 80.0;
/// How often the list is read while the tab is in view.
const REFRESH: f64 = 3.0;

// What the menus and the switch call back into.
define_class!(
    // SAFETY: NSObject allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrAppsTarget"]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        #[unsafe(method(blankrAppsToggle:))]
        fn toggled(&self, sender: &NSSwitch) {
            let on = sender.state() == NSControlStateValueOn;
            with_inner(|i| i.set_close(on));
        }

        #[unsafe(method(blankrAppsQuit:))]
        fn quit(&self, sender: &NSMenuItem) {
            let pid = sender.tag() as i32;
            with_inner(|i| i.quit(pid));
        }

        #[unsafe(method(blankrAppsForce:))]
        fn force(&self, sender: &NSMenuItem) {
            let pid = sender.tag() as i32;
            with_inner(|i| i.ask_force(pid));
        }

        #[unsafe(method(blankrAppsKeep:))]
        fn keep(&self, sender: &NSMenuItem) {
            let pid = sender.tag() as i32;
            with_inner(|i| i.toggle_keep(pid));
        }

        #[unsafe(method(blankrAppsAllow:))]
        fn allow(&self, _sender: &NSMenuItem) {
            Accessibility::open_settings();
        }

        #[unsafe(method(blankrAppsFix:))]
        fn fix(&self, _sender: &NSMenuItem) {
            Accessibility::repair();
        }

        #[unsafe(method(blankrAppsAdd:))]
        fn add(&self, sender: &NSMenuItem) {
            let index = sender.tag() as usize;
            with_inner(|i| i.add_kept(index));
        }
    }
);

thread_local! {
    static CURRENT: RefCell<Weak<Inner>> = const { RefCell::new(Weak::new()) };
}

fn with_inner(action: impl FnOnce(&Rc<Inner>)) {
    if let Some(inner) = CURRENT.with(|c| c.borrow().upgrade()) {
        action(&inner);
    }
}

#[cfg(feature = "test-hooks")]
fn with_inner_value<T>(read: impl FnOnce(&Rc<Inner>) -> T) -> Option<T> {
    CURRENT.with(|c| c.borrow().upgrade()).map(|i| read(&i))
}

/// Picks up "Quit Apps on Close" again after a restart. Runs once, when the panel starts.
pub fn start_background(app: &App) {
    close::apply(app.settings().quit_apps_on_close, false);
    #[cfg(feature = "test-hooks")]
    close::register_test_hooks();
    #[cfg(feature = "test-hooks")]
    register_test_hooks();
}

/// Test builds: "testApps" with "bench:<file>" times the read; "tab:<name>" shows a tab.
#[cfg(feature = "test-hooks")]
fn register_test_hooks() {
    blankr_ui::mac::observe("testApps", |value| {
        let (command, argument) = value.split_once(':').unwrap_or((&value, ""));
        match command {
            "bench" => read::bench(argument, 20),
            "pressure" => with_inner(|i| i.release_rows()),
            "tab" => {
                super::with(|app| app.show_named(argument));
            }
            "state" => {
                let line = with_inner_value(|i| {
                    format!(
                        "rows {} items {} phase {:?} sign {} empty-message {} count '{}'\n",
                        i.rows.borrow().len(),
                        i.items.borrow().len(),
                        i.feed.borrow().phase(),
                        !i.updating.isHidden(),
                        !i.none.isHidden(),
                        i.count.stringValue()
                    )
                });
                let _ = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(argument)
                    .and_then(|mut f| std::io::Write::write_all(&mut f, line.unwrap_or_default().as_bytes()));
            }
            _ => eprintln!("unknown testApps command {value}"),
        }
    });
}

struct Row {
    card: Retained<Backdrop>,
    sub: Retained<NSTextField>,
    percent: Retained<NSTextField>,
    size: Retained<NSTextField>,
    keep: Retained<NSMenuItem>,
    menu: Retained<NSMenu>,
}

struct Inner {
    view: Retained<Backdrop>,
    title: Retained<NSTextField>,
    caption: Retained<NSTextField>,
    /// Opens the Accessibility privacy settings.
    allow: Retained<IconButton>,
    switch: Retained<NSSwitch>,
    count: Retained<NSTextField>,
    sort: Retained<IconButton>,
    scroll: Retained<NSScrollView>,
    doc: Retained<Backdrop>,
    kept: Retained<Backdrop>,
    target: Retained<Target>,
    rows: RefCell<HashMap<i32, Row>>,
    items: RefCell<Vec<read::Item>>,
    total: Cell<u64>,
    order: Cell<Order>,
    refreshing: RefCell<Option<Retained<NSTimer>>>,
    /// The apps the "+" menu offered, by position.
    addable: RefCell<Vec<String>>,
    alert: RefCell<Option<Retained<NSAlert>>>,
    kept_height: Cell<f64>,
    /// The Memory card above the list.
    memory: memory::Card,
    /// When a read may start, whether the last answer counts, and when the sign shows.
    feed: RefCell<ListState>,
    /// The clock `feed` is given.
    started: Instant,
    /// The apps of the read that is running, waiting for what the other thread finds.
    pending: RefCell<Option<(u64, Vec<read::Running>)>>,
    /// The page is in view (the tick runs and the list is drawn).
    shown: Cell<bool>,
    /// Something asked for a read while one was running: start another when it ends.
    again: Cell<bool>,
    /// "Updating..." with its spinner.
    spinner: Retained<NSProgressIndicator>,
    updating: Retained<NSTextField>,
    /// "No apps are open." in place of the list.
    none: Retained<NSTextField>,
    sign_timer: RefCell<Option<Retained<NSTimer>>>,
    release_timer: RefCell<Option<Retained<NSTimer>>>,
    /// Kept for its notices of memory pressure.
    _pressure: RefCell<Option<DispatchRetained<DispatchSource>>>,
}

pub struct AppsView {
    pub view: Retained<NSView>,
    inner: Rc<Inner>,
}

fn secondary(size: f64) -> Retained<NSTextField> {
    // SAFETY: AppKit's weight constant.
    label("", &font(size, unsafe { NSFontWeightRegular }), &NSColor::secondaryLabelColor())
}

impl AppsView {
    pub fn new() -> AppsView {
        // SAFETY: AppKit's weight constants.
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
        let frame = rect(0.0, 0.0, WIDTH, HEIGHT - 44.0);
        let view = Backdrop::new(None, &[]);
        view.setFrame(frame);
        // SAFETY: plain NSObject initialization.
        let target: Retained<Target> = unsafe { msg_send![Target::alloc(mtm()), init] };

        let title = label("Quit Apps on Close", &font(12.5, semibold), &NSColor::labelColor());
        let caption = secondary(11.0);
        caption.setStringValue(&ns(&Watching::Off.describe()));
        // Shown only while the switch is on and macOS has not given the permission.
        let allow = IconButton::new(
            Style::tool(1.0),
            &Accessibility::explain(
                "Quit Apps on Close works without the Accessibility permission; with it, each app is also asked about its windows before it is quit.",
            ),
            || with_inner(|i| i.pop_permission_menu()),
        );
        allow.set_text("Allow\u{2026}", &font(11.0, regular), &NSColor::labelColor());
        allow.setHidden(true);
        let switch = NSSwitch::new(mtm());
        switch.setControlSize(NSControlSize::Small);
        // SAFETY: the target implements the action and lives as long as the page.
        unsafe {
            switch.setTarget(Some(&target));
            switch.setAction(Some(sel!(blankrAppsToggle:)));
        }
        NSAccessibility::setAccessibilityLabel(&*switch, Some(&ns("Quit Apps on Close")));
        let count = secondary(11.0);
        let sort = IconButton::new(Style::tool(1.0), "Change the order", || with_inner(|i| i.next_order()));
        sort.set_text(Order::MemoryHigh.label(), &font(11.0, regular), &NSColor::secondaryLabelColor());

        let spinner = NSProgressIndicator::new(mtm());
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Small);
        spinner.setHidden(true);
        let updating = secondary(11.0);
        updating.setStringValue(&ns("Updating\u{2026}"));
        updating.setHidden(true);

        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm()), rect(0.0, LIST_TOP, WIDTH, 100.0));
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        let doc = Backdrop::new(None, &[]);
        doc.setFrame(rect(0.0, 0.0, WIDTH, 10.0));
        scroll.setDocumentView(Some(&doc));
        let kept = Backdrop::new(None, &[]);
        doc.addSubview(&kept);
        let memory = memory::Card::new(|| {
            with_inner(|i| {
                i.memory.flip();
                i.place();
            })
        });
        doc.addSubview(&memory.view);
        let none = secondary(11.0);
        none.setStringValue(&ns("No apps are open."));
        none.setHidden(true);
        doc.addSubview(&none);

        for v in [&title, &caption, &count, &updating] {
            view.addSubview(v);
        }
        view.addSubview(&allow);
        view.addSubview(&switch);
        view.addSubview(&sort);
        view.addSubview(&spinner);
        view.addSubview(&scroll);

        let inner = Rc::new(Inner {
            view: view.clone(),
            title,
            caption,
            allow,
            switch,
            count,
            sort,
            scroll,
            doc,
            kept,
            target,
            rows: RefCell::new(HashMap::new()),
            items: RefCell::new(Vec::new()),
            total: Cell::new(0),
            order: Cell::new(Order::default()),
            refreshing: RefCell::new(None),
            addable: RefCell::new(Vec::new()),
            alert: RefCell::new(None),
            kept_height: Cell::new(0.0),
            memory,
            feed: RefCell::new(ListState::default()),
            started: Instant::now(),
            pending: RefCell::new(None),
            shown: Cell::new(false),
            again: Cell::new(false),
            spinner,
            updating,
            none,
            sign_timer: RefCell::new(None),
            release_timer: RefCell::new(None),
            _pressure: RefCell::new(None),
        });
        CURRENT.with(|c| *c.borrow_mut() = Rc::downgrade(&inner));
        // Lets go of the rows and their icons when the Mac runs short of memory, if nobody is looking.
        *inner._pressure.borrow_mut() = Some(pressure::watch(|| with_inner(|i| i.release_rows())));
        let this = AppsView { view: Retained::into_super(view), inner };
        this.layout(frame);
        this
    }

    pub fn layout(&self, frame: objc2_foundation::NSRect) {
        let (w, h) = (frame.size.width, frame.size.height);
        let i = &self.inner;
        i.title.setFrame(rect(14.0, 10.0, w - 90.0, 16.0));
        i.caption.setFrame(rect(14.0, 28.0, w - 28.0 - 70.0, 14.0));
        i.allow.setFrame(rect(w - 14.0 - 64.0, 30.0, 64.0, 16.0));
        let size = i.switch.fittingSize();
        i.switch.setFrame(rect(w - 14.0 - size.width, 18.0 - size.height / 2.0, size.width, size.height));
        i.count.setFrame(rect(14.0, 54.0, 64.0, 14.0));
        i.spinner.setFrame(rect(82.0, 54.0, 14.0, 14.0));
        i.updating.setFrame(rect(100.0, 54.0, 80.0, 14.0));
        i.sort.setFrame(rect(w - 14.0 - 170.0, 50.0, 170.0, 22.0));
        i.scroll.setFrame(rect(0.0, LIST_TOP, w, (h - LIST_TOP).max(0.0)));
    }

    pub fn on_show(&self, app: &App) {
        let i = &self.inner;
        let settings = app.settings();
        i.order.set(Order::from_index(settings.apps_order));
        i.switch.setState(isize::from(settings.quit_apps_on_close));
        i.show_close_status();
        i.show_order();
        i.total.set(read::total_memory());
        i.shown.set(true);
        i.feed.borrow_mut().show();
        if let Some(t) = i.release_timer.borrow_mut().take() {
            t.invalidate();
        }
        i.build_kept();
        // What was read last is drawn now; the new read starts at once, not after 3 seconds.
        i.tick();
        if i.refreshing.borrow().is_none() {
            let t = timer(REFRESH, true, || with_inner(|i| i.tick()));
            t.setTolerance(REFRESH / 4.0);
            *i.refreshing.borrow_mut() = Some(t);
        }
    }

    pub fn on_hide(&self) {
        self.inner.stop();
    }

    /// Everything here uses the system's own colors, which follow the theme by themselves.
    pub fn refresh_appearance(&self) {
        self.inner.view.setNeedsDisplay(true);
    }
}

impl Inner {
    /// The tab went out of sight: nothing runs, the last answer stays.
    fn stop(&self) {
        if let Some(t) = self.refreshing.borrow_mut().take() {
            t.invalidate();
        }
        self.shown.set(false);
        self.sync_sign();
        let wait = {
            let mut feed = self.feed.borrow_mut();
            feed.hide(self.now());
            feed.release_in(self.now()).unwrap_or(0)
        };
        if let Some(t) = self.release_timer.borrow_mut().take() {
            t.invalidate();
        }
        *self.release_timer.borrow_mut() = Some(after(wait as f64 / 1000.0, || with_inner(|i| i.release_rows())));
        *self.alert.borrow_mut() = None;
    }

    /// Lets go of the rows, and with them the icons, while the page is out of sight. The
    /// list of apps stays, so the next visit draws it again at once.
    fn release_rows(&self) {
        if self.shown.get() {
            return;
        }
        for (_, row) in self.rows.borrow_mut().drain() {
            row.card.removeFromSuperview();
        }
    }

    fn settings(&self) -> blankr_store::Settings {
        super::with(|app| app.settings()).unwrap_or_default()
    }

    fn now(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Every few seconds while in view: the Memory card, then a new read.
    fn tick(&self) {
        if !self.shown.get() {
            return;
        }
        self.show_close_status();
        self.memory.refresh();
        self.place();
        self.read(false);
    }

    /// Starts a read, unless one is running (then, with `queue`, another follows it). The
    /// processes are read on a background queue; only the list of apps comes from here.
    fn read(&self, queue: bool) {
        let Some(generation) = self.feed.borrow_mut().begin(self.now()) else {
            self.again.set(queue);
            return;
        };
        let apps = read::running();
        let roots = read::roots(&apps);
        *self.pending.borrow_mut() = Some((generation, apps));
        self.sync_sign();
        read::measure_in_background(roots, move |readings| {
            DispatchQueue::main().exec_async(move || with_inner(|i| i.finished(generation, readings)));
        });
    }

    /// Back on the main thread with what the processes said.
    fn finished(&self, generation: u64, readings: Vec<read::Reading>) {
        let Some((_, apps)) = self.pending.borrow_mut().take_if(|(g, _)| *g == generation) else { return };
        if !self.feed.borrow_mut().finish(generation, self.now(), apps.len()) {
            return;
        }
        *self.items.borrow_mut() = read::assemble(apps, readings);
        if self.shown.get() {
            self.place();
        }
        self.sync_sign();
        if self.again.take() {
            self.read(false);
        }
    }

    /// Shows or hides "Updating...", and sets the one timer that may change it later.
    fn sync_sign(&self) {
        if let Some(t) = self.sign_timer.borrow_mut().take() {
            t.invalidate();
        }
        if !self.shown.get() {
            self.show_sign(false);
            return;
        }
        let now = self.now();
        let (on, next) = {
            let mut feed = self.feed.borrow_mut();
            (feed.sign(now), feed.next_check(now))
        };
        self.show_sign(on);
        if let Some(ms) = next {
            *self.sign_timer.borrow_mut() = Some(after(ms as f64 / 1000.0, || with_inner(|i| i.sync_sign())));
        }
    }

    fn show_sign(&self, on: bool) {
        if self.updating.isHidden() != on {
            return;
        }
        self.updating.setHidden(!on);
        self.spinner.setHidden(!on);
        // SAFETY: no sender is needed. The spinner only turns while it can be seen.
        unsafe {
            if on {
                self.spinner.startAnimation(None);
            } else {
                self.spinner.stopAnimation(None);
            }
        }
    }

    /// Soon after an app was asked to quit, to show it gone.
    fn soon(&self) {
        after(0.9, || {
            with_inner(|i| {
                if i.shown.get() {
                    i.read(true)
                }
            })
        });
    }

    fn show_order(&self) {
        // SAFETY: AppKit's weight constant.
        let regular = unsafe { NSFontWeightRegular };
        self.sort.set_text(self.order.get().label(), &font(11.0, regular), &NSColor::secondaryLabelColor());
    }

    fn next_order(&self) {
        self.order.set(self.order.get().next());
        let index = self.order.get().index();
        super::with(|app| app.change_settings(|s| s.apps_order = index));
        self.show_order();
        self.place();
    }

    fn set_close(&self, on: bool) {
        super::with(|app| app.change_settings(|s| s.quit_apps_on_close = on));
        close::apply(on, true);
        self.show_close_status();
    }

    /// The line under the switch: what the watcher is doing, and the way to grant the
    /// permission it may be waiting for.
    fn show_close_status(&self) {
        let status = close::status();
        set_text(&self.caption, &status.describe());
        self.allow.setHidden(!status.wants_permission());
    }

    // The list

    /// Brings rows, their order and the page's height up to date with `items`.
    fn place(&self) {
        let items = self.items.borrow();
        let settings = self.settings();
        let total = self.total.get();
        let mut entries: Vec<Entry> = items
            .iter()
            .enumerate()
            .map(|(i, it)| Entry { id: i as u32, name: it.app.name.clone(), memory: it.memory })
            .collect();
        sort(&mut entries, self.order.get());

        let mut rows = self.rows.borrow_mut();
        rows.retain(|pid, row| {
            let here = items.iter().any(|it| it.app.pid == *pid);
            if !here {
                row.card.removeFromSuperview();
            }
            here
        });
        self.memory.view.setFrameOrigin(NSPoint::new(MARGIN, 2.0));
        let memory = self.memory.height();
        let mut y = 2.0 + if memory > 0.0 { memory + GAP } else { 0.0 };
        for entry in &entries {
            let item = &items[entry.id as usize];
            let row = rows.entry(item.app.pid).or_insert_with(|| {
                let row = self.make_row(item);
                self.doc.addSubview(&row.card);
                row
            });
            let share = percent(item.memory, total);
            set_text(&row.percent, &format_percent(share));
            row.percent.setTextColor(Some(&*if share >= 20.0 {
                NSColor::systemOrangeColor()
            } else {
                NSColor::labelColor()
            }));
            set_text(&row.size, &format_size(item.memory));
            let n = item.processes;
            set_text(&row.sub, &if n == 1 { "1 process".to_owned() } else { format!("{n} processes") });
            let listed = is_listed(&settings.keep_running, &item.app.id);
            row.keep.setState(isize::from(listed));
            // "Why didn't it quit?": the last thing Quit Apps on Close decided about this app.
            let tip = close::why(item.app.pid).map(|why| ns(&why));
            row.card.setToolTip(tip.as_deref());
            row.card.setFrameOrigin(NSPoint::new(MARGIN, y));
            y += ROW + GAP;
        }
        let empty = items.is_empty() && self.feed.borrow().says_empty();
        self.none.setHidden(!empty);
        if empty {
            self.none.setFrame(rect(MARGIN + 2.0, y, CARD, 14.0));
            y += 22.0;
        }
        let said = match items.len() {
            _ if !self.feed.borrow().has_answer() => String::new(),
            1 => "1 app".to_owned(),
            n => format!("{n} apps"),
        };
        set_text(&self.count, &said);
        self.kept.setFrameOrigin(NSPoint::new(MARGIN, y + 8.0));
        let height = y + 8.0 + self.kept_height.get() + 12.0;
        self.resize_page(height);
    }

    fn resize_page(&self, height: f64) {
        let scrolled = self.scroll.contentView().bounds().origin.y;
        self.doc.setFrame(rect(0.0, 0.0, WIDTH, height));
        let clip = self.scroll.contentView();
        let most = (height - clip.bounds().size.height).max(0.0);
        clip.scrollToPoint(NSPoint::new(0.0, scrolled.min(most)));
        self.scroll.reflectScrolledClipView(&clip);
    }

    fn make_row(&self, item: &read::Item) -> Row {
        // SAFETY: AppKit's weight constants.
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
        let pid = item.app.pid;
        let card = Backdrop::new(None, &[]);
        card.outline(10.0);
        card.setFrameSize(NSSize::new(CARD, ROW));

        let icon = NSImageView::new(mtm());
        icon.setImage(item.app.app.icon().as_deref());
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        icon.setFrame(rect(10.0, 9.0, 22.0, 22.0));
        card.addSubview(&icon);

        let stats = CARD - 124.0;
        let name = label(&item.app.name, &font(12.5, semibold), &NSColor::labelColor());
        name.setFrame(rect(40.0, 4.0, stats - 44.0, 16.0));
        let sub = secondary(10.5);
        sub.setFrame(rect(40.0, 21.0, stats - 44.0, 13.0));
        let percent = label("", &font(12.0, semibold), &NSColor::labelColor());
        let size = secondary(10.5);
        for (field, y, h) in [(&percent, 4.0, 15.0), (&size, 21.0, 13.0)] {
            field.setAlignment(NSTextAlignment::Right);
            field.setFrame(rect(stats, y, 62.0, h));
            card.addSubview(field);
        }
        card.addSubview(&name);
        card.addSubview(&sub);

        // The row's menu, shared by right-click and the "more" button.
        let menu = NSMenu::new(mtm());
        menu.setAutoenablesItems(false);
        let entry = |title: &str, action| {
            // SAFETY: the target implements these actions and lives as long as the page.
            unsafe {
                let item = menu.addItemWithTitle_action_keyEquivalent(&ns(title), Some(action), &ns(""));
                item.setTarget(Some(&self.target));
                item.setTag(pid as isize);
                item
            }
        };
        entry("Quit", sel!(blankrAppsQuit:));
        entry("Force Quit\u{2026}", sel!(blankrAppsForce:));
        menu.addItem(&NSMenuItem::separatorItem(mtm()));
        let keep_item = entry("Don\u{2019}t Quit on Close", sel!(blankrAppsKeep:));
        keep_item.setEnabled(!item.app.id.is_empty() && !is_protected(&item.app.id, &close::protected()));
        // SAFETY: the view keeps its menu.
        unsafe { card.setMenu(Some(&menu)) };

        let more = IconButton::new(Style::tool(1.0), "More\u{2026}", move || {
            with_inner(|i| i.pop_row_menu(pid));
        });
        more.set_symbol("ellipsis.circle", 14.0, regular);
        more.setFrame(rect(CARD - 58.0, 8.0, 24.0, 24.0));
        let quit = IconButton::new(Style::tool(1.0), "Quit (hold \u{2325} to Force Quit)", move || {
            let option = NSEvent::modifierFlags_class().contains(NSEventModifierFlags::Option);
            with_inner(|i| if option { i.ask_force(pid) } else { i.quit(pid) });
        });
        quit.set_symbol("xmark.circle", 14.0, regular);
        quit.setFrame(rect(CARD - 32.0, 8.0, 24.0, 24.0));
        card.addSubview(&more);
        card.addSubview(&quit);

        Row { card, sub, percent, size, keep: keep_item, menu }
    }

    /// Under "Allow…": the system's list, or starting over when the switch there is on and
    /// macOS still says no.
    fn pop_permission_menu(&self) {
        let menu = NSMenu::new(mtm());
        menu.setAutoenablesItems(false);
        let entries =
            [("Open Accessibility Settings", sel!(blankrAppsAllow:)), ("Fix Permission", sel!(blankrAppsFix:))];
        for (title, action) in entries {
            // SAFETY: the target implements these actions and lives as long as the page.
            unsafe {
                menu.addItemWithTitle_action_keyEquivalent(&ns(title), Some(action), &ns(""))
                    .setTarget(Some(&self.target));
            }
        }
        let at = NSPoint::new(0.0, self.allow.bounds().size.height);
        menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(&self.allow));
    }

    fn pop_row_menu(&self, pid: i32) {
        let found = self.rows.borrow().get(&pid).map(|r| (r.menu.clone(), r.card.clone()));
        if let Some((menu, card)) = found {
            let at = NSPoint::new(CARD - 58.0, ROW - 4.0);
            menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(&card));
        }
    }

    // Quitting

    fn find<T>(&self, pid: i32, get: impl FnOnce(&read::Item) -> T) -> Option<T> {
        self.items.borrow().iter().find(|it| it.app.pid == pid).map(get)
    }

    /// A normal quit: the app may ask about unsaved work.
    fn quit(&self, pid: i32) {
        if self.find(pid, |it| it.app.app.terminate()).is_some() {
            self.soon();
        }
    }

    fn ask_force(self: &Rc<Self>, pid: i32) {
        let Some((name, bundle, id, helpers)) =
            self.find(pid, |it| (it.app.name.clone(), it.app.bundle.clone(), it.app.id.clone(), it.helpers.clone()))
        else {
            return;
        };
        let Some(window) = self.view.window() else { return };
        let alert = NSAlert::new(mtm());
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&ns(&format!("Force quit \u{201C}{name}\u{201D}?")));
        alert.setInformativeText(&ns(
            "The app closes at once and gets no chance to save. Any unsaved work in it will be lost. \
             Use Quit first if you can.",
        ));
        alert.addButtonWithTitle(&ns("Force Quit")).setHasDestructiveAction(true);
        alert.addButtonWithTitle(&ns("Cancel"));
        let weak = Rc::downgrade(self);
        let block = RcBlock::new(move |response: NSModalResponse| {
            let Some(this) = weak.upgrade() else { return };
            *this.alert.borrow_mut() = None;
            if response == NSAlertFirstButtonReturn {
                force(pid, &bundle, &id, &helpers);
                this.soon();
            }
        });
        alert.beginSheetModalForWindow_completionHandler(&window, Some(&block));
        *self.alert.borrow_mut() = Some(alert);
    }

    // Keep running

    fn toggle_keep(&self, pid: i32) {
        let Some(id) = self.find(pid, |it| it.app.id.clone()) else { return };
        self.change_kept(|list| if is_listed(list, &id) { release(list, &id) } else { keep(list, &id) });
    }

    fn add_kept(&self, index: usize) {
        let Some(id) = self.addable.borrow().get(index).cloned() else { return };
        self.change_kept(|list| keep(list, &id));
    }

    fn change_kept(&self, change: impl FnOnce(&mut Vec<String>) -> bool) {
        super::with(|app| {
            app.change_settings(|s| {
                change(&mut s.keep_running);
            })
        });
        self.build_kept();
        self.place();
    }

    fn name_of(&self, id: &str) -> String {
        let items = self.items.borrow();
        items
            .iter()
            .find(|it| it.app.id.eq_ignore_ascii_case(id))
            .map_or_else(|| id.to_owned(), |it| it.app.name.clone())
    }

    /// The "Keep running" section at the foot of the list.
    fn build_kept(&self) {
        // SAFETY: AppKit's weight constants.
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
        for v in self.kept.subviews().iter() {
            v.removeFromSuperview();
        }
        let list = self.settings().keep_running;
        let head = label("Keep running", &font(12.5, semibold), &NSColor::labelColor());
        head.setFrame(rect(2.0, 0.0, 160.0, 16.0));
        let note = secondary(10.5);
        note.setStringValue(&ns("These apps are never closed by Quit Apps on Close."));
        note.setFrame(rect(2.0, 17.0, CARD - 40.0, 13.0));
        let plus = IconButton::new(Style::tool(1.0), "Add an app", || with_inner(|i| i.pop_add_menu()));
        plus.set_symbol("plus.circle", 15.0, regular);
        plus.setFrame(rect(CARD - 28.0, -2.0, 26.0, 26.0));
        for v in [&head, &note] {
            self.kept.addSubview(v);
        }
        self.kept.addSubview(&plus);
        let mut y = 38.0;
        if list.is_empty() {
            let none = secondary(11.0);
            none.setStringValue(&ns("No apps added."));
            none.setFrame(rect(2.0, y, CARD, 14.0));
            self.kept.addSubview(&none);
            y += 18.0;
        }
        for id in &list {
            let card = Backdrop::new(None, &[]);
            card.outline(8.0);
            card.setFrame(rect(0.0, y, CARD, 28.0));
            let name = label(&self.name_of(id), &font(12.0, regular), &NSColor::labelColor());
            name.setFrame(rect(10.0, 6.0, CARD - 52.0, 16.0));
            card.addSubview(&name);
            let id = id.clone();
            let minus = IconButton::new(Style::tool(1.0), "Remove from the list", move || {
                with_inner(|i| i.change_kept(|list| release(list, &id)));
            });
            minus.set_symbol("minus.circle", 14.0, regular);
            minus.setFrame(rect(CARD - 30.0, 2.0, 24.0, 24.0));
            card.addSubview(&minus);
            self.kept.addSubview(&card);
            y += 33.0;
        }
        self.kept_height.set(y);
        self.kept.setFrameSize(NSSize::new(CARD, y));
    }

    /// The "+" menu: the apps that are open now and not on the list yet.
    fn pop_add_menu(&self) {
        let list = self.settings().keep_running;
        let extra = close::protected();
        let mut choices: Vec<(String, String)> = self
            .items
            .borrow()
            .iter()
            .filter(|it| !it.app.id.is_empty() && !is_listed(&list, &it.app.id) && !is_protected(&it.app.id, &extra))
            .map(|it| (it.app.name.clone(), it.app.id.clone()))
            .collect();
        choices.sort_by_key(|(name, _)| name.to_lowercase());
        let menu = NSMenu::new(mtm());
        menu.setAutoenablesItems(false);
        if choices.is_empty() {
            // SAFETY: no action is set, so the item is only a note.
            let none = unsafe { menu.addItemWithTitle_action_keyEquivalent(&ns("No other apps open"), None, &ns("")) };
            none.setEnabled(false);
        }
        for (index, (name, _)) in choices.iter().enumerate() {
            // SAFETY: the target implements the action and lives as long as the page.
            unsafe {
                let item = menu.addItemWithTitle_action_keyEquivalent(&ns(name), Some(sel!(blankrAppsAdd:)), &ns(""));
                item.setTarget(Some(&self.target));
                item.setTag(index as isize);
            }
        }
        *self.addable.borrow_mut() = choices.into_iter().map(|(_, id)| id).collect();
        let at = NSPoint::new(CARD - 28.0, 26.0);
        menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(&self.kept));
    }
}

fn set_text(field: &NSTextField, text: &str) {
    if field.stringValue().to_string() != text {
        field.setStringValue(&ns(text));
    }
}

/// Ends the app at once: itself, then the helper processes inside its folder.
fn force(pid: i32, bundle: &str, id: &str, helpers: &[i32]) {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else { return };
    // The number may have been reused since the list was read.
    let same = app.bundleURL().and_then(|u| u.path()).is_some_and(|p| p.to_string() == bundle)
        && app.bundleIdentifier().map(|b| b.to_string()).unwrap_or_default() == id;
    if !same {
        return;
    }
    app.forceTerminate();
    for &helper in helpers {
        read::kill_helper(helper, bundle);
    }
}
