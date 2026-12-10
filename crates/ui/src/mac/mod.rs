//! AppKit helpers.

mod button;
mod directories;
mod glass;
mod ipc;
mod mark;
mod prefs;
mod text;
mod view;

pub use button::{IconButton, Style};
pub use directories::{data_directory, user_directory};
pub use glass::{Glass, bubble, on_display_options_changed, reduce_transparency, round_bubble};
pub use ipc::{observe, observe_system, post};
pub use mark::mark_image;
pub use prefs::Prefs;
pub use text::{apply_edit, toggle_checkbox_at};
pub use view::{Backdrop, Edge};

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

use blankr_core::theme::{self, Appearance, Pair, Rgba};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColor, NSFont, NSFontWeight, NSImage,
    NSImageSymbolConfiguration, NSLineBreakMode, NSRunningApplication, NSTextField, NSView,
};
use objc2_foundation::{
    NSArray, NSBundle, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer,
};

pub fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

pub fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

/// Only for code that is already running on the main thread.
pub fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("must run on the main thread")
}

/// The identifier of the running bundle, or the app's when unbundled.
pub fn bundle_id() -> String {
    NSBundle::mainBundle().bundleIdentifier().map_or_else(|| crate::product().id.to_owned(), |s| s.to_string())
}

/// The app's identifier, whichever of its programs asks. Preferences and messages are
/// keyed on it, which also keeps test builds apart from the installed app.
pub fn app_id() -> String {
    let id = bundle_id();
    id.strip_suffix(crate::PANEL_SUFFIX).map(str::to_owned).unwrap_or(id)
}

/// The processes running under any of `ids` whose program file is called `program`. An
/// app's editor and panel share its identifier on macOS; the file name tells them apart.
pub fn running_programs(ids: &[&str], program: &str) -> Vec<Retained<NSRunningApplication>> {
    let mut found = Vec::new();
    for (at, id) in ids.iter().enumerate() {
        if ids[..at].contains(id) {
            continue;
        }
        for app in NSRunningApplication::runningApplicationsWithBundleIdentifier(&ns(id)).iter() {
            let name = app.executableURL().and_then(|url| url.lastPathComponent());
            if name.is_some_and(|name| name.to_string() == program) {
                found.push(app);
            }
        }
    }
    found
}

// Colors

pub fn color(c: Rgba) -> Retained<NSColor> {
    let channel = |v: u8| f64::from(v) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(c.r), channel(c.g), channel(c.b), c.a.into())
}

pub fn is_dark(appearance: &NSAppearance) -> bool {
    // SAFETY: AppKit's appearance name constants.
    let (aqua, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
    let names = NSArray::from_slice(&[aqua, dark]);
    appearance.bestMatchFromAppearancesWithNames(&names).is_some_and(|name| &*name == dark)
}

/// A color that follows light and dark mode.
pub fn dynamic(pair: Pair) -> Retained<NSColor> {
    let (light, dark) = (color(pair.light), color(pair.dark));
    let provider = RcBlock::new(move |appearance: NonNull<NSAppearance>| -> NonNull<NSColor> {
        // SAFETY: AppKit passes a valid appearance.
        let chosen = if is_dark(unsafe { appearance.as_ref() }) { &dark } else { &light };
        NonNull::from(&**chosen)
    });
    // SAFETY: the block owns both colors, so the returned pointers live as long as it does.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}

macro_rules! chrome_colors {
    ($($name:ident = $pair:ident;)*) => {$(
        pub fn $name() -> Retained<NSColor> {
            thread_local!(static COLOR: Retained<NSColor> = dynamic(theme::$pair));
            COLOR.with(Retained::clone)
        }
    )*};
}

chrome_colors! {
    base = BASE;
    separator = SEPARATOR;
    selected_tab = SELECTED_TAB;
    idle_tab = IDLE_TAB;
}

thread_local! {
    static CHOSEN: Cell<Appearance> = const { Cell::new(Appearance::System) };
    /// Tests, which must not change the computer's settings, pretend the system is light
    /// or dark for their own copy.
    static PRETENDED: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Makes this program follow the system's appearance, or keep to light or dark.
pub fn use_appearance(appearance: Appearance) {
    CHOSEN.set(appearance);
    let dark = match appearance {
        Appearance::System => PRETENDED.get(),
        Appearance::Light => Some(false),
        Appearance::Dark => Some(true),
    };
    // SAFETY: AppKit's appearance name constants.
    let named = |dark| unsafe { if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
    let chosen = dark.and_then(|dark| NSAppearance::appearanceNamed(named(dark)));
    // Without one, the windows follow the system by themselves.
    objc2_app_kit::NSApplication::sharedApplication(mtm()).setAppearance(chosen.as_deref());
}

/// Tests can keep every window off the screen, out of the way of whoever is working.
pub fn offscreen() -> bool {
    cfg!(feature = "test-hooks") && std::env::var_os("BLANKR_TEST_OFFSCREEN").is_some()
}

/// Or under every ordinary window, where the system still composes their glass for a
/// screen capture but they cover nobody's work.
pub fn underneath() -> bool {
    cfg!(feature = "test-hooks") && std::env::var_os("BLANKR_TEST_UNDERNEATH").is_some()
}

/// Draws a view into a PNG file without it having to be on screen. Glass, which the
/// system composes, is not part of the picture.
#[cfg(feature = "test-hooks")]
pub fn snapshot(view: &objc2_app_kit::NSView, path: &str) {
    use objc2_app_kit::NSBitmapImageFileType;
    view.layoutSubtreeIfNeeded();
    let bounds = view.bounds();
    let Some(picture) = view.bitmapImageRepForCachingDisplayInRect(bounds) else { return };
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &picture);
    let properties = objc2_foundation::NSDictionary::new();
    // SAFETY: no properties are passed.
    let data = unsafe { picture.representationUsingType_properties(NSBitmapImageFileType::PNG, &properties) };
    let written = data.is_some_and(|data| data.writeToFile_atomically(&ns(path), true));
    eprintln!("snapshot {path}: {written}");
}

#[cfg(feature = "test-hooks")]
pub fn pretend_system_appearance(dark: bool) {
    PRETENDED.set(Some(dark));
    use_appearance(CHOSEN.get());
}

/// Has a view and everything inside it draw again, with the appearance now in effect.
pub fn redraw_all(view: &NSView) {
    view.setNeedsDisplay(true);
    for child in view.subviews().iter() {
        redraw_all(&child);
    }
}

// Text and symbols

pub fn font(size: f64, weight: NSFontWeight) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size, weight)
}

/// An SF Symbol at a point size.
pub fn symbol(name: &str, size: f64, weight: NSFontWeight) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)?;
    let configuration = NSImageSymbolConfiguration::configurationWithPointSize_weight(size, weight);
    image.imageWithSymbolConfiguration(&configuration)
}

/// A symbol that keeps its own colors, also in the menu bar, which otherwise draws
/// pictures in its text color. The first color is for the symbol's foremost layer.
pub fn colored_symbol(name: &str, size: f64, weight: NSFontWeight, colors: &[&NSColor]) -> Option<Retained<NSImage>> {
    let colors = NSArray::from_slice(colors);
    let palette = NSImageSymbolConfiguration::configurationWithPaletteColors(&colors);
    let image = symbol(name, size, weight)?.imageWithSymbolConfiguration(&palette)?;
    image.setTemplate(false);
    Some(image)
}

/// A one-line label that truncates at the end.
pub fn label(text: &str, font: &NSFont, color: &NSColor) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&ns(text), mtm());
    label.setFont(Some(font));
    label.setTextColor(Some(color));
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.setMaximumNumberOfLines(1);
    label
}

/// The width of a label's text, without the margin AppKit keeps around it.
pub fn text_width(view: &NSView) -> f64 {
    view.intrinsicContentSize().width.ceil()
}

/// Positions a label so that its text (not AppKit's margin around it) fills `area`.
pub fn place_text(view: &NSView, area: NSRect) {
    view.setFrame(view.frameForAlignmentRect(area));
}

// Timers

/// Runs `action` once after `seconds`, also while menus or scrolling hold the run loop.
pub fn after(seconds: f64, action: impl FnOnce() + 'static) -> Retained<NSTimer> {
    let action = RefCell::new(Some(action));
    timer(seconds, false, move || {
        if let Some(action) = action.borrow_mut().take() {
            action();
        }
    })
}

pub fn timer(seconds: f64, repeats: bool, action: impl Fn() + 'static) -> Retained<NSTimer> {
    let block = RcBlock::new(move |_: NonNull<NSTimer>| action());
    // SAFETY: the block only runs on the main thread's run loop, where it is added.
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(seconds, repeats, &block) };
    // SAFETY: adding a new timer to the current (main) run loop.
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    timer
}

/// A delayed action that is postponed by every new request.
#[derive(Default)]
pub struct Debounce(RefCell<Option<Retained<NSTimer>>>);

impl Debounce {
    pub fn schedule(&self, seconds: f64, action: impl FnOnce() + 'static) {
        self.cancel();
        *self.0.borrow_mut() = Some(after(seconds, action));
    }

    pub fn cancel(&self) {
        if let Some(timer) = self.0.borrow_mut().take() {
            timer.invalidate();
        }
    }
}
