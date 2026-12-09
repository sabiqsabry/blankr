//! The floating panel beside the tray icon. It floats above other windows until the user
//! closes it or leaves it: a click elsewhere, another tray icon or another program (see
//! `crate::dismissal` and `dismiss.rs`). It opens and closes at once, without animation.
//! With glass on, all of it shows Windows' frosted material.

use std::cell::Cell;
use std::rc::Rc;

use blankr_core::theme::{ACCENT, BASE, IDLE_TAB, Rgba, SECONDARY_TEXT, SELECTED_TAB, SEPARATOR, TEXT};
use blankr_ui::product;
use blankr_ui::win::windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use blankr_ui::win::windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use blankr_ui::win::windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use blankr_ui::win::windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::*;
use blankr_ui::win::{
    Align, Button, Surface, WindowSpec, after, apply_glass, blend, client_size, colorref, create_window,
    cursor_position, dpi_scale, icon_font, ink, invalidate, is_glass, move_window, send, surface_message,
    test_directory, themed, tooltip, window_fill,
};

use super::app::Page;

pub const WIDTH: f64 = 380.0;
pub const HEIGHT: f64 = 500.0;
pub const HEADER: f64 = 44.0;
/// The gap between the panel and the edge of the screen.
const MARGIN: f64 = 8.0;

/// The tabs in order: what each is called, its symbol and its page.
const TABS: [(&str, &str, Page); 7] = [
    ("Quick Notes", "\u{E70B}", Page::Notes),
    ("Clipboard History", "\u{E77F}", Page::Clipboard),
    (blankr_recorder::text::TAB, "\u{E7C8}", Page::Recorder),
    ("System Monitor", "\u{E9D9}", Page::System),
    ("App Manager", "\u{E7B8}", Page::Apps),
    ("Cleaner", "\u{E74D}", Page::Cleaner),
    ("Other", "\u{E71D}", Page::Other),
];
const TAB_WIDTH: f64 = 38.0;

/// What the header's buttons need to know to draw themselves.
struct Header {
    page: Cell<Page>,
    scale: Cell<f64>,
}

pub struct PanelWindow {
    pub hwnd: HWND,
    header: Surface,
    tabs: [Button; TABS.len()],
    gear: Button,
    state: Rc<Header>,
}

impl PanelWindow {
    pub fn new() -> PanelWindow {
        let quiet = test_directory().is_some();
        let topmost = if quiet { WINDOW_EX_STYLE::default() } else { WS_EX_TOPMOST };
        let title = format!("{} panel", product().name);
        let hwnd = create_window(
            WindowSpec {
                class: "Blankr.Panel",
                title: &title,
                // A sizing frame that is never shown or grabbed: Windows puts its material
                // behind windows that have one.
                style: WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
                ex_style: topmost | WS_EX_TOOLWINDOW,
                frame: RECT { left: 0, top: 0, right: 380, bottom: 500 },
                parent: None,
            },
            Box::new(|hwnd, message, wparam: WPARAM, lparam| match message {
                WM_ACTIVATE => {
                    let active = wparam.0 & 0xFFFF != 0;
                    after(0.0, move || {
                        super::with(|app| if active { app.became_key() } else { app.resigned_key() });
                    });
                    None
                }
                // Always drawn as the active window, so the glass doesn't turn flat
                // while the panel is open beside other programs. The -1 stops
                // Windows from painting its own frame over the panel's edges.
                // SAFETY: the usual handling of this message for this window.
                WM_NCACTIVATE => Some(unsafe { DefWindowProcW(hwnd, message, WPARAM(1), LPARAM(-1)) }),
                // All of the window is the panel's own to draw, and none of it resizes.
                WM_NCCALCSIZE => Some(LRESULT(0)),
                WM_NCHITTEST => Some(LRESULT(HTCLIENT as isize)),
                // A menu of the panel's, which a recording leaves out too.
                WM_ENTERIDLE => {
                    super::recorder::menu_opened(wparam, lparam);
                    None
                }
                WM_CLOSE => {
                    super::with(|app| app.hide());
                    Some(LRESULT(0))
                }
                // The panel places itself; only its contents need to follow.
                WM_DPICHANGED => {
                    after(0.0, || {
                        super::with(|app| app.rescaled());
                    });
                    Some(LRESULT(0))
                }
                _ => surface_message(hwnd, message, wparam, lparam, &|canvas| {
                    canvas.fill(canvas.bounds(), window_fill());
                }),
            }),
        );
        // SAFETY: appearance of this program's window.
        unsafe {
            let corners = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::from_ref(&corners).cast(),
                size_of_val(&corners) as u32,
            );
        }
        let state = Rc::new(Header { page: Cell::new(Page::Notes), scale: Cell::new(1.0) });
        let painted = state.clone();
        let header = Surface::new(
            hwnd,
            move |canvas| {
                canvas.fill(canvas.bounds(), window_fill());
                let mut line = canvas.bounds();
                line.top = line.bottom - 1;
                canvas.fill(line, themed(SEPARATOR));
                // The trough the tabs sit in.
                let scale = painted.scale.get();
                let (left, width) = tab_span(scale, canvas.width);
                let top = (canvas.height - (28.0 * scale) as i32) / 2;
                let trough = RECT {
                    left: left - (2.0 * scale) as i32,
                    top,
                    right: left + width + (2.0 * scale) as i32,
                    bottom: top + (28.0 * scale) as i32,
                };
                canvas.round(trough, 7.0 * scale, themed(IDLE_TAB));
            },
            |_, _, _, _| None,
        );
        let tabs = TABS.map(|(title, glyph, page)| {
            let state = state.clone();
            let button = Button::new(header.hwnd, title, move |canvas, button| {
                let scale = state.scale.get();
                // The same two layers as the trough around it.
                canvas.fill(canvas.bounds(), window_fill());
                canvas.fill(canvas.bounds(), themed(IDLE_TAB));
                let selected = state.page.get() == page;
                if selected {
                    canvas.round(canvas.bounds(), 5.0 * scale, themed(SELECTED_TAB));
                    canvas.outline(canvas.bounds(), 5.0 * scale, themed(SEPARATOR), 1.0);
                    // A short accent line under the open tab.
                    let middle = canvas.width / 2;
                    let half = (7.0 * scale).round() as i32;
                    let low = canvas.height - (2.0 * scale).round() as i32;
                    let line = RECT {
                        left: middle - half,
                        top: low - (2.0 * scale).round() as i32,
                        right: middle + half,
                        bottom: low,
                    };
                    canvas.round(line, scale, themed(ACCENT));
                } else if button.hover {
                    canvas.round(canvas.bounds(), 5.0 * scale, Rgba { a: 0.06, ..themed(TEXT) });
                }
                if button.focused {
                    canvas.outline(canvas.bounds(), 5.0 * scale, themed(ACCENT), scale.max(1.0));
                }
                let color = themed(if selected { ACCENT } else { SECONDARY_TEXT });
                let mut area = canvas.bounds();
                area.bottom -= (2.0 * scale).round() as i32;
                canvas.text(glyph, area, &icon_font(14.0 * scale), ink(color), Align::Center);
            })
            .on_click(move || {
                super::with(|app| app.show(page));
            });
            tooltip(button.hwnd, title);
            button
        });
        let painted = state.clone();
        let gear = Button::new(header.hwnd, "Settings", move |canvas, state| {
            let scale = painted.scale.get();
            canvas.fill(canvas.bounds(), window_fill());
            let active = painted.page.get() == Page::Settings;
            let accent = themed(ACCENT);
            if active {
                canvas.round(canvas.bounds(), 5.0 * scale, Rgba { a: 0.12, ..accent });
            }
            if state.hover || state.pressed {
                canvas.round(canvas.bounds(), 5.0 * scale, Rgba { a: 0.07, ..themed(TEXT) });
            }
            if state.focused {
                canvas.outline(canvas.bounds(), 5.0 * scale, accent, scale.max(1.0));
            }
            let tint = if active { accent } else { ink(themed(SECONDARY_TEXT)) };
            canvas.text("\u{E713}", canvas.bounds(), &icon_font(14.0 * scale), tint, Align::Center);
        })
        .on_click(|| {
            super::with(|app| app.toggle_settings());
        });
        tooltip(gear.hwnd, "Settings (Ctrl+,)");
        PanelWindow { hwnd, header, tabs, gear, state }
    }

    pub fn scale(&self) -> f64 {
        self.state.scale.get()
    }

    /// The area below the header, where pages go: left, top, width, height.
    pub fn page_area(&self) -> (i32, i32, i32, i32) {
        let (width, height) = client_size(self.hwnd);
        let top = (HEADER * self.scale()).round() as i32;
        (0, top, width, (height - top).max(0))
    }

    /// Positions the header for the display the panel is on.
    pub fn layout(&self) {
        let scale = dpi_scale(self.hwnd);
        self.state.scale.set(scale);
        let px = |v: f64| (v * scale).round() as i32;
        let (width, _) = client_size(self.hwnd);
        move_window(self.header.hwnd, 0, 0, width, px(HEADER));
        let (mut x, _) = tab_span(scale, width);
        for button in &self.tabs {
            button.place(x, px(HEADER / 2.0 - 12.0), px(TAB_WIDTH), px(24.0));
            x += px(TAB_WIDTH);
        }
        self.gear.place(width - px(36.0), px(9.0), px(26.0), px(26.0));
        self.apply_glass();
    }

    pub fn show_page(&self, page: Page) {
        self.state.page.set(page);
        self.tabs.iter().for_each(|t| invalidate(t.hwnd));
        invalidate(self.gear.hwnd);
    }

    /// Puts the glass, or the solid color, behind the panel.
    pub fn apply_glass(&self) {
        apply_glass(self.hwnd);
    }

    pub fn theme_changed(&self) {
        let border = colorref(blend(themed(SEPARATOR), themed(BASE)));
        // SAFETY: a color attribute of this window (Windows 11; ignored before).
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_BORDER_COLOR,
                std::ptr::from_ref(&border).cast(),
                size_of::<COLORREF>() as u32,
            );
        }
        self.apply_glass();
    }

    pub fn visible(&self) -> bool {
        blankr_ui::win::is_visible(self.hwnd)
    }

    /// Opens beside the tray icon, on that screen, whichever edge the taskbar is on.
    pub fn place_near(&self, icon: Option<RECT>) {
        let anchor = icon.map(|r| POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 });
        let point = anchor.unwrap_or_else(cursor_position);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut dpi, mut other) = (96, 96);
        // SAFETY: queries about the screen under a point.
        unsafe {
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            let _ = GetMonitorInfoW(monitor, &mut info);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut other);
        }
        let scale = f64::from(dpi.max(96)) / 96.0;
        let px = |v: f64| (v * scale).round() as i32;
        let area = info.rcWork;
        let margin = px(MARGIN);
        let width = px(WIDTH);
        let height = px(HEIGHT).min(area.bottom - area.top - 2 * margin);
        let rightmost = area.right - width - margin;
        let x =
            anchor.map_or(rightmost, |a| a.x - width / 2).clamp(area.left + margin, rightmost.max(area.left + margin));
        // Against the top edge only when the icon is up there.
        let low = anchor.is_none_or(|a| a.y > (area.top + area.bottom) / 2);
        let y = if low { area.bottom - height - margin } else { area.top + margin };
        // Twice: moving to a screen with other scaling can resize the window on the way.
        move_window(self.hwnd, x, y, width, height);
        move_window(self.hwnd, x, y, width, height);
    }

    pub fn show(&self) {
        // SAFETY: showing this program's window.
        unsafe {
            if test_directory().is_some() {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
        // Frosted even if another program keeps the keyboard.
        if is_glass() {
            send(self.hwnd, WM_NCACTIVATE, 1, 0);
        }
    }

    pub fn take_keyboard(&self) {
        if self.visible() && test_directory().is_none() {
            // SAFETY: bringing this program's window forward.
            unsafe {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
    }

    pub fn hide(&self) {
        blankr_ui::win::show(self.hwnd, false);
    }

    pub fn has_keyboard(&self) -> bool {
        // SAFETY: a query.
        unsafe { GetForegroundWindow() == self.hwnd }
    }
}

/// Where the row of tabs starts and how wide it is, centered in the header.
fn tab_span(scale: f64, width: i32) -> (i32, i32) {
    let total = (TAB_WIDTH * scale).round() as i32 * TABS.len() as i32;
    ((width - total) / 2, total)
}
