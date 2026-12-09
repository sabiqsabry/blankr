//! The floating panel under the menu bar icon. It takes the keyboard without bringing
//! blankr. forward, so the app you were in stays active and can receive a paste. It floats
//! above other windows and on every desktop until the user closes it or leaves it: a click
//! elsewhere, another menu bar item or another program (see `crate::dismissal`). Opening
//! and closing use the system's utility-window fade, which AppKit finishes or reverses if
//! the panel is toggled again meanwhile; with Reduce Motion on there is no animation.

use blankr_ui::mac::{Backdrop, Edge, Glass, IconButton, Style, mtm, ns, rect};
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSEventModifierFlags, NSFontWeightRegular, NSMenu, NSMenuItem, NSPanel,
    NSScreen, NSView, NSWindow, NSWindowAnimationBehavior, NSWindowButton, NSWindowCollectionBehavior,
    NSWindowStyleMask, NSWindowTitleVisibility, NSWorkspace,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

use super::Delegate;
use super::app::Page;
use super::pasteboard::quiet;

pub const WIDTH: f64 = 380.0;
pub const HEIGHT: f64 = 500.0;
const HEADER: f64 = 44.0;
/// The corner radius of the panel, for the glass to follow.
const RADIUS: f64 = 16.0;
/// Above ordinary windows and full-screen apps, like a menu.
const LEVEL: isize = 25;
const TAB_WIDTH: f64 = 38.0;
/// Every tab, and the settings.
pub const PAGES: usize = TABS.len() + 1;
/// The tabs, in order: the page, its symbol and its name.
const TABS: [(Page, &str, &str); 7] = [
    (Page::Notes, "note.text", "Quick Notes"),
    (Page::Clipboard, "list.clipboard", "Clipboard History"),
    (Page::Recorder, "record.circle", blankr_recorder::text::TAB),
    (Page::System, "speedometer", "System Monitor"),
    (Page::Apps, "square.stack", "App Manager"),
    (Page::Cleaner, "sparkles", "Cleaner"),
    (Page::Other, "square.grid.2x2", "Other"),
];

define_class!(
    // SAFETY: NSPanel allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrPanelWindow"]
    pub struct Panel;

    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
    }
);

pub struct PanelWindow {
    panel: Retained<Panel>,
    tabs: [Retained<IconButton>; TABS.len()],
    gear: Retained<IconButton>,
    pages: [Retained<NSView>; PAGES],
    glass: Glass,
}

fn index(page: Page) -> usize {
    match page {
        Page::Notes => 0,
        Page::Clipboard => 1,
        Page::Recorder => 2,
        Page::System => 3,
        Page::Apps => 4,
        Page::Cleaner => 5,
        Page::Other => 6,
        Page::Settings => 7,
    }
}

impl PanelWindow {
    pub fn new(delegate: &Delegate, pages: [&NSView; PAGES]) -> PanelWindow {
        let frame = rect(0.0, 0.0, WIDTH, HEIGHT);
        let style =
            NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: NSPanel's designated initializer.
        let panel: Retained<Panel> = unsafe {
            msg_send![
                Panel::alloc(mtm()),
                initWithContentRect: frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: true,
            ]
        };
        panel.setTitle(&ns(blankr_ui::product().name));
        panel.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        panel.setTitlebarAppearsTransparent(true);
        for button in [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton] {
            if let Some(button) = panel.standardWindowButton(button) {
                button.setHidden(true);
            }
        }
        panel.setLevel(if quiet() { 0 } else { LEVEL });
        // A test copy stays out of the way of full-screen apps.
        if !quiet() {
            panel.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary,
            );
        }
        panel.setHidesOnDeactivate(false);
        // SAFETY: the window is kept for the life of the program.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setMovable(false);
        panel.setAnimationBehavior(NSWindowAnimationBehavior::UtilityWindow);
        panel.setDelegate(Some(ProtocolObject::from_ref(delegate)));

        // The glass or solid background, with the controls on it.
        let root = Backdrop::new(None, &[]);
        root.setFrame(frame);
        panel.setContentView(Some(&root));
        let glass = Glass::new(&panel, &root, RADIUS);
        let header = Backdrop::new(None, &[Edge::Bottom]);
        header.setFrame(rect(0.0, 0.0, WIDTH, HEADER));
        let trough = Backdrop::new(None, &[]);
        trough.outline(8.0);
        let across = TAB_WIDTH * TABS.len() as f64;
        let left = ((WIDTH - across) / 2.0).round();
        trough.setFrame(rect(left - 3.0, 7.0, across + 6.0, 30.0));
        header.addSubview(&trough);
        let tabs = std::array::from_fn(|i| {
            let (page, icon, name) = TABS[i];
            let tab = IconButton::new(Style::tool(1.2), name, move || {
                blankr_ui::mac::after(0.0, move || {
                    super::with(|app| app.show(page));
                });
            });
            // SAFETY: AppKit's weight constant.
            tab.set_symbol(icon, 14.0, unsafe { NSFontWeightRegular });
            tab.setFrame(rect(left + TAB_WIDTH * i as f64, 10.0, TAB_WIDTH, 24.0));
            header.addSubview(&tab);
            tab
        });
        let gear = IconButton::new(Style::tool(1.0), "Settings", || {
            super::with(|app| app.toggle_settings());
        });
        // SAFETY: AppKit's weight constant.
        gear.set_symbol("gearshape", 14.0, unsafe { NSFontWeightRegular });
        gear.setFrame(rect(WIDTH - 36.0, 9.0, 26.0, 26.0));
        header.addSubview(&gear);
        root.addSubview(&header);

        let pages = pages.map(|page| {
            page.setFrame(rect(0.0, HEADER, WIDTH, HEIGHT - HEADER));
            page.setHidden(true);
            root.addSubview(page);
            objc2::Message::retain(page)
        });
        PanelWindow { panel, tabs, gear, pages, glass }
    }

    /// How see-through the panel is, from 0 (solid) to 100.
    pub fn set_transparency(&self, transparency: u8) {
        self.glass.set(transparency);
    }

    pub fn refresh_glass(&self) {
        self.glass.refresh();
    }

    /// Has everything in the panel draw again, after the system's appearance changed.
    pub fn redraw(&self) {
        if let Some(content) = self.panel.contentView() {
            blankr_ui::mac::redraw_all(&content);
        }
    }

    pub fn show_page(&self, page: Page) {
        for (i, view) in self.pages.iter().enumerate() {
            view.setHidden(i != index(page));
        }
        for (tab, (own, _, _)) in self.tabs.iter().zip(TABS) {
            tab.set_active(page == own);
        }
        self.gear.set_active(page == Page::Settings);
    }

    #[cfg(feature = "test-hooks")]
    pub fn window(&self) -> &NSWindow {
        &self.panel
    }

    pub fn visible(&self) -> bool {
        self.panel.isVisible()
    }

    pub fn is(&self, window: &NSWindow) -> bool {
        std::ptr::eq(window, &***self.panel)
    }

    /// Centers the panel under the menu bar icon, kept on that screen.
    pub fn place_below(&self, anchor: NSRect) {
        let middle = NSPoint::new(anchor.origin.x + anchor.size.width / 2.0, anchor.origin.y);
        let screens = NSScreen::screens(mtm());
        let screen = screens
            .iter()
            .find(|s| {
                let f = s.frame();
                middle.x >= f.origin.x && middle.x <= f.origin.x + f.size.width && anchor.size.width > 0.0
            })
            .or_else(|| NSScreen::mainScreen(mtm()));
        let Some(screen) = screen else { return };
        let area = screen.visibleFrame();
        let right = area.origin.x + area.size.width - WIDTH - 8.0;
        let x = if anchor.size.width > 0.0 { middle.x - WIDTH / 2.0 } else { right };
        let x = x.clamp(area.origin.x + 8.0, right.max(area.origin.x + 8.0)).round();
        let top = area.origin.y + area.size.height - 6.0;
        let height = HEIGHT.min(area.size.height - 12.0);
        self.panel.setFrame_display(NSRect::new(NSPoint::new(x, top - height), NSSize::new(WIDTH, height)), true);
    }

    /// The system's fade, unless the user asked for less motion.
    fn set_animation(&self) {
        let reduce = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        self.panel.setAnimationBehavior(if reduce {
            NSWindowAnimationBehavior::None
        } else {
            NSWindowAnimationBehavior::UtilityWindow
        });
    }

    pub fn show(&self) {
        if blankr_ui::mac::offscreen() {
            return;
        }
        self.set_animation();
        if blankr_ui::mac::underneath() {
            self.panel.setLevel(-1);
            self.panel.orderFrontRegardless();
        } else if quiet() {
            // Tests look at the panel without disturbing whoever is using the computer.
            self.panel.orderBack(None);
        } else {
            self.panel.orderFrontRegardless();
            self.panel.makeKeyWindow();
        }
    }

    pub fn take_keyboard(&self) {
        if !quiet() && self.visible() {
            self.panel.makeKeyAndOrderFront(None);
        }
    }

    pub fn hide(&self) {
        self.set_animation();
        self.panel.orderOut(None);
    }

    pub fn has_keyboard(&self) -> bool {
        self.panel.isKeyWindow()
    }

    /// Hands typing back to the app in front while the panel stays on screen.
    pub fn give_back_keyboard(&self) {
        if !self.has_keyboard() {
            return;
        }
        self.panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        // Leaving the screen is what makes macOS return the keyboard.
        self.panel.orderOut(None);
        self.panel.orderFrontRegardless();
        self.set_animation();
    }
}

/// The usual editing shortcuts (⌘C, ⌘V, ⌘Z…) work through a menu, even though a menu
/// bar helper never shows one.
pub fn menu_bar_edit_commands() {
    let menu = |title: &str| NSMenu::initWithTitle(NSMenu::alloc(mtm()), &ns(title));
    let bar = menu("");
    let edit = menu("Edit");
    let item = |title: &str, action: Sel, key: &str, modifiers: NSEventModifierFlags| {
        // SAFETY: every action here takes one object argument.
        let item = unsafe { edit.addItemWithTitle_action_keyEquivalent(&ns(title), Some(action), &ns(key)) };
        item.setKeyEquivalentModifierMask(modifiers);
    };
    let command = NSEventModifierFlags::Command;
    item("Undo", sel!(undo:), "z", command);
    item("Redo", sel!(redo:), "z", command | NSEventModifierFlags::Shift);
    item("Cut", sel!(cut:), "x", command);
    item("Copy", sel!(copy:), "c", command);
    item("Paste", sel!(paste:), "v", command);
    item("Select All", sel!(selectAll:), "a", command);
    let holder = NSMenuItem::new(mtm());
    holder.setSubmenu(Some(&edit));
    bar.addItem(&holder);
    NSApplication::sharedApplication(mtm()).setMainMenu(Some(&bar));
}
