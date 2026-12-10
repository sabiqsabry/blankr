//! The "Other" tab: one card per utility, built from its description in `blankr-core`.

use blankr_core::tools::{Control, Fix, Id};
use blankr_ui::mac::{Backdrop, font, label, mtm, ns, rect};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSButton, NSColor, NSControlSize, NSControlStateValueOn, NSFontWeightRegular,
    NSFontWeightSemibold, NSPopUpButton, NSScrollView, NSSwitch, NSTextField,
};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSPoint, NSSize};

use super::app::App;
use super::window::WIDTH;

const MARGIN: f64 = 12.0;
const PADDING: f64 = 14.0;
const CARD: f64 = WIDTH - 2.0 * MARGIN;
const INNER: f64 = CARD - 2.0 * PADDING;
/// Control tags are the utility's position times this, plus the control's.
const PER_TOOL: isize = 100;

define_class!(
    // SAFETY: NSObject allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrOtherTarget"]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        // Each of these rebuilds the page, removing the sender, so they act afterwards.
        #[unsafe(method(blankrToolSwitch:))]
        fn switched(&self, sender: &NSSwitch) {
            let (tag, on) = (sender.tag(), sender.state() == NSControlStateValueOn);
            let Some(id) = tool(tag) else { return };
            blankr_ui::mac::after(0.0, move || {
                super::with(|app| app.set_tool(id, on));
            });
        }

        #[unsafe(method(blankrToolControl:))]
        fn chosen(&self, sender: &AnyObject) {
            let (tag, picked, ticked) = if let Some(popup) = sender.downcast_ref::<NSPopUpButton>() {
                (popup.tag(), usize::try_from(popup.indexOfSelectedItem()).ok(), false)
            } else if let Some(button) = sender.downcast_ref::<NSButton>() {
                (button.tag(), None, button.state() == NSControlStateValueOn)
            } else {
                return;
            };
            let Some(id) = tool(tag / PER_TOOL) else { return };
            let Some(control) = id.info().controls.get((tag % PER_TOOL) as usize) else { return };
            let value = match control {
                Control::Check { .. } => Some(u32::from(ticked)),
                Control::Choice { choices, .. } => picked.and_then(|i| choices.get(i)).map(|c| c.0),
            };
            let Some(value) = value else { return };
            let key = control.key();
            blankr_ui::mac::after(0.0, move || {
                super::with(|app| app.set_tool_choice(key, value));
            });
        }

        #[unsafe(method(blankrToolFix:))]
        fn fix(&self, sender: &NSButton) {
            if sender.tag() == Fix::Accessibility as isize {
                super::permissions::Accessibility::open_settings();
            }
        }
    }
);

fn tool(position: isize) -> Option<Id> {
    usize::try_from(position).ok().and_then(|i| Id::ALL.get(i).copied())
}

fn wrapped(text: &str, color: &NSColor) -> (Retained<NSTextField>, f64) {
    let field = NSTextField::wrappingLabelWithString(&ns(text), mtm());
    // SAFETY: AppKit's weight constant.
    field.setFont(Some(&font(11.0, unsafe { NSFontWeightRegular })));
    field.setTextColor(Some(color));
    field.setSelectable(false);
    field.setPreferredMaxLayoutWidth(INNER);
    let height = field.sizeThatFits(NSSize::new(INNER, 1000.0)).height.ceil();
    (field, height)
}

pub struct OtherView {
    pub view: Retained<NSScrollView>,
    target: Retained<Target>,
}

impl OtherView {
    pub fn new() -> OtherView {
        let frame = rect(0.0, 0.0, WIDTH, super::window::HEIGHT - 44.0);
        let view = NSScrollView::initWithFrame(NSScrollView::alloc(mtm()), frame);
        view.setHasVerticalScroller(true);
        view.setAutohidesScrollers(true);
        view.setDrawsBackground(false);
        // SAFETY: plain NSObject initialization.
        let target: Retained<Target> = unsafe { msg_send![Target::alloc(mtm()), init] };
        OtherView { view, target }
    }

    pub fn rebuild(&self, app: &App) {
        let page = Backdrop::new(None, &[]);
        let mut top = MARGIN;
        for (position, id) in Id::ALL.into_iter().enumerate() {
            let card = self.card(app, position as isize, id);
            let height = card.frame().size.height;
            card.setFrameOrigin(NSPoint::new(MARGIN, top));
            page.addSubview(&card);
            top += height + 10.0;
        }
        let scrolled = self.view.contentView().bounds().origin.y;
        page.setFrame(rect(0.0, 0.0, WIDTH, top + 2.0));
        self.view.setDocumentView(Some(&page));
        let clip = self.view.contentView();
        let most = (top + 2.0 - clip.bounds().size.height).max(0.0);
        clip.scrollToPoint(NSPoint::new(0.0, scrolled.min(most)));
        self.view.reflectScrolledClipView(&clip);
    }

    fn card(&self, app: &App, position: isize, id: Id) -> Retained<Backdrop> {
        let info = id.info();
        let card = Backdrop::new(None, &[]);
        card.outline(10.0);
        // SAFETY: AppKit's weight constants.
        let (regular, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold) };

        let name = label(info.name, &font(13.0, semibold), &NSColor::labelColor());
        name.setFrame(rect(PADDING - 2.0, 13.0, INNER - 60.0, 17.0));
        card.addSubview(&name);
        let switch = NSSwitch::new(mtm());
        switch.setState(isize::from(app.tool_on(id)));
        switch.setTag(position);
        switch.setControlSize(NSControlSize::Small);
        // SAFETY: the target implements the action and outlives the page.
        unsafe {
            switch.setTarget(Some(&self.target));
            switch.setAction(Some(sel!(blankrToolSwitch:)));
        }
        NSAccessibility::setAccessibilityLabel(&*switch, Some(&ns(info.name)));
        let size = switch.fittingSize();
        switch.setFrame(rect(CARD - PADDING - size.width, 21.0 - size.height / 2.0, size.width, size.height));
        card.addSubview(&switch);

        let mut y = 38.0;
        let (summary, height) = wrapped(info.summary, &NSColor::secondaryLabelColor());
        summary.setFrame(rect(PADDING - 2.0, y, INNER, height));
        card.addSubview(&summary);
        y += height + 8.0;

        let saved = app.settings().tool_choices;
        for (index, control) in info.controls.iter().enumerate() {
            let tag = position * PER_TOOL + index as isize;
            let value = control.value(&saved);
            match control {
                Control::Check { title, .. } => {
                    // SAFETY: the target implements the action and outlives the page.
                    let button = unsafe {
                        NSButton::checkboxWithTitle_target_action(
                            &ns(title),
                            Some(&self.target),
                            Some(sel!(blankrToolControl:)),
                            mtm(),
                        )
                    };
                    button.setTag(tag);
                    button.setState(value as isize);
                    button.setControlSize(NSControlSize::Small);
                    button.setFont(Some(&font(12.0, regular)));
                    button.setFrame(rect(PADDING - 2.0, y, INNER, 18.0));
                    card.addSubview(&button);
                    y += 26.0;
                }
                Control::Choice { title, choices, .. } => {
                    let heading = label(title, &font(12.0, regular), &NSColor::labelColor());
                    heading.setFrame(rect(PADDING - 2.0, y + 4.0, 100.0, 16.0));
                    card.addSubview(&heading);
                    let popup = NSPopUpButton::new(mtm());
                    let titles: Vec<_> = choices.iter().map(|(_, name)| ns(name)).collect();
                    popup.addItemsWithTitles(&NSArray::from_retained_slice(&titles));
                    popup.selectItemAtIndex(choices.iter().position(|(v, _)| *v == value).unwrap_or(0) as isize);
                    popup.setTag(tag);
                    popup.setControlSize(NSControlSize::Small);
                    // SAFETY: the target implements the action and outlives the page.
                    unsafe {
                        popup.setTarget(Some(&self.target));
                        popup.setAction(Some(sel!(blankrToolControl:)));
                    }
                    popup.setFrame(rect(PADDING + 104.0, y, 140.0, 24.0));
                    card.addSubview(&popup);
                    y += 30.0;
                }
            }
        }

        if let Some(note) = app.tool_note(id) {
            let (field, height) = wrapped(&note.text, &NSColor::systemOrangeColor());
            field.setFrame(rect(PADDING - 2.0, y, INNER, height));
            card.addSubview(&field);
            y += height + 8.0;
            if let Some(fix) = note.fix {
                // SAFETY: the target implements the action and outlives the page.
                let button = unsafe {
                    NSButton::buttonWithTitle_target_action(
                        &ns(fix.title()),
                        Some(&self.target),
                        Some(sel!(blankrToolFix:)),
                        mtm(),
                    )
                };
                button.setTag(fix as isize);
                button.setControlSize(NSControlSize::Small);
                let width = button.fittingSize().width + 8.0;
                button.setFrame(rect(PADDING - 6.0, y, width, 24.0));
                card.addSubview(&button);
                y += 32.0;
            }
        }
        card.setFrameSize(NSSize::new(CARD, y + 4.0));
        card
    }
}
