//! Clipboard History: a search field over a list of everything copied.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use blankr_store::{Item, Kind, now, search};
use blankr_ui::mac::{Backdrop, Debounce, Edge, IconButton, Style, font, label, mtm, ns, rect, symbol};
use blankr_ui::product;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{AnyThread, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSColor, NSControl, NSControlTextEditingDelegate, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
    NSImage, NSImageScaling, NSImageView, NSMenu, NSMenuDelegate, NSMenuItem, NSScrollView, NSSearchField,
    NSSearchFieldDelegate, NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate, NSTableViewStyle,
    NSTextAlignment, NSTextField, NSTextFieldDelegate, NSView, NSWorkspace,
};
use objc2_foundation::{NSData, NSIndexSet, NSInteger, NSNotification, NSObject, NSObjectProtocol, NSSize};

use super::app::{App, Choice, PasteProblem};
use super::permissions::{Accessibility, Watch};
use super::system;
use super::window::WIDTH;

const SEARCH: f64 = 40.0;
const FOOTER: f64 = 28.0;
const ROW: f64 = 40.0;
const IMAGE_ROW: f64 = 56.0;
/// Room around the words and button of the "not pasted" message.
const WARNING_PADDING: f64 = 8.0;

/// What the area shows instead of a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Notice {
    Off,
    Denied,
    Empty,
    NoMatch,
    None,
}

define_class!(
    // SAFETY: NSObject allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrHistoryList"]
    struct List;

    unsafe impl NSObjectProtocol for List {}

    unsafe impl NSTableViewDataSource for List {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn rows(&self, _table: &NSTableView) -> NSInteger {
            let mut count = 0;
            super::with(|app| app.with_history_view(|view| count = view.shown.borrow().len()));
            count as NSInteger
        }
    }

    unsafe impl NSTableViewDelegate for List {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(&self, _table: &NSTableView, _column: Option<&NSTableColumn>, row: NSInteger) -> Option<Retained<NSView>> {
            let mut view = None;
            super::with(|app| app.with_history_view(|history| view = history.row_view(app, row as usize)));
            view
        }

        #[unsafe(method(tableView:heightOfRow:))]
        fn height_of_row(&self, _table: &NSTableView, row: NSInteger) -> f64 {
            let mut height = ROW;
            super::with(|app| {
                app.with_history_view(|view| {
                    if view.item(row as usize, |i| i.kind) == Some(Kind::Image) {
                        height = IMAGE_ROW;
                    }
                })
            });
            height
        }
    }

    unsafe impl NSControlTextEditingDelegate for List {
        #[unsafe(method(controlTextDidChange:))]
        fn search_changed(&self, _notification: &NSNotification) {
            super::with(|app| app.with_history_view(|view| view.apply_search(app)));
        }

        // The keyboard commands are handled before the field sees them; this keeps Return
        // from ending the search.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn command(&self, _control: &NSControl, _editor: &objc2_app_kit::NSTextView, command: Sel) -> bool {
            command == sel!(insertNewline:)
        }
    }

    unsafe impl NSTextFieldDelegate for List {}
    unsafe impl NSSearchFieldDelegate for List {}

    unsafe impl NSMenuDelegate for List {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            menu.removeAllItems();
            super::with(|app| app.with_history_view(|view| view.fill_menu(menu, self)));
        }
    }

    impl List {
        #[unsafe(method(blankrRowClicked:))]
        fn row_clicked(&self, _sender: Option<&AnyObject>) {
            super::with(|app| {
                let mut id = None;
                app.with_history_view(|view| {
                    id = usize::try_from(view.table.clickedRow()).ok().and_then(|row| view.item(row, |i| i.id));
                });
                if let Some(id) = id {
                    app.choose(id, Choice::Standard);
                }
            });
        }

        #[unsafe(method(blankrRowMenu:))]
        fn row_menu(&self, sender: &NSMenuItem) {
            let command = sender.tag();
            super::with(|app| {
                let mut target = None;
                app.with_history_view(|view| {
                    target = usize::try_from(view.table.clickedRow())
                        .ok()
                        .and_then(|row| view.item(row, |i| (i.id, i.pin.is_some())));
                });
                let Some((id, pinned)) = target else { return };
                match command {
                    0 => app.choose(id, Choice::Copy),
                    1 => app.choose(id, Choice::Paste),
                    2 => app.choose(id, Choice::PastePlain),
                    3 => app.toggle_pin(id, pinned),
                    _ => app.delete_item(id),
                }
            });
        }

        #[unsafe(method(blankrAllowPasting:))]
        fn allow_pasting(&self, _sender: Option<&AnyObject>) {
            // Lists this program in System Settings if macOS has not done so yet.
            Accessibility::request_once();
            Accessibility::open_settings();
        }

        #[unsafe(method(blankrNoticeButton:))]
        fn notice_button(&self, _sender: Option<&AnyObject>) {
            super::with(|app| {
                if app.settings().clipboard_enabled {
                    system::open_privacy_settings();
                } else {
                    app.change_settings(|s| s.clipboard_enabled = true);
                    app.refresh_history();
                }
            });
        }
    }
);

/// "now", "5 min ago", "3 h ago", "2 days ago".
fn ago(then: i64, at: i64) -> String {
    match (at - then).max(0) {
        s if s < 60 => "just now".to_owned(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s if s < 172_800 => "yesterday".to_owned(),
        s => format!("{} days ago", s / 86_400),
    }
}

/// "report.pdf, photo.png" from a list of paths.
fn file_names(paths: &str) -> String {
    let names: Vec<&str> = paths.lines().map(|p| p.trim_end_matches('/').rsplit('/').next().unwrap_or(p)).collect();
    names.join(", ")
}

fn image_from(data: &[u8]) -> Option<Retained<NSImage>> {
    NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(data))
}

pub struct HistoryView {
    pub view: Retained<Backdrop>,
    search: Retained<NSSearchField>,
    scroll: Retained<NSScrollView>,
    table: Retained<NSTableView>,
    notice: Retained<NSTextField>,
    notice_button: Retained<objc2_app_kit::NSButton>,
    /// Why the last pick was only copied.
    warning: Retained<Backdrop>,
    warning_text: Retained<NSTextField>,
    warning_button: Retained<objc2_app_kit::NSButton>,
    warning_close: Retained<IconButton>,
    /// Notices the permission being given while the message is up.
    watch: RefCell<Option<Watch>>,
    count: Retained<NSTextField>,
    clear: Retained<IconButton>,
    confirming_clear: Cell<bool>,
    /// Restores the item count after a short message.
    message: Debounce,
    items: RefCell<Vec<Item>>,
    /// Indexes of the entries matching the search, in list order.
    shown: RefCell<Vec<usize>>,
    /// Application icons by identifier.
    icons: RefCell<HashMap<String, Option<Retained<NSImage>>>>,
    /// The table's data source and delegate, which AppKit does not keep alive.
    _list: Retained<List>,
}

impl HistoryView {
    pub fn new() -> HistoryView {
        let height = super::window::HEIGHT - 44.0;
        let view = Backdrop::new(None, &[]);
        view.setFrame(rect(0.0, 0.0, WIDTH, height));
        // SAFETY: plain NSObject initialization.
        let list: Retained<List> = unsafe { msg_send![List::alloc(mtm()), init] };

        let search = NSSearchField::initWithFrame(NSSearchField::alloc(mtm()), rect(10.0, 7.0, WIDTH - 20.0, 26.0));
        search.setPlaceholderString(Some(&ns("Search clipboard history")));
        // SAFETY: the delegate lives as long as this view.
        unsafe { search.setDelegate(Some(ProtocolObject::from_ref(&*list))) };
        view.addSubview(&search);

        let area = rect(0.0, SEARCH, WIDTH, height - SEARCH - FOOTER);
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
        // Typing always goes to the search field.
        table.setRefusesFirstResponder(true);
        // SAFETY: the data source, delegate and target live as long as this view.
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(&*list)));
            table.setDelegate(Some(ProtocolObject::from_ref(&*list)));
            table.setTarget(Some(&list));
            table.setAction(Some(sel!(blankrRowClicked:)));
        }
        let menu = NSMenu::new(mtm());
        menu.setDelegate(Some(ProtocolObject::from_ref(&*list)));
        // SAFETY: the menu is owned by the table.
        unsafe { table.setMenu(Some(&menu)) };
        scroll.setDocumentView(Some(&table));
        view.addSubview(&scroll);

        // SAFETY: AppKit's weight constants.
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };
        let notice = NSTextField::wrappingLabelWithString(&ns(""), mtm());
        notice.setFont(Some(&font(13.0, regular)));
        notice.setTextColor(Some(&NSColor::secondaryLabelColor()));
        notice.setAlignment(NSTextAlignment::Center);
        notice.setSelectable(false);
        notice.setFrame(rect(30.0, 130.0, WIDTH - 60.0, 140.0));
        view.addSubview(&notice);
        // SAFETY: the list object implements the action and lives as long as the button.
        let notice_button = unsafe {
            objc2_app_kit::NSButton::buttonWithTitle_target_action(
                &ns(""),
                Some(&list),
                Some(sel!(blankrNoticeButton:)),
                mtm(),
            )
        };
        view.addSubview(&notice_button);

        let warning = Backdrop::new(None, &[Edge::Top]);
        warning.setHidden(true);
        let warning_text = NSTextField::wrappingLabelWithString(&ns(""), mtm());
        warning_text.setFont(Some(&font(12.0, regular)));
        warning_text.setTextColor(Some(&NSColor::systemOrangeColor()));
        warning_text.setSelectable(false);
        warning.addSubview(&warning_text);
        // SAFETY: the list object implements the action and lives as long as the button.
        let warning_button = unsafe {
            objc2_app_kit::NSButton::buttonWithTitle_target_action(
                &ns("Open Accessibility Settings"),
                Some(&list),
                Some(sel!(blankrAllowPasting:)),
                mtm(),
            )
        };
        warning.addSubview(&warning_button);
        let warning_close = IconButton::new(Style::tool(1.0), "Hide this message", || {
            blankr_ui::mac::after(0.0, || {
                super::with(App::dismiss_paste_problem);
            });
        });
        warning_close.set_symbol("xmark", 9.0, semibold);
        warning.addSubview(&warning_close);
        view.addSubview(&warning);

        let footer = Backdrop::new(None, &[Edge::Top]);
        footer.setFrame(rect(0.0, height - FOOTER, WIDTH, FOOTER));
        let count = label("", &font(11.0, regular), &NSColor::tertiaryLabelColor());
        count.setFrame(rect(10.0, 7.0, 260.0, 15.0));
        footer.addSubview(&count);
        let clear = IconButton::new(Style::tool(1.0), "Remove everything that isn't pinned", || {
            super::with(|app| app.with_history_view(|view| view.clear_pressed(app)));
        });
        clear.set_text("Clear", &font(11.0, semibold), &NSColor::secondaryLabelColor());
        clear.setFrame(rect(WIDTH - 96.0, 3.0, 88.0, 22.0));
        footer.addSubview(&clear);
        view.addSubview(&footer);

        HistoryView {
            view,
            search,
            scroll,
            table,
            notice,
            notice_button,
            warning,
            warning_text,
            warning_button,
            warning_close,
            watch: RefCell::new(None),
            count,
            clear,
            confirming_clear: Cell::new(false),
            message: Debounce::default(),
            items: RefCell::new(Vec::new()),
            shown: RefCell::new(Vec::new()),
            icons: RefCell::new(HashMap::new()),
            _list: list,
        }
    }

    /// Shows a short message, such as "Copied", where the item count is.
    pub fn say(&self, message: &str) {
        self.count.setStringValue(&ns(message));
        self.message.schedule(1.5, || {
            super::with(|app| app.refresh_history());
        });
    }

    /// The next refresh picks the latest copy.
    pub fn deselect(&self) {
        // SAFETY: no sender is needed.
        unsafe { self.table.deselectAll(None) };
    }

    pub fn focus(&self) {
        if let Some(window) = self.view.window() {
            window.makeFirstResponder(Some(&self.search as &NSControl));
        }
    }

    pub fn reset_search(&self) {
        self.search.setStringValue(&ns(""));
    }

    pub fn has_query(&self) -> bool {
        !self.search.stringValue().to_string().is_empty()
    }

    /// Shows or removes the message about a pick that was not pasted, below the list.
    fn show_warning(&self, app: &App) {
        let problem = app.paste_problem();
        let height = super::window::HEIGHT - 44.0;
        let mut taken = 0.0;
        if let Some(problem) = &problem {
            let width = WIDTH - 20.0 - 24.0;
            self.warning_text.setStringValue(&ns(&problem.explain()));
            self.warning_text.setPreferredMaxLayoutWidth(width);
            let text = self.warning_text.fittingSize().height.ceil();
            self.warning_text.setFrame(rect(10.0, WARNING_PADDING, width, text));
            self.warning_close.setFrame(rect(WIDTH - 28.0, 4.0, 22.0, 22.0));
            taken = text + 2.0 * WARNING_PADDING;
            let allow = *problem == PasteProblem::Permission;
            self.warning_button.setHidden(!allow);
            if allow {
                let button = self.warning_button.fittingSize().width + 12.0;
                self.warning_button.setFrame(rect(6.0, taken - 4.0, button, 28.0));
                taken += 28.0;
            }
        }
        self.warning.setHidden(problem.is_none());
        self.warning.setFrame(rect(0.0, height - FOOTER - taken, WIDTH, taken));
        self.scroll.setFrame(rect(0.0, SEARCH, WIDTH, height - SEARCH - FOOTER - taken));
        let waiting = problem == Some(PasteProblem::Permission);
        if !waiting {
            self.watch.take();
        } else if self.watch.borrow().is_none() {
            let watch = Accessibility::watch(|_| {
                super::with(App::refresh_history);
            });
            *self.watch.borrow_mut() = Some(watch);
        }
    }

    /// Forgets the loaded entries while the panel is closed.
    pub fn release(&self) {
        self.watch.take();
        self.shown.borrow_mut().clear();
        self.items.borrow_mut().clear();
        self.items.borrow_mut().shrink_to_fit();
        self.icons.borrow_mut().clear();
        self.table.reloadData();
    }

    /// Reads the history again, keeping the selected entry selected.
    pub fn refresh(&self, app: &App) {
        let selected = self.selected().map(|(id, _)| id);
        let settings = app.settings();
        let items = app.history.borrow().list(settings.sort).unwrap_or_else(|e| {
            eprintln!("reading history failed: {e}");
            Vec::new()
        });
        *self.items.borrow_mut() = items;
        self.confirming_clear.set(false);
        self.show_warning(app);
        self.filter_and_show(app, selected);
    }

    fn apply_search(&self, app: &App) {
        self.filter_and_show(app, None);
    }

    fn filter_and_show(&self, app: &App, keep: Option<i64>) {
        let query = self.search.stringValue().to_string();
        let shown: Vec<usize> = {
            let items = self.items.borrow();
            let matches = search::filter(&items, &query);
            let mut wanted = matches.iter().peekable();
            items
                .iter()
                .enumerate()
                .filter(|(_, item)| wanted.next_if(|m| m.id == item.id).is_some())
                .map(|(i, _)| i)
                .collect()
        };
        *self.shown.borrow_mut() = shown;
        self.table.reloadData();
        let count = self.shown.borrow().len();
        let find = |wanted: &dyn Fn(&Item) -> bool| (0..count).find(|&r| self.item(r, wanted) == Some(true));
        // Otherwise the latest copy, below any pins, so that Return gives it back; a
        // search starts at its best match.
        let row = keep
            .and_then(|id| find(&|i| i.id == id))
            .or_else(|| find(&|i| i.pin.is_none()).filter(|_| query.trim().is_empty()))
            .unwrap_or(0);
        self.select_row(row);
        self.show_state(app);
    }

    fn show_state(&self, app: &App) {
        let settings = app.settings();
        let total = self.items.borrow().len();
        let shown = self.shown.borrow().len();
        let notice = if total == 0 && !settings.clipboard_enabled {
            Notice::Off
        } else if settings.clipboard_enabled && app.clipboard_denied() {
            Notice::Denied
        } else if total == 0 {
            Notice::Empty
        } else if shown == 0 {
            Notice::NoMatch
        } else {
            Notice::None
        };
        let (message, action) = match notice {
            Notice::Off => (
                format!(
                    "Clipboard history is off.\n\nWhen on, {} keeps what you copy on this computer only, so you can find and paste it again. Passwords marked private are skipped.",
                    product().name
                ),
                "Turn On",
            ),
            Notice::Denied => (
                format!(
                    "macOS is blocking access to the clipboard.\n\nIn System Settings, open Privacy & Security, then Paste from Other Apps, and allow {}.",
                    product().panel_program
                ),
                "Open Privacy Settings",
            ),
            Notice::Empty => ("Nothing yet. Copy something and it will appear here.".to_owned(), ""),
            Notice::NoMatch => ("No matches.".to_owned(), ""),
            Notice::None => (String::new(), ""),
        };
        let blocking = notice != Notice::None;
        self.scroll.setHidden(blocking);
        self.notice.setHidden(!blocking);
        self.notice.setStringValue(&ns(&message));
        self.notice_button.setHidden(action.is_empty());
        if !action.is_empty() {
            self.notice_button.setTitle(&ns(action));
            let width = self.notice_button.fittingSize().width + 12.0;
            self.notice_button.setFrame(rect(((WIDTH - width) / 2.0).round(), 280.0, width, 30.0));
        }
        let mut status = match total {
            1 => "1 item".to_owned(),
            n => format!("{n} items"),
        };
        if !settings.clipboard_enabled {
            status.push_str("  \u{b7}  Recording off");
        } else if settings.paused {
            status.push_str("  \u{b7}  Paused");
        }
        self.count.setStringValue(&ns(&status));
        self.clear.setHidden(total == 0);
        self.show_clear_title();
    }

    fn show_clear_title(&self) {
        let confirming = self.confirming_clear.get();
        // SAFETY: AppKit's weight constant.
        let semibold = font(11.0, unsafe { NSFontWeightSemibold });
        let tint = if confirming { NSColor::systemRedColor() } else { NSColor::secondaryLabelColor() };
        self.clear.set_text(if confirming { "Confirm clear" } else { "Clear" }, &semibold, &tint);
    }

    /// The first press asks; the second removes everything that isn't pinned.
    fn clear_pressed(&self, app: &App) {
        if self.confirming_clear.replace(true) {
            self.confirming_clear.set(false);
            app.clear_history(false);
        } else {
            self.show_clear_title();
        }
    }

    /// Reads something from the entry shown in a row.
    fn item<R>(&self, row: usize, read: impl FnOnce(&Item) -> R) -> Option<R> {
        let at = *self.shown.borrow().get(row)?;
        self.items.borrow().get(at).map(read)
    }

    fn select_row(&self, row: usize) {
        if row < self.shown.borrow().len() {
            self.table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row), false);
            self.table.scrollRowToVisible(row as NSInteger);
        }
    }

    pub fn move_selection(&self, by: isize) {
        let count = self.shown.borrow().len() as isize;
        if count == 0 {
            return;
        }
        let row = (self.table.selectedRow() + by).rem_euclid(count);
        self.select_row(row as usize);
    }

    /// The selected entry and whether it is pinned.
    pub fn selected(&self) -> Option<(i64, bool)> {
        let row = usize::try_from(self.table.selectedRow()).ok()?;
        self.item(row, |i| (i.id, i.pin.is_some()))
    }

    pub fn nth(&self, row: usize) -> Option<i64> {
        self.item(row, |i| i.id)
    }

    pub fn pinned(&self, letter: char) -> Option<i64> {
        self.items.borrow().iter().find(|i| i.pin == Some(letter)).map(|i| i.id)
    }

    fn app_icon(&self, id: &str) -> Option<Retained<NSImage>> {
        self.icons
            .borrow_mut()
            .entry(id.to_owned())
            .or_insert_with(|| {
                let workspace = NSWorkspace::sharedWorkspace();
                let url = workspace.URLForApplicationWithBundleIdentifier(&ns(id))?;
                Some(workspace.iconForFile(&*url.path()?))
            })
            .clone()
    }

    fn row_view(&self, app: &App, row: usize) -> Option<Retained<NSView>> {
        let item = self.item(row, Item::clone)?;
        let height = if item.kind == Kind::Image { IMAGE_ROW } else { ROW };
        let width = WIDTH - 40.0;
        let cell = Backdrop::new(None, &[]);
        cell.setFrame(rect(0.0, 0.0, width, height));
        // SAFETY: AppKit's weight constants.
        let (regular, medium) = unsafe { (NSFontWeightRegular, NSFontWeightMedium) };

        let side = if item.kind == Kind::Image { 44.0 } else { 18.0 };
        let thumbnail = (item.kind == Kind::Image)
            .then(|| app.history.borrow().thumbnail(item.id).ok().flatten())
            .flatten()
            .and_then(|data| image_from(&data));
        let picture = thumbnail
            .or_else(|| item.app_id.as_deref().and_then(|id| self.app_icon(id)))
            .or_else(|| symbol("doc.on.clipboard", 14.0, regular));
        let image = NSImageView::new(mtm());
        image.setImage(picture.as_deref());
        image.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        image.setFrame(rect(2.0, ((height - side) / 2.0).round(), side, side));
        cell.addSubview(&image);

        let heading = match item.kind {
            Kind::Files => file_names(&item.text),
            _ => item.title.clone(),
        };
        let title = label(&heading, &font(13.0, regular), &NSColor::labelColor());
        cell.addSubview(&title);
        let mut from: Vec<String> = Vec::new();
        let files = item.text.lines().count();
        if item.kind == Kind::Files {
            from.push(if files == 1 { "File".to_owned() } else { format!("{files} files") });
        }
        from.extend(item.app_name.clone());
        from.push(ago(item.last_copied, now()));
        let detail = label(&from.join("  \u{b7}  "), &font(10.5, regular), &NSColor::secondaryLabelColor());
        cell.addSubview(&detail);

        let badge = match item.pin {
            Some(letter) => format!("\u{2605} \u{2318}{}", letter.to_ascii_uppercase()),
            None if row < 9 => format!("\u{2318}{}", row + 1),
            None => String::new(),
        };
        let hint = label(&badge, &font(11.0, medium), &NSColor::tertiaryLabelColor());
        hint.setAlignment(NSTextAlignment::Right);
        cell.addSubview(&hint);
        // The table decides how wide a row is.
        cell.on_layout(move |cell| {
            let width = cell.bounds().size.width;
            let left = side + 10.0;
            let badge = if badge.is_empty() { 0.0 } else { hint.intrinsicContentSize().width.ceil() + 4.0 };
            let text = (width - left - badge - 6.0).max(0.0);
            title.setFrame(rect(left, height / 2.0 - 17.0, text, 17.0));
            detail.setFrame(rect(left, height / 2.0 + 1.0, text, 14.0));
            hint.setFrame(rect(width - badge - 2.0, height / 2.0 - 8.0, badge, 15.0));
        });

        // The whole text, within reason, on hover.
        let preview: String = item.text.chars().take(600).collect();
        cell.setToolTip(Some(&ns(&preview)));
        Some(Retained::into_super(cell))
    }

    fn fill_menu(&self, menu: &NSMenu, target: &List) {
        let pinned = usize::try_from(self.table.clickedRow()).ok().and_then(|row| self.item(row, |i| i.pin.is_some()));
        let Some(pinned) = pinned else { return };
        let pin = if pinned { "Unpin" } else { "Pin" };
        for (tag, title) in ["Copy", "Paste", "Paste as Plain Text", pin, "Delete"].into_iter().enumerate() {
            // SAFETY: the target implements the action and outlives the menu.
            unsafe {
                let item: Retained<NSMenuItem> =
                    menu.addItemWithTitle_action_keyEquivalent(&ns(title), Some(sel!(blankrRowMenu:)), &ns(""));
                item.setTarget(Some(target));
                item.setTag(tag as NSInteger);
            }
        }
    }
}
