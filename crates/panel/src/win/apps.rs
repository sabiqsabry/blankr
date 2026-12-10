//! The "App Manager" tab: the apps with a window, how much memory each one (with all its
//! processes) uses, and buttons to quit them. THE SEAM with `app.rs`:
//!
//! - `AppsView::new(parent)` builds the page; `on_show` reads the system and starts a
//!   3-second refresh, `on_hide` stops it and lets go of everything it read.
//! - Nothing runs in the background. "Quit Apps on Close" is not offered on Windows: an app
//!   that has hidden itself in the tray, or sits on another virtual desktop, has no
//!   ordinary visible window, and could not be told from one that was closed. Quitting it
//!   would be wrong, so the tab says "Not available on Windows" instead of guessing.
//!
//! What is decided (grouping, ordering, wording) lives in `blankr_core::apps`; `read.rs`
//! reads Windows.

mod memory;
mod read;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use blankr_core::apps::{Entry, Order, format_percent, format_size, percent, sort};
use blankr_core::memory::windows_figures;
use blankr_core::theme::{IDLE_TAB, Rgba, SECONDARY_TEXT, TEXT, rgb};
use blankr_ui::win::windows::Win32::Foundation::{HWND, RECT};
use blankr_ui::win::windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use blankr_ui::win::windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, HICON, IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MessageBoxW,
};
use blankr_ui::win::windows::core::HSTRING;
use blankr_ui::win::{Align, Button, MenuItem, after, every, popup_menu, stop_timer, themed, tooltip, window_rect};

use super::app::App;
use super::page::{Column, Dropdown, ScrollPage, Style, backdrop, plain, symbol_button, text};
use super::permissions::Blocked;

const MARGIN: f64 = 12.0;
const ROW: f64 = 40.0;
const ORANGE: Rgba = rgb(0xE8871E);
/// How often the list is read while the tab is in view.
const REFRESH: f64 = 3.0;

fn card_color() -> Rgba {
    themed(IDLE_TAB)
}

struct State {
    page: Rc<ScrollPage>,
    scale: Cell<f64>,
    order: Cell<Order>,
    total: Cell<u64>,
    apps: RefCell<Vec<read::App>>,
    /// Icons by program file, destroyed when the tab is hidden.
    icons: RefCell<HashMap<String, isize>>,
    timer: Cell<Option<usize>>,
    /// What the page shows now, so an unchanged page is not rebuilt.
    shown: RefCell<String>,
    /// The Memory card: the latest reading, and whether it is open (kept while running).
    memory: Cell<Option<blankr_core::memory::Figures>>,
    memory_open: Cell<bool>,
}

pub struct AppsView {
    pub page: Rc<ScrollPage>,
    state: Rc<State>,
}

impl AppsView {
    pub fn new(parent: HWND) -> AppsView {
        let page = Rc::new(ScrollPage::new(parent));
        let state = Rc::new(State {
            page: page.clone(),
            scale: Cell::new(1.0),
            order: Cell::new(Order::default()),
            total: Cell::new(0),
            apps: RefCell::default(),
            icons: RefCell::default(),
            timer: Cell::new(None),
            shown: RefCell::default(),
            memory: Cell::new(None),
            memory_open: Cell::new(false),
        });
        AppsView { page, state }
    }

    pub fn layout(&self, scale: f64) {
        self.state.scale.set(scale);
        self.page.layout();
    }

    pub fn on_show(&self, app: &App, scale: f64) {
        let s = &self.state;
        s.scale.set(scale);
        s.order.set(Order::from_index(app.settings().apps_order));
        s.total.set(read::total_memory());
        s.refresh(true);
        if s.timer.get().is_none() {
            let weak = Rc::downgrade(s);
            s.timer.set(Some(every(REFRESH, move || {
                if let Some(s) = weak.upgrade() {
                    s.refresh(false);
                }
            })));
        }
    }

    pub fn on_hide(&self) {
        self.state.stop();
    }

    pub fn refresh_appearance(&self, scale: f64) {
        self.state.scale.set(scale);
        if self.state.timer.get().is_some() {
            self.state.build();
        }
    }
}

fn icon_of(path: &str) -> Option<isize> {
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
    (found != 0 && !info.hIcon.is_invalid()).then_some(info.hIcon.0 as isize)
}

impl State {
    fn stop(&self) {
        if let Some(id) = self.timer.take() {
            stop_timer(id);
        }
        for (_, icon) in self.icons.borrow_mut().drain() {
            // SAFETY: an icon this program asked for.
            unsafe {
                let _ = DestroyIcon(HICON(icon as *mut _));
            }
        }
        self.apps.borrow_mut().clear();
        self.shown.borrow_mut().clear();
    }

    fn refresh(self: &Rc<Self>, force: bool) {
        let mut apps = read::snapshot();
        let mut order: Vec<Entry> = apps
            .iter()
            .enumerate()
            .map(|(i, a)| Entry { id: i as u32, name: a.name.clone(), memory: a.memory })
            .collect();
        sort(&mut order, self.order.get());
        let mut by_index: Vec<Option<read::App>> = apps.drain(..).map(Some).collect();
        *self.apps.borrow_mut() = order.iter().filter_map(|e| by_index[e.id as usize].take()).collect();
        for app in self.apps.borrow().iter() {
            self.icons.borrow_mut().entry(app.key.clone()).or_insert_with(|| icon_of(&app.path).unwrap_or(0));
        }
        // Only what can be seen decides whether the page is built again.
        let total = self.total.get();
        self.memory.set(memory::read().map(|raw| windows_figures(&raw)));
        let mut signature = format!("{:?}|{}", self.order.get(), self.scale.get());
        // What the card shows decides whether the page is built again.
        if let Some(f) = self.memory.get() {
            let size = |b: u64| blankr_monitor::format::bytes(b as f64, blankr_monitor::format::MEMORY);
            signature.push_str(&f.summary(&size));
            if self.memory_open.get() {
                signature.push_str(&format!("{:?}", f.rows(&size)));
            }
        }
        signature.push_str(&self.memory_open.get().to_string());
        for a in self.apps.borrow().iter() {
            signature.push_str(&format!("|{}:{}:{}", a.key, format_percent(percent(a.memory, total)), a.pids.len()));
        }
        if force || *self.shown.borrow() != signature {
            *self.shown.borrow_mut() = signature;
            self.build();
        }
    }

    fn build(self: &Rc<Self>) {
        self.page.build(self.scale.get(), |c| self.fill(c));
    }

    fn find<T>(&self, key: &str, get: impl FnOnce(&read::App) -> T) -> Option<T> {
        self.apps.borrow().iter().find(|a| a.key == key).map(get)
    }

    fn soon(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        after(0.9, move || {
            if let Some(s) = weak.upgrade().filter(|s| s.timer.get().is_some()) {
                s.refresh(false);
            }
        });
    }

    fn quit(self: &Rc<Self>, key: &str) {
        match self.find(key, read::quit) {
            Some(Ok(())) => self.soon(),
            Some(Err(blocked)) => self.explain(blocked),
            None => {}
        }
    }

    /// Says why Windows would not do it.
    fn explain(&self, blocked: Blocked) {
        let owner = self.page.view.hwnd;
        // SAFETY: a plain message box.
        unsafe {
            let _ = MessageBoxW(
                Some(owner),
                &HSTRING::from(blocked.why()),
                &HSTRING::from("Not allowed"),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    fn ask_force(self: &Rc<Self>, key: &str) {
        let Some(name) = self.find(key, |a| a.name.clone()) else { return };
        let message = format!(
            "Force quit \u{201C}{name}\u{201D}?\n\nThe app closes at once and gets no chance to save. \
             Any unsaved work in it will be lost. Use Quit first if you can."
        );
        let owner = self.page.view.hwnd;
        // SAFETY: a plain message box, with "No" as the default.
        let answer = unsafe {
            MessageBoxW(
                Some(owner),
                &HSTRING::from(message),
                &HSTRING::from("Force Quit"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        if answer == IDYES {
            match self.find(key, read::force_quit) {
                Some(Ok(())) => self.soon(),
                Some(Err(blocked)) => self.explain(blocked),
                None => {}
            }
        }
    }

    fn next_order(self: &Rc<Self>, order: Order) {
        self.order.set(order);
        let index = order.index();
        super::with(|app| app.change_settings(|s| s.apps_order = index));
        self.refresh(true);
    }

    fn fill(self: &Rc<Self>, c: &mut Column) {
        let width = c.width() - 2.0 * MARGIN;
        let wash = card_color();
        let total = self.total.get();
        c.y = MARGIN;

        // The switch is a macOS feature, and says so.
        let top = c.y;
        c.text_at(
            "Quit Apps on Close",
            MARGIN + 14.0,
            top + 9.0,
            width - 28.0,
            Style::new(12.5, themed(TEXT), wash).semibold(),
        );
        c.text_at(
            "Not available on Windows.",
            MARGIN + 14.0,
            top + 28.0,
            width - 28.0,
            Style::new(11.0, themed(SECONDARY_TEXT), wash),
        );
        c.y = top + 52.0;
        c.card(MARGIN, top, width);
        c.y += 10.0;

        let count = self.apps.borrow().len();
        let summary = if count == 1 { "1 app".to_owned() } else { format!("{count} apps") };
        c.text_at(&summary, MARGIN + 2.0, c.y + 4.0, 100.0, Style::new(11.0, themed(SECONDARY_TEXT), plain()));
        let choices: Vec<String> = (0..3).map(|i| Order::from_index(i).label().to_owned()).collect();
        let me = self.clone();
        let menu = Dropdown { name: "Order", choices, selected: self.order.get().index() as usize, wash: || plain() };
        c.dropdown(menu, c.width() - MARGIN - 170.0, 170.0, move |i| me.next_order(Order::from_index(i as u32)));
        c.y += 32.0;

        if let Some(f) = self.memory.get() {
            let me = self.clone();
            let toggle = Rc::new(move || {
                me.memory_open.set(!me.memory_open.get());
                me.refresh(true);
            });
            memory::fill(c, &f, self.memory_open.get(), wash, toggle);
            c.y += 5.0;
        }

        let scale = c.scale;
        let shared = Rc::new(Cell::new(scale));
        for a in self.apps.borrow().iter() {
            let top = c.y;
            let left = MARGIN + 10.0;
            // The icon.
            let icon = self.icons.borrow().get(&a.key).copied().unwrap_or(0);
            let glyph = Button::new(c.view.hwnd, &a.name, move |canvas, _| {
                backdrop(canvas, card_color());
                if icon != 0 {
                    canvas.icon(
                        HICON(icon as *mut _),
                        RECT { left: 0, top: 0, right: canvas.width, bottom: canvas.height },
                    );
                }
            });
            c.place(glyph.hwnd, left, top + 9.0, 22.0, 22.0);

            let stats = MARGIN + width - 124.0;
            c.text_at(
                &a.name,
                left + 30.0,
                top + 4.0,
                stats - left - 34.0,
                Style::new(12.5, themed(TEXT), wash).semibold(),
            );
            let n = a.pids.len();
            let processes = if n == 1 { "1 process".to_owned() } else { format!("{n} processes") };
            c.text_at(
                &processes,
                left + 30.0,
                top + 21.0,
                stats - left - 34.0,
                Style::new(10.5, themed(SECONDARY_TEXT), wash),
            );
            let share = percent(a.memory, total);
            let tint = if share >= 20.0 { ORANGE } else { themed(TEXT) };
            for (content, y, style) in [
                (format_percent(share), top + 4.0, Style::new(12.0, tint, wash).semibold()),
                (format_size(a.memory), top + 21.0, Style::new(10.5, themed(SECONDARY_TEXT), wash)),
            ] {
                let style = Style { size: style.size * scale, ..style };
                let label = text(c.view.hwnd, &content, style, Align::Right);
                c.place(label, stats, y, 62.0, 15.0);
            }

            let key = a.key.clone();
            let me = self.clone();
            let more = symbol_button(c.view.hwnd, "More", "\u{E712}", 12.0, shared.clone(), card_color);
            let (more_key, more_me) = (key.clone(), me.clone());
            let more = more.on_click(move || more_me.pop_menu(&more_key, None));
            c.place(more.hwnd, MARGIN + width - 58.0, top + 8.0, 24.0, 24.0);
            tooltip(more.hwnd, "Quit or Force Quit");
            let quit = symbol_button(c.view.hwnd, "Quit", "\u{E711}", 12.0, shared.clone(), card_color);
            let quit = quit.on_click({
                let (key, me) = (key.clone(), me.clone());
                move || me.quit(&key)
            });
            let quit = quit.on_menu(move |at| me.pop_menu(&key, Some(at)));
            c.place(quit.hwnd, MARGIN + width - 32.0, top + 8.0, 24.0, 24.0);
            tooltip(quit.hwnd, "Quit (right-click for Force Quit)");

            c.y = top + ROW;
            c.card(MARGIN, top, width);
            c.y += 5.0;
        }
        c.y += 6.0;
    }

    /// Quit and Force Quit, under the "more" button or where it was right-clicked.
    fn pop_menu(self: &Rc<Self>, key: &str, at: Option<blankr_ui::win::windows::Win32::Foundation::POINT>) {
        let owner = self.page.view.hwnd;
        let at = at.unwrap_or_else(|| {
            let r = window_rect(owner);
            blankr_ui::win::windows::Win32::Foundation::POINT { x: r.right - 90, y: r.top + 60 }
        });
        let items = [MenuItem::new(1, "Quit"), MenuItem::new(2, "Force Quit\u{2026}")];
        let key = key.to_owned();
        let me = self.clone();
        // Acting after the menu has closed, as the page may be rebuilt meanwhile.
        match popup_menu(owner, at, &items) {
            Some(1) => after(0.0, move || me.quit(&key)),
            Some(2) => after(0.0, move || me.ask_force(&key)),
            _ => 0,
        };
    }
}
