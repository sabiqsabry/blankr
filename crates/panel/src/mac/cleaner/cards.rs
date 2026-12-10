//! The Cleaner's look: soft glass cards with a hairline, a small share bar, and the
//! symbols and colours of each category. Everything is drawn in `drawRect`, so the colours
//! are looked up for the appearance in effect each time (nothing is cached as a fixed
//! colour, and light, dark and a change between them need no extra code).

use std::cell::{Cell, RefCell};

use blankr_core::cleaner::{Category, Class};
use blankr_ui::mac::{rect, separator, symbol};
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBezierPath, NSColor, NSFont, NSFontWeight, NSFontWeightSemibold, NSImage, NSView};
use objc2_foundation::NSRect;

/// How a status card is tinted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Good,
    Permission,
    Problem,
}

impl Tone {
    pub fn color(self) -> Retained<NSColor> {
        match self {
            Tone::Plain => NSColor::secondaryLabelColor(),
            Tone::Good => NSColor::systemGreenColor(),
            Tone::Permission => NSColor::systemOrangeColor(),
            Tone::Problem => NSColor::systemRedColor(),
        }
    }
}

pub struct CardIvars {
    tone: Cell<Option<Tone>>,
    /// A small solid rounded square (no hairline) in this colour.
    tile: RefCell<Option<Retained<NSColor>>>,
}

define_class!(
    // SAFETY: NSView allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrCleanerCard"]
    #[ivars = CardIvars]
    pub struct Card;

    impl Card {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            if let Some(fill) = self.ivars().tile.borrow().as_ref() {
                fill.setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 7.0, 7.0).fill();
                return;
            }
            let inner = rect(0.5, 0.5, bounds.size.width - 1.0, bounds.size.height - 1.0);
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inner, 11.0, 11.0);
            let tone = self.ivars().tone.get().unwrap_or(Tone::Plain);
            if tone == Tone::Plain {
                NSColor::labelColor().colorWithAlphaComponent(0.045).setFill();
                path.fill();
                separator().setStroke();
            } else {
                tone.color().colorWithAlphaComponent(0.09).setFill();
                path.fill();
                tone.color().colorWithAlphaComponent(0.35).setStroke();
            }
            path.setLineWidth(1.0);
            path.stroke();
        }
    }
);

impl Card {
    pub fn new(width: f64, height: f64, tone: Tone) -> Retained<Card> {
        let this =
            Card::alloc(blankr_ui::mac::mtm()).set_ivars(CardIvars { tone: Cell::new(None), tile: RefCell::new(None) });
        // SAFETY: NSView's designated initializer.
        let this: Retained<Card> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, width, height)] };
        this.ivars().tone.set(Some(tone));
        this
    }

    /// A small rounded square of one colour, for the symbol of a category to sit on.
    pub fn tile(side: f64, fill: Retained<NSColor>) -> Retained<Card> {
        let this = Card::new(side, side, Tone::Plain);
        *this.ivars().tile.borrow_mut() = Some(fill);
        this
    }
}

pub struct BarIvars {
    fraction: Cell<f64>,
    tint: RefCell<Option<Retained<NSColor>>>,
}

define_class!(
    // SAFETY: NSView allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrCleanerBar"]
    #[ivars = BarIvars]
    pub struct Bar;

    impl Bar {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let radius = bounds.size.height / 2.0;
            NSColor::labelColor().colorWithAlphaComponent(0.10).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius).fill();
            let fraction = self.ivars().fraction.get();
            if fraction > 0.0 {
                let width = (bounds.size.width * fraction).max(bounds.size.height);
                let tint = self.ivars().tint.borrow().clone().unwrap_or_else(NSColor::controlAccentColor);
                tint.setFill();
                let filled = rect(0.0, 0.0, width, bounds.size.height);
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(filled, radius, radius).fill();
            }
        }
    }
);

impl Bar {
    /// A thin bar showing `fraction` (0.0 to 1.0) in `tint`.
    pub fn new(width: f64, fraction: f64, tint: Retained<NSColor>) -> Retained<Bar> {
        let this = Bar::alloc(blankr_ui::mac::mtm())
            .set_ivars(BarIvars { fraction: Cell::new(fraction.clamp(0.0, 1.0)), tint: RefCell::new(Some(tint)) });
        // SAFETY: NSView's designated initializer.
        let this: Retained<Bar> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, width, 4.0)] };
        this
    }
}

pub struct SegmentsIvars {
    /// Each part's share of the whole, and its colour.
    parts: RefCell<Vec<(f64, Retained<NSColor>)>>,
}

define_class!(
    // SAFETY: NSView allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrCleanerSegments"]
    #[ivars = SegmentsIvars]
    pub struct Segments;

    impl Segments {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let (width, height) = (bounds.size.width, bounds.size.height);
            let radius = height / 2.0;
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius).addClip();
            NSColor::labelColor().colorWithAlphaComponent(0.10).setFill();
            NSBezierPath::fillRect(bounds);
            let mut x = 0.0;
            for (share, tint) in self.ivars().parts.borrow().iter().filter(|(share, _)| *share > 0.0) {
                let part = (width * share).max(3.0);
                tint.setFill();
                NSBezierPath::fillRect(rect(x, 0.0, part, height));
                // A hair of space between the parts.
                x += part + 1.0;
            }
        }
    }
);

impl Segments {
    /// One bar for the whole, in coloured parts: what is ticked, by category.
    pub fn new() -> Retained<Segments> {
        let this = Segments::alloc(blankr_ui::mac::mtm()).set_ivars(SegmentsIvars { parts: RefCell::new(Vec::new()) });
        // SAFETY: NSView's designated initializer.
        let this: Retained<Segments> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, 100.0, 6.0)] };
        this
    }

    pub fn set(&self, parts: Vec<(f64, Retained<NSColor>)>) {
        *self.ivars().parts.borrow_mut() = parts;
        self.setNeedsDisplay(true);
    }
}

/// What a category looks like: its symbol and its colour.
pub struct Look {
    pub symbol: &'static str,
    pub tint: Retained<NSColor>,
}

pub fn category_look(category: Category) -> Look {
    let (symbol, tint) = match category {
        Category::UserCaches => ("shippingbox.fill", NSColor::systemBlueColor()),
        Category::TempFiles => ("clock.fill", NSColor::systemTealColor()),
        Category::OldLogs => ("doc.text.fill", NSColor::systemIndigoColor()),
        Category::CrashReports => ("exclamationmark.triangle.fill", NSColor::systemOrangeColor()),
        Category::Trash => ("trash.fill", NSColor::systemPinkColor()),
        Category::Orphans => ("questionmark.folder.fill", NSColor::systemPurpleColor()),
    };
    Look { symbol, tint }
}

pub fn class_look(class: Class) -> Look {
    let (symbol, tint) = match class {
        Class::App => ("app.fill", NSColor::systemBlueColor()),
        Class::Safe => ("sparkles", NSColor::systemGreenColor()),
        Class::Background => ("gearshape.2.fill", NSColor::systemOrangeColor()),
        Class::MayHoldData => ("tray.full.fill", NSColor::systemPurpleColor()),
    };
    Look { symbol, tint }
}

/// A symbol in a colour, for use in an image view. (Symbols are drawn in the colour given,
/// as a palette, so they stay correct in light and dark.)
pub fn tinted(name: &str, size: f64, tint: &NSColor) -> Option<Retained<NSImage>> {
    // SAFETY: AppKit's weight constant.
    let weight = unsafe { NSFontWeightSemibold };
    if name == "checkmark.circle.fill" || name == "exclamationmark.circle.fill" {
        // The mark in white on a disc of the colour.
        return blankr_ui::mac::colored_symbol(name, size, weight, &[&NSColor::whiteColor(), tint]);
    }
    blankr_ui::mac::colored_symbol(name, size, weight, &[tint])
}

/// A plain symbol (it follows the text colour of whoever shows it).
pub fn plain(name: &str, size: f64) -> Option<Retained<NSImage>> {
    // SAFETY: AppKit's weight constant.
    symbol(name, size, unsafe { NSFontWeightSemibold })
}

/// The system font with digits of equal width, so sizes line up in a column.
pub fn digits(size: f64, weight: NSFontWeight) -> Retained<NSFont> {
    NSFont::monospacedDigitSystemFontOfSize_weight(size, weight)
}
