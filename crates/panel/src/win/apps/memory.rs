//! The Memory card at the top of the App Manager's list (Windows): one line when closed,
//! the figures of `blankr_core::memory` when opened. It reads Windows with a few calls
//! (`GlobalMemoryStatusEx`, `GetPerformanceInfo`, `EnumPageFilesW` and one look at the
//! "Memory Compression" process) and only when the App Manager refreshes, which it does
//! every 3 seconds while the tab is in view. No timer of its own.

use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;

use blankr_core::memory::{Figures, Pressure, WindowsRaw};
use blankr_core::theme::{ACCENT, DANGER, GOOD, Pair, Rgba, SECONDARY_TEXT, TEXT, WARNING, rgb};
use blankr_monitor::format::{MEMORY, bytes};
use blankr_ui::win::windows::Win32::Foundation::{CloseHandle, RECT};
use blankr_ui::win::windows::Win32::System::ProcessStatus::{
    ENUM_PAGE_FILE_INFORMATION, GetPerformanceInfo, GetProcessMemoryInfo, K32EnumPageFilesW, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS,
};
use blankr_ui::win::windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use blankr_ui::win::windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use blankr_ui::win::windows::core::{BOOL, PCWSTR};
use blankr_ui::win::{Canvas, Surface, themed, tooltip};

use super::super::page::{Column, Style, backdrop, symbol_button};
use super::read;

const HEAD: f64 = 34.0;
const LINE: f64 = 19.0;
const PAD: f64 = 12.0;
const VALUES: f64 = 118.0;
const SWAP_GAP: f64 = 10.0;
const PURPLE: Pair = Pair { light: rgb(0xAF52DE), dark: rgb(0xBF5AF2) };
const ORANGE: Rgba = rgb(0xE8871E);

/// What Windows says about memory right now. `None` only if even the basics are missing.
pub fn read() -> Option<WindowsRaw> {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: the structure states its own size.
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    let cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
    let mut info = PERFORMANCE_INFORMATION { cb, ..Default::default() };
    // SAFETY: the structure states its own size.
    let info = unsafe { GetPerformanceInfo(&mut info, cb) }.ok().map(|()| info);
    let pages = |count: usize| info.map(|i| count as u64 * i.PageSize as u64);
    let files = page_files();
    Some(WindowsRaw {
        total: status.ullTotalPhys,
        available: status.ullAvailPhys,
        commit_used: info.and_then(|i| pages(i.CommitTotal)),
        commit_limit: info.and_then(|i| pages(i.CommitLimit)),
        page_file_used: files.and_then(|(used, _)| pages(used)),
        page_file_total: files.and_then(|(_, size)| pages(size)),
        compressed: compressed(),
    })
}

/// Pages in use and pages of space, across all page files.
fn page_files() -> Option<(usize, usize)> {
    unsafe extern "system" fn add(total: *mut c_void, file: *mut ENUM_PAGE_FILE_INFORMATION, _: PCWSTR) -> BOOL {
        // SAFETY: `total` is the pair passed below, and `file` is valid during the call.
        unsafe {
            let total = &mut *total.cast::<(usize, usize)>();
            total.0 += (*file).TotalInUse;
            total.1 += (*file).TotalSize;
        }
        true.into()
    }
    let mut sums = (0usize, 0usize);
    // SAFETY: the callback only runs during this call, while `sums` is alive.
    let listed = unsafe { K32EnumPageFilesW(Some(add), (&raw mut sums).cast()) };
    listed.as_bool().then_some(sums)
}

/// RAM held by Windows' memory compression: the working set of the "Memory Compression"
/// process. Windows may not let a normal program look at it; then this is `None`.
fn compressed() -> Option<u64> {
    let (pid, ..) =
        read::processes().into_iter().find(|(_, _, name)| name.eq_ignore_ascii_case("Memory Compression"))?;
    let process = read::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut counters =
        PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: the structure states its own size.
    let cb = counters.cb;
    let got = unsafe { GetProcessMemoryInfo(process, &mut counters, cb) };
    // SAFETY: a handle opened above.
    unsafe {
        let _ = CloseHandle(process);
    }
    got.ok().map(|()| counters.WorkingSetSize as u64)
}

fn pressure_color(pressure: Option<Pressure>) -> Rgba {
    match pressure {
        Some(Pressure::Normal) => themed(GOOD),
        Some(Pressure::Warning) => themed(WARNING),
        Some(Pressure::Critical) => themed(DANGER),
        None => Rgba { a: 0.4, ..themed(SECONDARY_TEXT) },
    }
}

/// A thin bar: a groove with coloured shares of it, one after another.
fn bar(c: &mut Column, (x, y, width, height): (f64, f64, f64, f64), shares: Vec<(f64, Rgba)>, wash: Rgba) -> Surface {
    let surface = Surface::new(
        c.view.hwnd,
        move |canvas: &Canvas| {
            backdrop(canvas, wash);
            let area = canvas.bounds();
            let (span, radius) = (f64::from(area.right - area.left), f64::from(area.bottom - area.top) / 2.0);
            canvas.round(area, radius, Rgba { a: 0.1, ..themed(TEXT) });
            // Each share is drawn from the left edge to where it ends, longest first.
            let mut end = 0.0;
            let ends: Vec<f64> = shares
                .iter()
                .map(|(share, _)| {
                    end += share;
                    end
                })
                .collect();
            for ((_, color), end) in shares.iter().zip(&ends).rev() {
                let right = area.left + (end * span).round() as i32;
                if right > area.left {
                    canvas.round(RECT { right, ..area }, radius, *color);
                }
            }
        },
        |_, _, _, _| None,
    );
    c.place(surface.hwnd, x, y, width, height);
    surface
}

/// Lays the card out from `c.y` and moves `c.y` below it. `toggle` opens or closes it.
pub fn fill(c: &mut Column, f: &Figures, expanded: bool, wash: Rgba, toggle: Rc<dyn Fn()>) {
    let (left, width) = (super::MARGIN, c.width() - 2.0 * super::MARGIN);
    let top = c.y;
    let size = |b: u64| bytes(b as f64, MEMORY);
    let quiet = Style::new(11.0, themed(SECONDARY_TEXT), wash);
    let plain = Style::new(11.0, themed(TEXT), wash);

    // The closed card: a coloured dot, one line, and the arrow.
    c.text_at("\u{25CF}", left + PAD - 2.0, top + 9.0, 16.0, Style::new(11.0, pressure_color(f.pressure), wash));
    let summary = f.summary(&size);
    c.text_at(
        &summary,
        left + PAD + 14.0,
        top + 9.0,
        width - 2.0 * PAD - 44.0,
        Style { size: 11.0, weight: 400, ..plain },
    );
    let shared = Rc::new(Cell::new(c.scale));
    let arrow = symbol_button(
        c.view.hwnd,
        "Memory details",
        if expanded { "\u{E70E}" } else { "\u{E70D}" },
        11.0,
        shared,
        move || wash,
    )
    .on_click(move || toggle());
    c.place(arrow.hwnd, left + width - 38.0, top + 5.0, 26.0, 24.0);
    tooltip(arrow.hwnd, if expanded { "Hide memory details" } else { "Show memory details" });
    c.y = top + HEAD;

    if expanded {
        let rows = f.rows(&size);
        let [busy, squeezed, free] = f.bar();
        let inside = left + PAD;
        let span = width - 2.0 * PAD;
        let available = Rgba { a: 0.3, ..themed(TEXT) };
        bar(
            c,
            (inside, top + HEAD + 2.0, span, 8.0),
            vec![(busy, themed(ACCENT)), (squeezed, themed(PURPLE)), (free, available)],
            wash,
        );
        for (i, (name, color)) in [("In use", themed(ACCENT)), ("Compressed", themed(PURPLE)), ("Available", available)]
            .into_iter()
            .enumerate()
        {
            let x = inside + [0.0, 74.0, 168.0][i];
            c.text_at("\u{25CF}", x - 1.0, top + HEAD + 13.0, 14.0, Style::new(9.0, color, wash));
            c.text_at(name, x + 10.0, top + HEAD + 13.0, 84.0, Style::new(10.5, themed(SECONDARY_TEXT), wash));
        }
        let swap_row = rows.iter().position(|r| r.label == "Page file used").unwrap_or(rows.len());
        let row_top = |i: usize| top + HEAD + 34.0 + i as f64 * LINE + if i > swap_row { SWAP_GAP } else { 0.0 };
        for (i, row) in rows.iter().enumerate() {
            let y = row_top(i);
            let (name, _) = c.text_at(row.label, inside, y, VALUES - PAD, quiet);
            tooltip(name, &row.hint);
            let value = if row.label == "Pressure" {
                c.text_at(
                    "\u{25CF}",
                    left + VALUES - 1.0,
                    y,
                    14.0,
                    Style::new(10.0, pressure_color(row.pressure), wash),
                );
                let gauge = (left + width - PAD - 64.0, y + 6.0, 64.0, 4.0);
                tooltip(bar(c, gauge, vec![(f.pressure_fill, pressure_color(row.pressure))], wash).hwnd, &row.hint);
                c.text_at(&row.value, left + VALUES + 14.0, y, width - VALUES - PAD - 86.0, plain).0
            } else {
                c.text_at(&row.value, left + VALUES, y, width - VALUES - PAD, plain).0
            };
            tooltip(value, &row.hint);
        }
        let end = row_top(rows.len());
        let swap = bar(
            c,
            (left + VALUES, row_top(swap_row) + LINE - 2.0, width - VALUES - PAD, 4.0),
            vec![(f.swap_fill(), ORANGE)],
            wash,
        );
        tooltip(swap.hwnd, "Page file in use, out of the space Windows has set aside for it.");
        c.text_at(f.verdict(), inside, end + 4.0, span, Style::new(10.5, themed(SECONDARY_TEXT), wash));
        c.y = end + 4.0 + 28.0 + 6.0;
    }
    c.card(left, top, width);
}
