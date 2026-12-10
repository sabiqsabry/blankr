//! Clipboard History: a search field over a list of everything copied.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use blankr_core::theme::{ACCENT, BASE, DANGER, Rgba, SECONDARY_TEXT, SEPARATOR, TERTIARY_TEXT, TEXT};
use blankr_store::{Item, Kind, now, search};
use blankr_ui::product;
use blankr_ui::win::windows::Win32::Foundation::{HWND, LRESULT, POINT, RECT, WPARAM};
use blankr_ui::win::windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use blankr_ui::win::windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_SELECTED};
use blankr_ui::win::windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::*;
use blankr_ui::win::windows::core::{HSTRING, w};
use blankr_ui::win::{
    Align, Button, Canvas, Debounce, Font, Image, MenuItem, Surface, after, blend, client_size, create_control,
    cursor_position, focus, icon_font, ink, invalidate, move_window, popup_menu, send, set_colors, set_label_font,
    set_list_drawing, set_window_text, show, style_scrollbars, subclass, text_width, themed, tooltip, wide,
    window_fill, window_text,
};

use super::app::{App, Choice};
use super::page::{Label, Style, paint_label, plain, set_font, set_text, text};

const SEARCH: f64 = 40.0;
const FOOTER: f64 = 28.0;
/// The height of the "not pasted" message: room for four lines.
const WARNING: f64 = 74.0;
const ROW: f64 = 40.0;
const IMAGE_ROW: f64 = 56.0;
/// The list's identifier, by which Windows asks it for row heights.
const LIST_ID: isize = 100;

/// What the area shows instead of a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Notice {
    Off,
    Empty,
    NoMatch,
    None,
}

/// Another program's icon, released with this value.
struct AppIcon(HICON);

impl Drop for AppIcon {
    fn drop(&mut self) {
        // SAFETY: an icon this program asked for.
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

fn file_icon(path: &str) -> Option<AppIcon> {
    let mut info = SHFILEINFOW::default();
    // SAFETY: a structure of the size passed.
    let found = unsafe {
        SHGetFileInfoW(
            &HSTRING::from(path),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    (found != 0 && !info.hIcon.is_invalid()).then_some(AppIcon(info.hIcon))
}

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
    let names: Vec<&str> =
        paths.lines().map(|p| p.trim_end_matches('\\').rsplit(['\\', '/']).next().unwrap_or(p)).collect();
    names.join(", ")
}

fn heading(item: &Item) -> String {
    match item.kind {
        Kind::Files => file_names(&item.text),
        _ => item.title.clone(),
    }
}

pub struct HistoryView {
    pub view: Surface,
    search: HWND,
    list: HWND,
    notice: Surface,
    message_text: HWND,
    notice_button: Button,
    /// Why the last pick was only copied.
    warning: Surface,
    warning_text: HWND,
    footer: Surface,
    count: HWND,
    clear: Button,
    scale: Cell<f64>,
    confirming_clear: Cell<bool>,
    /// Restores the item count after a short message.
    message: Debounce,
    items: RefCell<Vec<Item>>,
    /// Indexes of the entries matching the search, in list order.
    shown: RefCell<Vec<usize>>,
    /// Application icons by identifier, and image previews by entry.
    icons: RefCell<HashMap<String, Option<AppIcon>>>,
    pictures: RefCell<HashMap<i64, Option<Image>>>,
    /// The row whose full text the tooltip holds.
    hovered: Cell<Option<usize>>,
}

/// The solid color under the list, which glass blends as a whole.
fn solid() -> Rgba {
    themed(BASE)
}

fn item_at(list: HWND, point: isize) -> Option<usize> {
    let found = send(list, LB_ITEMFROMPOINT, 0, point) as u32;
    // The high word says the point is outside every row.
    (found >> 16 == 0 && send(list, LB_GETCOUNT, 0, 0) > 0).then_some((found & 0xFFFF) as usize)
}

impl HistoryView {
    pub fn new(parent: HWND) -> HistoryView {
        let view = Surface::new(
            parent,
            |canvas| {
                canvas.fill(canvas.bounds(), window_fill());
                let scale = f64::from(canvas.width) / super::window::WIDTH;
                let px = |v: f64| (v * scale).round() as i32;
                let field = RECT { left: px(10.0), top: px(7.0), right: canvas.width - px(10.0), bottom: px(33.0) };
                canvas.outline(field, 6.0 * scale, themed(SEPARATOR), 1.0);
                let symbol = RECT { right: field.left + px(26.0), ..field };
                let tint = ink(themed(TERTIARY_TEXT));
                canvas.text("\u{E721}", symbol, &icon_font(12.0 * scale), tint, Align::Center);
            },
            |_, message, wparam: WPARAM, _| {
                if message == WM_COMMAND && (wparam.0 >> 16) as u32 == EN_CHANGE {
                    super::with(|app| app.with_history_view(|view| view.apply_search(app)));
                    return Some(LRESULT(0));
                }
                None
            },
        );
        let style = ES_AUTOHSCROLL as u32 | WS_VISIBLE.0 | WS_TABSTOP.0;
        let search = create_control(w!("EDIT"), "", style, WINDOW_EX_STYLE::default(), view.hwnd);
        let hint = wide("Search clipboard history");
        // EM_SETCUEBANNER, shown also while the field has the keyboard.
        send(search, 0x1501, 1, hint.as_ptr() as isize);

        let style = (LBS_OWNERDRAWVARIABLE | LBS_HASSTRINGS | LBS_NOINTEGRALHEIGHT | LBS_NOTIFY) as u32
            | WS_VISIBLE.0
            | WS_VSCROLL.0
            | WS_TABSTOP.0;
        let list = create_control(w!("LISTBOX"), "Clipboard history", style, WINDOW_EX_STYLE::default(), view.hwnd);
        // SAFETY: giving a control of this thread its identifier.
        unsafe {
            SetWindowLongPtrW(list, GWLP_ID, LIST_ID);
        }
        set_list_drawing(
            list,
            |item| {
                super::with(|app| app.with_history_view(|view| view.draw_row(app, item)));
            },
            |index| {
                let mut height = ROW;
                let mut scale = 1.0;
                super::with(|app| {
                    app.with_history_view(|view| {
                        scale = view.scale.get();
                        if view.item(index, |i| i.kind) == Some(Kind::Image) {
                            height = IMAGE_ROW;
                        }
                    })
                });
                ((height + 2.0) * scale).round() as u32
            },
        );
        subclass(
            list,
            Box::new(|list, message, _, lparam| {
                match message {
                    // The keyboard stays with the search field.
                    WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                        if let Some(row) = item_at(list, lparam.0) {
                            send(list, LB_SETCURSEL, row, 0);
                        }
                        Some(LRESULT(0))
                    }
                    WM_LBUTTONUP => {
                        if let Some(row) = item_at(list, lparam.0) {
                            after(0.0, move || {
                                super::with(|app| {
                                    let mut id = None;
                                    app.with_history_view(|view| id = view.item(row, |i| i.id));
                                    if let Some(id) = id {
                                        app.choose(id, Choice::Standard);
                                    }
                                });
                            });
                        }
                        Some(LRESULT(0))
                    }
                    WM_RBUTTONDOWN => {
                        if let Some(row) = item_at(list, lparam.0) {
                            send(list, LB_SETCURSEL, row, 0);
                        }
                        Some(LRESULT(0))
                    }
                    WM_CONTEXTMENU => {
                        super::with(|app| app.with_history_view(|view| view.row_menu(app, lparam.0)));
                        Some(LRESULT(0))
                    }
                    WM_MOUSEMOVE => {
                        let row = item_at(list, lparam.0);
                        super::with(|app| app.with_history_view(|view| view.hover(row)));
                        None
                    }
                    _ => None,
                }
            }),
        );

        let notice = Surface::new(view.hwnd, |canvas| canvas.fill(canvas.bounds(), window_fill()), |_, _, _, _| None);
        let message_text = text(notice.hwnd, "", Style::new(13.0, themed(SECONDARY_TEXT), plain()), Align::Center);
        let notice_button = Button::new(notice.hwnd, "Turn On", move |canvas, state| {
            let scale = f64::from(canvas.height) / 30.0;
            let font = Font::semibold(13.0 * scale);
            let label = Label { text: "Turn On", font, color: themed(TEXT), prominent: true, scale };
            paint_label(canvas, state, plain(), label);
        })
        .on_click(|| {
            after(0.0, || {
                super::with(|app| {
                    app.change_settings(|s| s.clipboard_enabled = true);
                    app.refresh_history();
                });
            });
        });

        let warning = Surface::new(
            view.hwnd,
            |canvas| {
                canvas.fill(canvas.bounds(), window_fill());
                canvas.fill(RECT { bottom: 1, ..canvas.bounds() }, themed(SEPARATOR));
            },
            |_, _, _, _| None,
        );
        let warning_text = text(warning.hwnd, "", Style::new(12.0, themed(DANGER), plain()), Align::Left);
        show(warning.hwnd, false);

        let footer = Surface::new(
            view.hwnd,
            |canvas| {
                canvas.fill(canvas.bounds(), window_fill());
                canvas.fill(RECT { bottom: 1, ..canvas.bounds() }, themed(SEPARATOR));
            },
            |_, _, _, _| None,
        );
        let count = text(footer.hwnd, "", Style::new(11.0, themed(TERTIARY_TEXT), plain()), Align::Left);
        let clear = Button::new(footer.hwnd, "Clear", |_, _| {}).on_click(|| {
            super::with(|app| app.with_history_view(|view| view.clear_pressed(app)));
        });
        tooltip(clear.hwnd, "Remove everything that isn't pinned");

        HistoryView {
            view,
            search,
            list,
            notice,
            message_text,
            notice_button,
            warning,
            warning_text,
            footer,
            count,
            clear,
            scale: Cell::new(1.0),
            confirming_clear: Cell::new(false),
            message: Debounce::default(),
            items: RefCell::default(),
            shown: RefCell::default(),
            icons: RefCell::default(),
            pictures: RefCell::default(),
            hovered: Cell::new(None),
        }
    }

    pub fn layout(&self, scale: f64) {
        self.scale.set(scale);
        let px = |v: f64| (v * scale).round() as i32;
        let (width, height) = client_size(self.view.hwnd);
        move_window(self.search, px(36.0), px(12.0), width - px(52.0), px(17.0));
        set_font(self.search, 13.0 * scale, 400);
        let (top, bottom) = (px(SEARCH), px(FOOTER));
        let area = (height - top - bottom).max(0);
        move_window(self.list, px(4.0), top, width - px(4.0), area);
        move_window(self.notice.hwnd, 0, top, width, area);
        set_label_font(self.message_text, Font::ui(13.0 * scale));
        move_window(self.message_text, px(30.0), px(86.0), width - px(60.0), px(140.0));
        self.notice_button.place((width - px(110.0)) / 2, px(236.0), px(110.0), px(30.0));
        move_window(self.footer.hwnd, 0, height - bottom, width, bottom);
        set_label_font(self.count, Font::ui(11.0 * scale));
        move_window(self.count, px(10.0), px(7.0), px(260.0), px(16.0));
        self.clear.place(width - px(104.0), px(3.0), px(96.0), px(22.0));
        set_label_font(self.warning_text, Font::ui(12.0 * scale));
        self.apply_colors();
    }

    /// Shows or removes the message about a pick that was not pasted, below the list.
    fn show_warning(&self, app: &App) {
        let problem = app.paste_problem();
        let scale = self.scale.get();
        let px = |v: f64| (v * scale).round() as i32;
        let (width, height) = client_size(self.view.hwnd);
        let (top, bottom) = (px(SEARCH), px(FOOTER));
        let taken = if problem.is_some() { px(WARNING) } else { 0 };
        if let Some(problem) = problem {
            set_text(self.warning_text, problem.explain());
        }
        move_window(self.list, px(4.0), top, width - px(4.0), (height - top - bottom - taken).max(0));
        move_window(self.warning.hwnd, 0, height - bottom - taken, width, taken);
        move_window(self.warning_text, px(10.0), px(7.0), width - px(20.0), (taken - px(10.0)).max(0));
        show(self.warning.hwnd, problem.is_some());
    }

    pub fn apply_colors(&self) {
        set_colors(self.search, themed(TEXT), solid());
        set_colors(self.list, themed(TEXT), solid());
        set_colors(self.message_text, themed(SECONDARY_TEXT), plain());
        set_colors(self.count, themed(TERTIARY_TEXT), plain());
        set_colors(self.warning_text, themed(DANGER), plain());
        style_scrollbars(self.list);
    }

    /// Shows a short message, such as "Copied", where the item count is.
    pub fn say(&self, message: &str) {
        set_text(self.count, message);
        self.message.schedule(1.5, || {
            super::with(|app| app.refresh_history());
        });
    }

    /// The next refresh picks the latest copy.
    pub fn deselect(&self) {
        send(self.list, LB_SETCURSEL, usize::MAX, 0);
    }

    pub fn focus(&self) {
        focus(self.search);
    }

    /// Whether the keyboard is in the list or the search field.
    pub fn owns(&self, window: HWND) -> bool {
        window == self.search || window == self.list
    }

    pub fn reset_search(&self) {
        set_window_text(self.search, "");
    }

    pub fn has_query(&self) -> bool {
        !window_text(self.search).is_empty()
    }

    /// Forgets the loaded entries while the panel is closed.
    pub fn release(&self) {
        self.shown.borrow_mut().clear();
        send(self.list, LB_RESETCONTENT, 0, 0);
        let items = self.items.take();
        drop(items);
        self.icons.borrow_mut().clear();
        self.pictures.borrow_mut().clear();
    }

    /// Reads the history again, keeping the selected entry selected.
    pub fn refresh(&self, app: &App) {
        let selected = self.selected().map(|(id, _)| id);
        let settings = app.settings();
        let items = app.history.borrow().list(settings.sort).unwrap_or_else(|e| {
            eprintln!("{}: reading history failed: {e}", product().name);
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
        let query = window_text(self.search);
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
        self.hovered.set(None);
        send(self.list, WM_SETREDRAW, 0, 0);
        send(self.list, LB_RESETCONTENT, 0, 0);
        let count = self.shown.borrow().len();
        for row in 0..count {
            let title = wide(&self.item(row, heading).unwrap_or_default());
            send(self.list, LB_ADDSTRING, 0, title.as_ptr() as isize);
        }
        send(self.list, WM_SETREDRAW, 1, 0);
        let find = |wanted: &dyn Fn(&Item) -> bool| (0..count).find(|&r| self.item(r, wanted) == Some(true));
        // Otherwise the latest copy, below any pins, so that Return gives it back; a
        // search starts at its best match.
        let row = keep
            .and_then(|id| find(&|i| i.id == id))
            .or_else(|| find(&|i| i.pin.is_none()).filter(|_| query.trim().is_empty()))
            .unwrap_or(0);
        self.select_row(row);
        invalidate(self.list);
        self.show_state(app);
    }

    fn show_state(&self, app: &App) {
        let settings = app.settings();
        let total = self.items.borrow().len();
        let shown = self.shown.borrow().len();
        let notice = if total == 0 && !settings.clipboard_enabled {
            Notice::Off
        } else if total == 0 {
            Notice::Empty
        } else if shown == 0 {
            Notice::NoMatch
        } else {
            Notice::None
        };
        let message = match notice {
            Notice::Off => format!(
                "Clipboard history is off.\n\nWhen on, {} keeps what you copy on this computer only, so you can find \
                 and paste it again. Passwords marked private are skipped.",
                product().name
            ),
            Notice::Empty => "Nothing yet. Copy something and it will appear here.".to_owned(),
            Notice::NoMatch => "No matches.".to_owned(),
            Notice::None => String::new(),
        };
        let blocking = notice != Notice::None;
        show(self.list, !blocking);
        show(self.notice.hwnd, blocking);
        set_text(self.message_text, &message);
        show(self.notice_button.hwnd, notice == Notice::Off);
        invalidate(self.notice.hwnd);
        let mut status = match total {
            1 => "1 item".to_owned(),
            n => format!("{n} items"),
        };
        if !settings.clipboard_enabled {
            status.push_str("  \u{b7}  Recording off");
        } else if settings.paused {
            status.push_str("  \u{b7}  Paused");
        }
        set_text(self.count, &status);
        show(self.clear.hwnd, total != 0);
        self.show_clear_title();
    }

    fn show_clear_title(&self) {
        let confirming = self.confirming_clear.get();
        let title = if confirming { "Confirm clear" } else { "Clear" };
        let scale = self.scale.get();
        set_window_text(self.clear.hwnd, title);
        self.clear.set_paint(move |canvas, state| {
            let tint = themed(if confirming { DANGER } else { SECONDARY_TEXT });
            let font = Font::semibold(11.0 * scale);
            let label = Label { text: title, font, color: tint, prominent: false, scale };
            paint_label(canvas, state, plain(), label);
        });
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
            send(self.list, LB_SETCURSEL, row, 0);
        }
    }

    fn selected_row(&self) -> Option<usize> {
        usize::try_from(send(self.list, LB_GETCURSEL, 0, 0)).ok()
    }

    pub fn move_selection(&self, by: isize) {
        let count = self.shown.borrow().len() as isize;
        if count == 0 {
            return;
        }
        let from = self.selected_row().map_or(-1, |r| r as isize);
        self.select_row((from + by).rem_euclid(count) as usize);
    }

    /// The selected entry and whether it is pinned.
    pub fn selected(&self) -> Option<(i64, bool)> {
        self.item(self.selected_row()?, |i| (i.id, i.pin.is_some()))
    }

    pub fn nth(&self, row: usize) -> Option<i64> {
        self.item(row, |i| i.id)
    }

    pub fn pinned(&self, letter: char) -> Option<i64> {
        self.items.borrow().iter().find(|i| i.pin == Some(letter)).map(|i| i.id)
    }

    /// The whole text, within reason, on hover.
    fn hover(&self, row: Option<usize>) {
        if self.hovered.replace(row) != row {
            let preview = row.and_then(|r| self.item(r, |i| i.text.chars().take(600).collect::<String>()));
            tooltip(self.list, preview.as_deref().unwrap_or(""));
        }
    }

    fn draw_row(&self, app: &App, drawing: &DRAWITEMSTRUCT) {
        let row = drawing.itemID as usize;
        let item = self.item(row, Item::clone);
        let scale = self.scale.get();
        let selected = drawing.itemState.0 & ODS_SELECTED.0 != 0;
        Canvas::paint(drawing.hDC, drawing.rcItem, |canvas| {
            canvas.fill(canvas.bounds(), solid());
            let Some(item) = item else { return };
            let px = |v: f64| (v * scale).round() as i32;
            let mut under = solid();
            let inner =
                RECT { left: px(4.0), top: px(1.0), right: canvas.width - px(4.0), bottom: canvas.height - px(1.0) };
            if selected {
                under = blend(Rgba { a: 0.22, ..themed(ACCENT) }, under);
                canvas.round(inner, 6.0 * scale, under);
            }
            let side = px(if item.kind == Kind::Image { 44.0 } else { 18.0 });
            let left = inner.left + px(6.0);
            let top = (canvas.height - side) / 2;
            let picture = RECT { left, top, right: left + side, bottom: top + side };
            self.draw_picture(app, canvas, &item, picture, under);

            let badge = match item.pin {
                Some(letter) => format!("\u{2605} Ctrl+{}", letter.to_ascii_uppercase()),
                None if row < 9 => format!("Ctrl+{}", row + 1),
                None => String::new(),
            };
            let small = Font::medium(10.5 * scale);
            let badge_width = if badge.is_empty() { 0 } else { text_width(&badge, &small) as i32 + px(4.0) };
            let text_left = picture.right + px(10.0);
            let text_right = inner.right - badge_width - px(10.0);
            let middle = canvas.height / 2;
            let title = RECT { left: text_left, top: middle - px(18.0), right: text_right, bottom: middle };
            let primary = blend(themed(TEXT), under);
            canvas.text(&heading(&item), title, &Font::ui(13.0 * scale), primary, Align::Left);
            let mut from: Vec<String> = Vec::new();
            if item.kind == Kind::Files {
                let files = item.text.lines().count();
                from.push(if files == 1 { "File".to_owned() } else { format!("{files} files") });
            }
            from.extend(item.app_name.clone());
            from.push(ago(item.last_copied, now()));
            let detail = RECT { top: middle, bottom: middle + px(16.0), ..title };
            let secondary = blend(themed(SECONDARY_TEXT), under);
            canvas.text(&from.join("  \u{b7}  "), detail, &Font::ui(10.5 * scale), secondary, Align::Left);
            let hint = RECT { left: text_right, right: inner.right - px(8.0), ..canvas.bounds() };
            canvas.text(&badge, hint, &small, blend(themed(TERTIARY_TEXT), under), Align::Right);
        });
    }

    /// A preview of an image, else the icon of the program it came from.
    fn draw_picture(&self, app: &App, canvas: &Canvas, item: &Item, area: RECT, under: Rgba) {
        // Nothing stays borrowed while loading: asking Windows for an icon can let it
        // deliver other messages, which may draw this list again.
        if item.kind == Kind::Image {
            if !self.pictures.borrow().contains_key(&item.id) {
                let data = app.history.borrow().thumbnail(item.id).ok().flatten();
                let picture = data.and_then(|data| Image::decode(&data));
                self.pictures.borrow_mut().insert(item.id, picture);
            }
            if let Some(Some(picture)) = self.pictures.borrow().get(&item.id) {
                return canvas.image(picture, area);
            }
        }
        if let Some(id) = &item.app_id {
            if !self.icons.borrow().contains_key(id) {
                let icon = app.program_path(id).and_then(|path| file_icon(&path));
                self.icons.borrow_mut().insert(id.clone(), icon);
            }
            if let Some(Some(icon)) = self.icons.borrow().get(id) {
                // The canvas draws it before the icon can be released.
                return canvas.icon(icon.0, area);
            }
        }
        let tint = blend(themed(SECONDARY_TEXT), under);
        let size = f64::from(area.bottom - area.top).min(18.0 * self.scale.get()) * 0.85;
        canvas.text("\u{E77F}", area, &icon_font(size), tint, Align::Center);
    }

    fn row_menu(&self, app: &App, lparam: isize) {
        let Some((id, pinned)) = self.selected() else { return };
        let at = if lparam == -1 {
            // From the keyboard: under the selected row.
            let mut area = RECT::default();
            send(self.list, LB_GETITEMRECT, self.selected_row().unwrap_or(0), std::ptr::from_mut(&mut area) as isize);
            let window = blankr_ui::win::window_rect(self.list);
            POINT { x: window.left + area.left, y: window.top + area.bottom }
        } else {
            cursor_position()
        };
        let pin = if pinned { "Unpin\tAlt+P" } else { "Pin\tAlt+P" };
        let items = [
            MenuItem::new(1, "Copy"),
            MenuItem::new(2, "Paste\tAlt+Enter"),
            MenuItem::new(3, "Paste as Plain Text\tAlt+Shift+Enter"),
            MenuItem::new(4, pin),
            MenuItem::new(5, "Delete\tCtrl+Del"),
        ];
        let Some(owner) = app.panel() else { return };
        match popup_menu(owner, at, &items) {
            Some(1) => app.choose(id, Choice::Copy),
            Some(2) => app.choose(id, Choice::Paste),
            Some(3) => app.choose(id, Choice::PastePlain),
            Some(4) => app.toggle_pin(id, pinned),
            Some(5) => app.delete_item(id),
            _ => {}
        }
    }
}
