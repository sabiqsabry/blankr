//! The Memory card at the top of the App Manager (macOS): one line when closed, the
//! figures of `blankr_core::memory` when opened. It reads the Mac with a handful of calls
//! (`host_statistics64` and four `sysctl`s) and only when the page asks, which it does on
//! the App Manager's own tick (on showing the tab, then every 3 seconds) while the tab is in
//! view. No timer of its own.
//! Whether it is open is remembered while the program runs.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::CStr;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::time::Instant;

use blankr_core::memory::{Figures, MacRaw, Pressure, Row, mac_figures};
use blankr_monitor::format::{MEMORY, bytes};
use blankr_ui::mac::{Backdrop, IconButton, Style, font, label, rect};
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSFontWeightRegular, NSFontWeightSemibold, NSLineBreakMode, NSTextAlignment, NSTextField,
    NSView,
};
use objc2_foundation::{NSRect, NSSize};

use super::CARD;

const HEAD: f64 = 34.0;
const LINE: f64 = 19.0;
const PAD: f64 = 12.0;
/// Where the value column starts.
const VALUES: f64 = 118.0;

// What the RAM figures are read from.

/// The numbers this Mac gives right now.
pub struct Reader {
    host: libc::mach_port_t,
    total: u64,
    page_size: u64,
}

impl Reader {
    pub fn new() -> Reader {
        Reader {
            // SAFETY: takes nothing; asked once and kept, as each call adds a port right.
            #[allow(deprecated)]
            host: unsafe { libc::mach_host_self() },
            // SAFETY: any bytes are a valid integer.
            total: unsafe { sysctl(c"hw.memsize") }.unwrap_or(0),
            // SAFETY: asks for a constant of the system.
            page_size: u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(0),
        }
    }

    pub fn read(&self) -> Option<MacRaw> {
        // SAFETY: plain integers, for which zero is a valid value.
        let mut pages: libc::vm_statistics64 = unsafe { zeroed() };
        let mut count = libc::HOST_VM_INFO64_COUNT;
        // SAFETY: the buffer is the structure this request fills, and `count` is its length.
        let status =
            unsafe { libc::host_statistics64(self.host, libc::HOST_VM_INFO64, (&raw mut pages).cast(), &mut count) };
        if status != 0 || self.total == 0 || self.page_size == 0 {
            return None;
        }
        // SAFETY: `vm.swapusage` is this structure of integers.
        let swap = unsafe { sysctl::<libc::xsw_usage>(c"vm.swapusage") };
        // SAFETY: any bytes are a valid integer.
        let (level, free) = unsafe {
            (sysctl::<u32>(c"kern.memorystatus_vm_pressure_level"), sysctl::<u32>(c"kern.memorystatus_level"))
        };
        Some(MacRaw {
            total: self.total,
            page_size: self.page_size,
            wired: u64::from(pages.wire_count),
            purgeable: u64::from(pages.purgeable_count),
            internal: u64::from(pages.internal_page_count),
            compressor: u64::from(pages.compressor_page_count),
            compressed_data: pages.total_uncompressed_pages_in_compressor,
            swapins: pages.swapins,
            swapouts: pages.swapouts,
            swap_total: swap.map(|s| s.xsu_total),
            swap_used: swap.map(|s| s.xsu_used),
            pressure_level: level,
            free_percent: free,
        })
    }
}

/// # Safety
///
/// Every pattern of bytes must be a valid `T`.
unsafe fn sysctl<T: Copy>(name: &CStr) -> Option<T> {
    // SAFETY: the caller promises that zero, like any bytes, is a valid `T`.
    let mut value: T = unsafe { zeroed() };
    let mut size = size_of::<T>();
    // SAFETY: a C string and a buffer of the stated size; nothing is being set.
    let status = unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut value).cast(), &mut size, null_mut(), 0) };
    (status == 0 && size == size_of::<T>()).then_some(value)
}

// A thin bar: a groove with coloured shares of it.

#[derive(Default)]
pub struct BarIvars {
    shares: RefCell<Vec<(f64, Retained<NSColor>)>>,
}

define_class!(
    // SAFETY: NSView allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrMemoryBar"]
    #[ivars = BarIvars]
    struct Bar;

    impl Bar {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let radius = bounds.size.height / 2.0;
            let groove = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius);
            NSColor::labelColor().colorWithAlphaComponent(0.1).setFill();
            groove.fill();
            groove.addClip();
            let mut x = 0.0;
            for (share, color) in self.ivars().shares.borrow().iter() {
                let width = share * bounds.size.width;
                if width > 0.0 {
                    color.setFill();
                    NSBezierPath::fillRect(rect(x, 0.0, width, bounds.size.height));
                }
                x += width;
            }
        }
    }
);

impl Bar {
    fn new(height: f64) -> Retained<Bar> {
        let this = Bar::alloc(blankr_ui::mac::mtm()).set_ivars(BarIvars::default());
        // SAFETY: NSView's designated initializer.
        let this: Retained<Bar> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, 10.0, height)] };
        this
    }

    fn show(&self, shares: Vec<(f64, Retained<NSColor>)>) {
        *self.ivars().shares.borrow_mut() = shares;
        self.setNeedsDisplay(true);
    }
}

fn pressure_color(pressure: Option<Pressure>) -> Retained<NSColor> {
    match pressure {
        Some(Pressure::Normal) => NSColor::systemGreenColor(),
        Some(Pressure::Warning) => NSColor::systemOrangeColor(),
        Some(Pressure::Critical) => NSColor::systemRedColor(),
        None => NSColor::tertiaryLabelColor(),
    }
}

fn text(size: f64, strong: bool, color: &NSColor) -> Retained<NSTextField> {
    // SAFETY: AppKit's weight constants.
    let weight = unsafe { if strong { NSFontWeightSemibold } else { NSFontWeightRegular } };
    label("", &font(size, weight), color)
}

fn set(field: &NSTextField, text: &str) {
    if field.stringValue().to_string() != text {
        field.setStringValue(&blankr_ui::mac::ns(text));
    }
}

fn dot(size: f64) -> Retained<NSTextField> {
    let dot = text(size, false, &NSColor::tertiaryLabelColor());
    dot.setStringValue(&blankr_ui::mac::ns("\u{25CF}"));
    dot
}

/// The labels of one open row.
struct Line {
    name: Retained<NSTextField>,
    value: Retained<NSTextField>,
    /// The pressure row's coloured dot, and its small bar.
    pressure: Option<(Retained<NSTextField>, Retained<Bar>)>,
}

/// What exists once the card has been opened.
struct Open {
    lines: Vec<Line>,
    verdict: Retained<NSTextField>,
    ram: Retained<Bar>,
    swap: Retained<Bar>,
    height: f64,
}

pub struct Card {
    pub view: Retained<Backdrop>,
    body: Retained<Backdrop>,
    reader: Reader,
    summary: Retained<NSTextField>,
    pulse: Retained<NSTextField>,
    toggle: Retained<IconButton>,
    open: OnceCell<Open>,
    expanded: Cell<bool>,
    figures: Cell<Option<Figures>>,
    last: RefCell<Option<(MacRaw, Instant)>>,
}

/// The gap that makes room for the swap bar under its row.
const SWAP_GAP: f64 = 10.0;

impl Card {
    /// `changed` runs when the card is opened or closed, so the page can lay itself out.
    pub fn new(changed: impl Fn() + 'static) -> Card {
        let view = Backdrop::new(None, &[]);
        view.outline(10.0);
        view.setFrameSize(NSSize::new(CARD, HEAD));
        // Out of sight until the first reading gives it something to say.
        view.setHidden(true);
        let body = Backdrop::new(None, &[]);
        body.setFrame(rect(0.0, HEAD, CARD, 0.0));
        body.setHidden(true);
        let pulse = dot(11.0);
        pulse.setFrame(rect(PAD - 2.0, 9.0, 14.0, 16.0));
        let summary = text(11.0, false, &NSColor::labelColor());
        summary.setFrame(rect(PAD + 14.0, 9.0, CARD - 2.0 * PAD - 44.0, 16.0));
        let toggle = IconButton::new(Style::tool(1.0), "Show memory details", changed);
        for v in [&pulse, &summary] {
            view.addSubview(v);
        }
        view.addSubview(&body);
        view.addSubview(&toggle);
        toggle.setFrame(rect(CARD - 40.0, 5.0, 28.0, 24.0));
        let card = Card {
            view,
            body,
            reader: Reader::new(),
            summary,
            pulse,
            toggle,
            open: OnceCell::new(),
            // Test builds can start with the card open, to look at it without clicking.
            expanded: Cell::new(cfg!(feature = "test-hooks") && std::env::var_os("BLANKR_TEST_MEMORY_OPEN").is_some()),
            figures: Cell::new(None),
            last: RefCell::new(None),
        };
        card.arrow();
        card
    }

    /// Opens or closes it. The caller lays the page out again afterwards.
    pub fn flip(&self) {
        self.expanded.set(!self.expanded.get());
        self.arrow();
        self.draw();
    }

    fn arrow(&self) {
        // SAFETY: AppKit's weight constant.
        let regular = unsafe { NSFontWeightRegular };
        let open = self.expanded.get();
        self.toggle.set_symbol(if open { "chevron.up" } else { "chevron.down" }, 11.0, regular);
        self.toggle.set_help(if open { "Hide memory details" } else { "Show memory details" });
    }

    /// How tall the card is now; nothing if the Mac could not be read.
    pub fn height(&self) -> f64 {
        if self.figures.get().is_none() {
            return 0.0;
        }
        match self.open.get() {
            Some(open) if self.expanded.get() => HEAD + open.height,
            _ => HEAD,
        }
    }

    /// Reads the Mac and redraws. A failed reading hides the card rather than guessing.
    pub fn refresh(&self) {
        let now = Instant::now();
        let Some(raw) = self.reader.read() else {
            self.figures.set(None);
            self.view.setHidden(true);
            return;
        };
        let before = self.last.borrow().map(|(was, at)| (was, now.duration_since(at).as_secs_f64()));
        self.figures.set(Some(mac_figures(&raw, before.as_ref().map(|(was, secs)| (was, *secs)))));
        *self.last.borrow_mut() = Some((raw, now));
        self.view.setHidden(false);
        self.draw();
    }

    fn draw(&self) {
        let Some(f) = self.figures.get() else { return };
        let size = |b: u64| bytes(b as f64, MEMORY);
        set(&self.summary, &f.summary(&size));
        self.pulse.setTextColor(Some(&pressure_color(f.pressure)));
        let expanded = self.expanded.get();
        self.body.setHidden(!expanded);
        if expanded {
            let rows = f.rows(&size);
            let open = self.open.get_or_init(|| self.build(&rows));
            fill(open, &f, &rows);
            self.body.setFrameSize(NSSize::new(CARD, open.height));
        }
        self.view.setFrameSize(NSSize::new(CARD, self.height()));
    }

    fn build(&self, rows: &[Row]) -> Open {
        let wide = CARD - 2.0 * PAD;
        let ram = Bar::new(8.0);
        ram.setFrame(rect(PAD, 2.0, wide, 8.0));
        self.body.addSubview(&ram);
        let legend = [
            ("In use", NSColor::controlAccentColor()),
            ("Compressed", NSColor::systemPurpleColor()),
            ("Available", NSColor::tertiaryLabelColor()),
        ];
        for (i, (name, color)) in legend.iter().enumerate() {
            let x = PAD + [0.0, 74.0, 168.0][i];
            let swatch = dot(9.0);
            swatch.setTextColor(Some(color));
            swatch.setFrame(rect(x - 1.0, 14.0, 12.0, 14.0));
            let words = text(10.5, false, &NSColor::secondaryLabelColor());
            words.setStringValue(&blankr_ui::mac::ns(name));
            words.setFrame(rect(x + 10.0, 14.0, 84.0, 14.0));
            self.body.addSubview(&swatch);
            self.body.addSubview(&words);
        }
        let swap_row = rows.iter().position(|r| r.label == "Swap used").unwrap_or(rows.len());
        let top = |i: usize| 34.0 + i as f64 * LINE + if i > swap_row { SWAP_GAP } else { 0.0 };
        let mut lines = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let y = top(i);
            let name = text(11.0, false, &NSColor::secondaryLabelColor());
            name.setStringValue(&blankr_ui::mac::ns(row.label));
            name.setFrame(rect(PAD, y, VALUES - PAD, 15.0));
            let value = text(11.5, false, &NSColor::labelColor());
            value.setFrame(rect(VALUES, y, CARD - VALUES - PAD, 15.0));
            self.body.addSubview(&name);
            self.body.addSubview(&value);
            let pressure = row.pressure.is_some().then(|| {
                let swatch = dot(10.0);
                swatch.setFrame(rect(VALUES - 1.0, y, 13.0, 15.0));
                let gauge = Bar::new(4.0);
                gauge.setFrame(rect(CARD - PAD - 64.0, y + 6.0, 64.0, 4.0));
                value.setFrame(rect(VALUES + 14.0, y, CARD - VALUES - PAD - 14.0 - 72.0, 15.0));
                self.body.addSubview(&swatch);
                self.body.addSubview(&gauge);
                (swatch, gauge)
            });
            lines.push(Line { name, value, pressure });
        }
        let swap = Bar::new(4.0);
        swap.setFrame(rect(VALUES, top(swap_row) + LINE - 2.0, CARD - VALUES - PAD, 4.0));
        self.body.addSubview(&swap);
        let verdict = text(10.5, false, &NSColor::secondaryLabelColor());
        verdict.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        verdict.setMaximumNumberOfLines(2);
        verdict.setAlignment(NSTextAlignment::Left);
        let end = top(rows.len());
        verdict.setFrame(rect(PAD, end + 4.0, wide, 28.0));
        self.body.addSubview(&verdict);
        Open { lines, verdict, ram, swap, height: end + 4.0 + 28.0 + 6.0 }
    }
}

/// Puts the current figures into the views built for them.
fn fill(open: &Open, f: &Figures, rows: &[Row]) {
    let [busy, squeezed, free] = f.bar();
    open.ram.show(vec![
        (busy, NSColor::controlAccentColor()),
        (squeezed, NSColor::systemPurpleColor()),
        (free, NSColor::tertiaryLabelColor()),
    ]);
    open.swap.show(vec![(f.swap_fill(), NSColor::systemOrangeColor())]);
    open.swap.setHidden(f.swap.is_none());
    open.swap.setToolTip(Some(&blankr_ui::mac::ns(
        "Swap compared with the size of the RAM. The swap file has no fixed limit.",
    )));
    for (line, row) in open.lines.iter().zip(rows) {
        set(&line.value, &row.value);
        let hint = blankr_ui::mac::ns(&row.hint);
        line.name.setToolTip(Some(&hint));
        line.value.setToolTip(Some(&hint));
        if let Some((swatch, gauge)) = &line.pressure {
            swatch.setTextColor(Some(&pressure_color(row.pressure)));
            gauge.show(vec![(f.pressure_fill, pressure_color(row.pressure))]);
            gauge.setToolTip(Some(&hint));
        }
    }
    set(&open.verdict, f.verdict());
}
