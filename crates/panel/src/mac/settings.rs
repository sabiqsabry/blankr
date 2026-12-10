//! The settings page of the panel.

use std::cell::{Cell, RefCell};

use blankr_core::permissions::{Help, Status};
use blankr_core::theme::Appearance;
use blankr_store::Sort;
use blankr_ui::mac::{Backdrop, IconButton, Style, font, label, mtm, ns, rect, reduce_transparency};
use blankr_ui::product;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSBezelStyle, NSButton, NSColor, NSControlSize, NSControlStateValueOn,
    NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSModalResponseOK, NSOpenPanel, NSPopUpButton,
    NSScrollView, NSSegmentSwitchTracking, NSSegmentedControl, NSSlider, NSTextAlignment, NSTextDelegate, NSTextField,
    NSTextView, NSTextViewDelegate, NSView,
};
use objc2_foundation::{NSArray, NSBundle, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSSize, NSURL};

use super::app::{App, Shortcut};
use super::permissions::{Accessibility, Watch};
use super::system::{self, LoginState};
use super::window::WIDTH;

thread_local! {
    /// Alive only while this page says it is waiting for the Accessibility permission.
    static ACCESSIBILITY_WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

/// Keeps the page up to date while it is waiting for the permission, and stops when not.
fn watch_accessibility(waiting: bool) {
    let watch = waiting.then(|| Accessibility::watch(|_| super::with(|app| app.refresh_settings()).unwrap_or(())));
    // The old guard (if any) is dropped here, outside the borrow of the cell's value.
    let old = ACCESSIBILITY_WATCH.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), watch));
    drop(old);
}

const LEFT: f64 = 18.0;
const INNER: f64 = WIDTH - 2.0 * LEFT;

const LOGIN: isize = 1;
const MENU_BAR: isize = 2;
const RECORD: isize = 3;
const PAUSE: isize = 4;
const PASTE: isize = 5;
const SENSITIVE: isize = 6;
const CLEAR_ON_QUIT: isize = 7;
const IGNORE_NEXT: isize = 8;
const ADD_APP: isize = 9;
const CLEAR: isize = 10;
const CLEAR_ALL: isize = 11;
const QUIT: isize = 12;
const LOGIN_SETTINGS: isize = 13;
const ACCESSIBILITY: isize = 14;
const PRIVACY: isize = 15;
const ALREADY_ON: isize = 18;
const TRANSPARENCY: isize = 16;
const THEME: isize = 17;
const SIZE: isize = 20;
const KEEP: isize = 21;
const ORDER: isize = 22;

const SIZES: &[(u32, &str)] =
    &[(50, "50 items"), (100, "100 items"), (200, "200 items"), (500, "500 items"), (1000, "1,000 items")];
const AGES: &[(u32, &str)] = &[(0, "Until pushed out"), (1, "1 day"), (7, "7 days"), (30, "30 days"), (90, "90 days")];
const ORDERS: &[(Sort, &str)] =
    &[(Sort::LastCopied, "Last copied"), (Sort::FirstCopied, "First copied"), (Sort::MostCopied, "Most copied")];

define_class!(
    // SAFETY: NSObject allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrSettingsTarget"]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSTextDelegate for Target {
        // The ignore patterns, saved as they are typed.
        #[unsafe(method(textDidChange:))]
        fn patterns_changed(&self, notification: &NSNotification) {
            let view = notification.object().and_then(|o| o.downcast::<NSTextView>().ok());
            let Some(view) = view else { return };
            let patterns: Vec<String> =
                view.string().to_string().lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect();
            super::with(|app| app.change_settings(|s| s.ignore_patterns = patterns));
        }
    }

    unsafe impl NSTextViewDelegate for Target {}

    impl Target {
        // Shown while the slider is dragged, so the page is not rebuilt under it.
        #[unsafe(method(blankrTransparency:))]
        fn transparency(&self, slider: &NSSlider) {
            let percent = slider.doubleValue().round().clamp(0.0, 100.0) as u8;
            super::with(|app| {
                app.change_look(|l| l.transparency = percent);
                app.with_settings_view(|view| view.show_transparency(percent));
            });
        }

        #[unsafe(method(blankrSetting:))]
        fn setting(&self, sender: &AnyObject) {
            let (tag, on, choice) = if let Some(popup) = sender.downcast_ref::<NSPopUpButton>() {
                (popup.tag(), false, usize::try_from(popup.indexOfSelectedItem()).unwrap_or(0))
            } else if let Some(segments) = sender.downcast_ref::<NSSegmentedControl>() {
                (segments.tag(), false, usize::try_from(segments.selectedSegment()).unwrap_or(0))
            } else if let Some(button) = sender.downcast_ref::<NSButton>() {
                (button.tag(), button.state() == NSControlStateValueOn, 0)
            } else {
                return;
            };
            // Rebuilding the page removes the control that sent this, so act afterwards.
            blankr_ui::mac::after(0.0, move || {
                super::with(|app| app.with_settings_view(|view| view.apply(app, tag, on, choice)));
            });
        }
    }
);

pub struct SettingsView {
    pub view: Retained<NSScrollView>,
    target: Retained<Target>,
    message: std::cell::RefCell<String>,
    confirm: Cell<isize>,
    /// The "40%" beside the transparency slider.
    percent: std::cell::RefCell<Option<Retained<NSTextField>>>,
}

/// Lays controls out from top to bottom.
struct Column<'a> {
    page: &'a Backdrop,
    target: &'a Target,
    y: f64,
}

impl Column<'_> {
    fn place(&mut self, view: &NSView, x: f64, width: f64, height: f64) {
        view.setFrame(rect(x, self.y, width, height));
        self.page.addSubview(view);
    }

    fn heading(&mut self, text: &str) {
        self.y += 14.0;
        // SAFETY: AppKit's weight constant.
        let heading = label(text, &font(12.0, unsafe { NSFontWeightSemibold }), &NSColor::secondaryLabelColor());
        self.place(&heading, LEFT, INNER, 15.0);
        self.y += 22.0;
    }

    fn note(&mut self, text: &str, color: &NSColor) {
        let note = NSTextField::wrappingLabelWithString(&ns(text), mtm());
        // SAFETY: AppKit's weight constant.
        note.setFont(Some(&font(11.0, unsafe { NSFontWeightRegular })));
        note.setTextColor(Some(color));
        note.setSelectable(false);
        note.setPreferredMaxLayoutWidth(INNER);
        let height = note.sizeThatFits(NSSize::new(INNER, 1000.0)).height.ceil();
        self.place(&note, LEFT, INNER, height);
        self.y += height + 8.0;
    }

    fn checkbox(&mut self, tag: isize, title: &str, on: bool) {
        // SAFETY: the target implements the action and outlives the page.
        let button = unsafe {
            NSButton::checkboxWithTitle_target_action(&ns(title), Some(self.target), Some(sel!(blankrSetting:)), mtm())
        };
        button.setTag(tag);
        button.setState(isize::from(on));
        self.place(&button, LEFT, INNER, 20.0);
        self.y += 26.0;
    }

    fn button_at(&self, tag: isize, title: &str, x: f64) -> (Retained<NSButton>, f64) {
        // SAFETY: the target implements the action and outlives the page.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(&ns(title), Some(self.target), Some(sel!(blankrSetting:)), mtm())
        };
        button.setTag(tag);
        button.setBezelStyle(NSBezelStyle::Push);
        button.setControlSize(NSControlSize::Small);
        let width = button.fittingSize().width + 8.0;
        button.setFrame(rect(x, self.y, width, 24.0));
        self.page.addSubview(&button);
        (button, width)
    }

    fn buttons(&mut self, buttons: &[(isize, &str)]) {
        let mut x = LEFT - 4.0;
        for (tag, title) in buttons {
            let (_, width) = self.button_at(*tag, title, x);
            x += width + 6.0;
        }
        self.y += 30.0;
    }

    fn row_title(&mut self, text: &str) {
        // SAFETY: AppKit's weight constant.
        let title = label(text, &font(13.0, unsafe { NSFontWeightRegular }), &NSColor::labelColor());
        title.setFrame(rect(LEFT, self.y + 4.0, 160.0, 17.0));
        self.page.addSubview(&title);
    }

    /// A 0 to 100 percent slider; returns the label showing its value.
    fn slider(&mut self, tag: isize, title: &str, value: u8) -> Retained<NSTextField> {
        self.row_title(title);
        // SAFETY: the target implements the action and outlives the page.
        let slider = unsafe {
            NSSlider::sliderWithValue_minValue_maxValue_target_action(
                f64::from(value),
                0.0,
                100.0,
                Some(self.target),
                Some(sel!(blankrTransparency:)),
                mtm(),
            )
        };
        slider.setTag(tag);
        slider.setControlSize(NSControlSize::Small);
        slider.setContinuous(true);
        NSAccessibility::setAccessibilityLabel(&*slider, Some(&ns(title)));
        self.place(&slider, LEFT + 170.0, INNER - 214.0, 24.0);
        // SAFETY: AppKit's weight constant.
        let shown =
            label(&format!("{value}%"), &font(12.0, unsafe { NSFontWeightRegular }), &NSColor::secondaryLabelColor());
        shown.setAlignment(NSTextAlignment::Right);
        shown.setFrame(rect(WIDTH - LEFT - 40.0, self.y + 4.0, 40.0, 16.0));
        self.page.addSubview(&shown);
        self.y += 30.0;
        shown
    }

    /// One of a few choices, all in view.
    fn segments(&mut self, tag: isize, title: &str, choices: &[&str], selected: usize) {
        self.row_title(title);
        let titles: Vec<_> = choices.iter().map(|c| ns(c)).collect();
        // SAFETY: the target implements the action and outlives the page.
        let control = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &NSArray::from_retained_slice(&titles),
                NSSegmentSwitchTracking::SelectOne,
                Some(self.target),
                Some(sel!(blankrSetting:)),
                mtm(),
            )
        };
        control.setSelectedSegment(selected as isize);
        control.setTag(tag);
        control.setControlSize(NSControlSize::Small);
        NSAccessibility::setAccessibilityLabel(&*control, Some(&ns(title)));
        self.place(&control, LEFT + 170.0, INNER - 170.0, 24.0);
        self.y += 30.0;
    }

    fn popup(&mut self, tag: isize, title: &str, choices: &[&str], selected: usize) {
        self.row_title(title);
        let popup = NSPopUpButton::new(mtm());
        let titles: Vec<_> = choices.iter().map(|c| ns(c)).collect();
        popup.addItemsWithTitles(&NSArray::from_retained_slice(&titles));
        popup.selectItemAtIndex(selected as isize);
        popup.setTag(tag);
        popup.setControlSize(NSControlSize::Small);
        // SAFETY: the target implements the action and outlives the page.
        unsafe {
            popup.setTarget(Some(self.target));
            popup.setAction(Some(sel!(blankrSetting:)));
        }
        self.place(&popup, LEFT + 170.0, INNER - 170.0, 24.0);
        self.y += 30.0;
    }

    fn shortcut(&mut self, app: &App, which: Shortcut, title: &str) {
        self.row_title(title);
        let settings = app.settings();
        let current = match which {
            Shortcut::Clipboard => settings.clipboard_hotkey,
            Shortcut::Notes => settings.notes_hotkey,
        };
        let recording = app.recording() == Some(which);
        let text = match (&current, recording) {
            (_, true) => "Type shortcut\u{2026}".to_owned(),
            (Some(hotkey), _) => hotkey.display(),
            (None, _) => "None".to_owned(),
        };
        let button = IconButton::new(Style::tool(1.0), &format!("Change the {title} shortcut"), move || {
            blankr_ui::mac::after(0.0, move || {
                super::with(|app| app.start_recording(which));
            });
        });
        let tint = if recording { NSColor::controlAccentColor() } else { NSColor::labelColor() };
        // SAFETY: AppKit's weight constant.
        button.set_text(&text, &font(13.0, unsafe { NSFontWeightMedium }), &tint);
        // A key cap; filled with the accent only while it is listening.
        button.set_framed();
        button.set_active(recording);
        self.place(&button, LEFT + 170.0, INNER - 170.0, 24.0);
        self.y += 28.0;
        if app.shortcut_taken(which) {
            self.note("Another app is using this shortcut. Choose a different one.", &NSColor::systemRedColor());
        }
    }
}

/// Said when the other product's panel is open too.
fn companion_note() -> String {
    format!(
        "{} is running too and keeps a history of its own. Turn recording off in one of them if you only want one.",
        product().companion.name
    )
}

/// An application's name, from its identifier.
fn app_name(id: &str) -> String {
    let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
    workspace
        .URLForApplicationWithBundleIdentifier(&ns(id))
        .and_then(|url| url.path())
        .map(|path| {
            let path = path.to_string();
            let name = path.rsplit('/').next().unwrap_or(&path);
            name.trim_end_matches(".app").to_owned()
        })
        .unwrap_or_else(|| {
            // The password managers excluded from the start may not be installed.
            let known = match id {
                "com.1password.1password" => "1Password",
                "com.agilebits.onepassword7" => "1Password 7",
                "com.bitwarden.desktop" => "Bitwarden",
                "org.keepassxc.keepassxc" => "KeePassXC",
                other => other,
            };
            known.to_owned()
        })
}

/// Asks for applications and returns their identifiers.
fn choose_apps() -> Vec<String> {
    let panel = NSOpenPanel::openPanel(mtm());
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(true);
    panel.setMessage(Some(&ns(&format!("Choose apps whose copies {} should never record", product().name))));
    panel.setDirectoryURL(Some(&NSURL::fileURLWithPath_isDirectory(&ns("/Applications"), true)));
    // A file chooser needs this program in front. `activate` is newer than the oldest
    // macOS this runs on.
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm()).activateIgnoringOtherApps(true);
    if panel.runModal() != NSModalResponseOK {
        return Vec::new();
    }
    panel
        .URLs()
        .iter()
        .filter_map(|url| url.path())
        .filter_map(|path| NSBundle::bundleWithPath(&path)?.bundleIdentifier())
        .map(|id| id.to_string())
        .collect()
}

impl SettingsView {
    pub fn new() -> SettingsView {
        let frame = rect(0.0, 0.0, WIDTH, super::window::HEIGHT - 44.0);
        let view = NSScrollView::initWithFrame(NSScrollView::alloc(mtm()), frame);
        view.setHasVerticalScroller(true);
        view.setAutohidesScrollers(true);
        view.setDrawsBackground(false);
        // SAFETY: plain NSObject initialization.
        let target: Retained<Target> = unsafe { msg_send![Target::alloc(mtm()), init] };
        SettingsView { view, target, message: Default::default(), confirm: Cell::new(0), percent: Default::default() }
    }

    fn show_transparency(&self, percent: u8) {
        if let Some(label) = self.percent.borrow().as_ref() {
            label.setStringValue(&ns(&format!("{percent}%")));
        }
    }

    pub fn rebuild(&self, app: &App) {
        let settings = app.settings();
        let scrolled = self.view.contentView().bounds().origin.y;
        let page = Backdrop::new(None, &[]);
        let mut c = Column { page: &page, target: &self.target, y: 0.0 };
        let secondary = NSColor::secondaryLabelColor();
        let orange = NSColor::systemOrangeColor();

        c.heading("General");
        let login = system::login_state();
        c.checkbox(LOGIN, "Open at login", login != LoginState::Off);
        if login == LoginState::NeedsApproval {
            c.note("Waiting for your approval in System Settings, under Login Items.", &orange);
            c.buttons(&[(LOGIN_SETTINGS, "Open Login Items")]);
        }
        if product().has_editor {
            c.checkbox(MENU_BAR, "Keep running in the menu bar", true);
            c.note("Turning this off closes this panel and stops all background activity.", &secondary);
        }

        c.heading("Appearance");
        let look = app.look();
        let themes: Vec<_> = Appearance::ALL.iter().map(|a| a.title()).collect();
        let chosen = Appearance::ALL.iter().position(|a| *a == look.appearance).unwrap_or(0);
        c.segments(THEME, "Theme", &themes, chosen);
        let percent = c.slider(TRANSPARENCY, "Glass", look.transparency);
        *self.percent.borrow_mut() = Some(percent);
        let what = if product().has_editor { "the panel and the editor" } else { "the panel" };
        c.note(&format!("Liquid Glass for {what}. 0% is solid; higher lets more show through."), &secondary);
        if reduce_transparency() {
            c.note("Windows stay solid while Reduce transparency is on in System Settings.", &orange);
        }

        c.heading("Shortcuts");
        c.shortcut(app, Shortcut::Clipboard, "Clipboard history");
        c.shortcut(app, Shortcut::Notes, "Quick notes");
        if app.recording().is_some() {
            c.note("Press the new keys. Esc cancels; Delete removes the shortcut.", &secondary);
        }

        c.heading("Clipboard history");
        c.checkbox(RECORD, "Record what I copy", settings.clipboard_enabled);
        if settings.clipboard_enabled && system::companion_running() {
            c.note(&companion_note(), &secondary);
        }
        if settings.clipboard_enabled {
            if app.clipboard_denied() {
                let program = product().panel_program;
                c.note(&format!("macOS is blocking access. Allow {program} under Paste from Other Apps."), &orange);
                c.buttons(&[(PRIVACY, "Open Privacy Settings")]);
            } else if app.clipboard_asks() {
                let program = product().panel_program;
                c.note(&format!("macOS asks each time. To stop the questions, set {program} to Allow under Paste from Other Apps."), &orange);
                c.buttons(&[(PRIVACY, "Open Privacy Settings")]);
            }
            c.checkbox(PAUSE, "Pause recording", settings.paused);
            let next = if app.ignoring_next_copy() { "Next copy will be ignored" } else { "Ignore Next Copy" };
            c.buttons(&[(IGNORE_NEXT, next)]);
        }
        let position = |value: u32, list: &[(u32, &str)]| list.iter().position(|(v, _)| *v == value).unwrap_or(2);
        let names = |list: &[(u32, &'static str)]| list.iter().map(|(_, n)| *n).collect::<Vec<_>>();
        c.popup(SIZE, "History size", &names(SIZES), position(settings.max_items, SIZES));
        c.popup(KEEP, "Keep items for", &names(AGES), position(settings.keep_days, AGES));
        let order = ORDERS.iter().position(|(s, _)| *s == settings.sort).unwrap_or(0);
        c.popup(ORDER, "Order by", &ORDERS.iter().map(|(_, n)| *n).collect::<Vec<_>>(), order);
        c.checkbox(PASTE, "Paste straight away after choosing", settings.paste_automatically);
        let waiting = settings.paste_automatically && Accessibility::status() == Status::NotGranted;
        watch_accessibility(waiting);
        if waiting {
            let what = "Pasting needs the Accessibility permission. Until then, choosing only copies.";
            c.note(&Accessibility::explain(what), &orange);
            if Accessibility::help() == Help::Allow {
                c.buttons(&[(ACCESSIBILITY, "Open Accessibility Settings"), (ALREADY_ON, "It\u{2019}s already on")]);
            } else {
                c.buttons(&[(ACCESSIBILITY, "Open Accessibility Settings")]);
            }
        }

        c.heading("Privacy");
        c.checkbox(SENSITIVE, "Skip things that look like passwords or keys", settings.skip_sensitive);
        c.checkbox(CLEAR_ON_QUIT, "Clear history on quit (pins stay)", settings.clear_on_quit);
        c.note("Never record copies from:", &NSColor::labelColor());
        for id in &settings.excluded_apps {
            // SAFETY: AppKit's weight constant.
            let name = label(&app_name(id), &font(12.0, unsafe { NSFontWeightRegular }), &secondary);
            name.setToolTip(Some(&ns(id)));
            name.setFrame(rect(LEFT + 8.0, c.y + 3.0, INNER - 40.0, 16.0));
            page.addSubview(&name);
            let removed = id.clone();
            let remove = IconButton::new(Style::tool(1.0), &format!("Stop excluding {}", app_name(id)), move || {
                let removed = removed.clone();
                blankr_ui::mac::after(0.0, move || {
                    super::with(|app| {
                        app.change_settings(|s| s.excluded_apps.retain(|a| *a != removed));
                        app.refresh_settings();
                    });
                });
            });
            // SAFETY: AppKit's weight constant.
            remove.set_symbol("xmark", 9.0, unsafe { NSFontWeightSemibold });
            c.place(&remove, WIDTH - LEFT - 22.0, 22.0, 22.0);
            c.y += 22.0;
        }
        c.y += 4.0;
        c.buttons(&[(ADD_APP, "Add App\u{2026}")]);

        c.note("Never record text matching (one regular expression per line):", &NSColor::labelColor());
        let area = NSTextView::scrollableTextView(mtm());
        c.place(&area, LEFT, INNER, 58.0);
        if let Some(text) = area.documentView().and_then(|v| v.downcast::<NSTextView>().ok()) {
            text.setString(&ns(&settings.ignore_patterns.join("\n")));
            text.setRichText(false);
            text.setAllowsUndo(true);
            text.setAutomaticQuoteSubstitutionEnabled(false);
            text.setAutomaticDashSubstitutionEnabled(false);
            // SAFETY: AppKit's weight constant.
            text.setFont(Some(&font(12.0, unsafe { NSFontWeightRegular })));
            text.setDelegate(Some(ProtocolObject::from_ref(&*self.target)));
        }
        c.y += 66.0;
        let invalid: Vec<&String> = settings.ignore_patterns.iter().filter(|p| regex_check(p).is_some()).collect();
        if let Some(first) = invalid.first() {
            c.note(&format!("This pattern isn't valid and is not applied: {first}"), &NSColor::systemRedColor());
        }

        c.heading("Data");
        let clear = if self.confirm.get() == CLEAR { "Click Again to Clear" } else { "Clear History" };
        let all = if self.confirm.get() == CLEAR_ALL { "Click Again to Remove All" } else { "Clear Including Pins" };
        c.buttons(&[(CLEAR, clear), (CLEAR_ALL, all)]);
        c.note(
            &format!("Notes and clipboard history stay on this Mac. {} never sends them anywhere.", product().name),
            &secondary,
        );
        let message = self.message.borrow().clone();
        if !message.is_empty() {
            c.note(&message, &NSColor::systemRedColor());
        }
        c.buttons(&[(QUIT, &super::app::quit_title())]);
        let height = c.y + 12.0;

        page.setFrame(rect(0.0, 0.0, WIDTH, height));
        self.view.setDocumentView(Some(&page));
        let clip = self.view.contentView();
        let most = (height - clip.bounds().size.height).max(0.0);
        clip.scrollToPoint(NSPoint::new(0.0, scrolled.min(most)));
        self.view.reflectScrolledClipView(&clip);
    }

    fn apply(&self, app: &App, tag: isize, on: bool, choice: usize) {
        // A destructive button must be pressed twice in a row.
        let confirmed = self.confirm.replace(0) == tag;
        self.message.borrow_mut().clear();
        match tag {
            LOGIN => {
                if let Err(e) = system::set_open_at_login(on) {
                    *self.message.borrow_mut() = format!("Couldn't change the login item: {e}");
                }
            }
            MENU_BAR if !on => return app.disable_background(),
            THEME => {
                if let Some(&appearance) = Appearance::ALL.get(choice) {
                    app.change_look(|l| l.appearance = appearance);
                }
            }
            RECORD => app.change_settings(|s| {
                s.clipboard_enabled = on;
                s.paused = false;
            }),
            PAUSE => app.change_settings(|s| s.paused = on),
            PASTE => {
                app.change_settings(|s| s.paste_automatically = on);
                if on {
                    Accessibility::request_once();
                }
            }
            SENSITIVE => app.change_settings(|s| s.skip_sensitive = on),
            CLEAR_ON_QUIT => app.change_settings(|s| s.clear_on_quit = on),
            IGNORE_NEXT => app.ignore_next_copy(),
            SIZE => app.change_settings(|s| s.max_items = SIZES.get(choice).map_or(200, |c| c.0)),
            KEEP => app.change_settings(|s| s.keep_days = AGES.get(choice).map_or(0, |c| c.0)),
            ORDER => app.change_settings(|s| s.sort = ORDERS.get(choice).map_or(Sort::LastCopied, |c| c.0)),
            ADD_APP => {
                app.set_modal(true);
                let chosen = choose_apps();
                app.change_settings(|s| {
                    for id in chosen {
                        if !s.excluded_apps.contains(&id) {
                            s.excluded_apps.push(id);
                        }
                    }
                });
                app.set_modal(false);
            }
            CLEAR | CLEAR_ALL => {
                if confirmed {
                    app.clear_history(tag == CLEAR_ALL);
                } else {
                    self.confirm.set(tag);
                }
            }
            QUIT => return app.quit(),
            LOGIN_SETTINGS => system::open_login_settings(),
            ACCESSIBILITY => Accessibility::open_settings(),
            ALREADY_ON => Accessibility::say_already_on(),
            PRIVACY => system::open_privacy_settings(),
            _ => {}
        }
        app.refresh_settings();
    }
}

fn regex_check(pattern: &str) -> Option<String> {
    blankr_store::privacy::pattern_error(pattern)
}
