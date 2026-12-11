//! The helper's state and what ties its parts together.

use std::cell::{Cell, OnceCell, Ref, RefCell};

use blankr_core::VERSION;
#[cfg(feature = "test-hooks")]
use blankr_core::theme::Appearance;
use blankr_core::theme::{Look, glass};
use blankr_core::tools::{Id, Note, Tool};
use blankr_recorder::audio::{self, Access};
use blankr_recorder::session::{Folders, Kind, Notice, Phase, Session};
use blankr_recorder::{Area, Display, Event, format_elapsed};
use blankr_store::privacy::{self, TextRules};
use blankr_store::{Clipboard, Hotkey, Notes, Settings, Tab, now};
use blankr_ui::mac::{
    Prefs, after, app_id, colored_symbol, data_directory, mark_image, mtm, ns, observe, observe_system, post, rect,
    running_programs, timer, use_appearance, user_directory,
};
use blankr_ui::{PANEL_SUFFIX, keys, messages, product, save_look, saved_look};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{Message, sel};
use objc2_app_kit::{
    NSAccessibility, NSAlert, NSApplication, NSCellImagePosition, NSColor, NSControlStateValueOn, NSEvent, NSEventMask,
    NSEventModifierFlags, NSEventType, NSFont, NSFontWeightMedium, NSImage, NSMenu, NSMenuItem, NSRunningApplication,
    NSScreen, NSSquareStatusItemLength, NSStatusBar, NSStatusBarButton, NSStatusItem, NSVariableStatusItemLength,
    NSView, NSWindow,
};
use objc2_foundation::{NSNumber, NSPoint, NSProcessInfo, NSSearchPathDirectory, NSString, NSTimer};

use super::Delegate;
use super::apps::AppsView;
use super::area::Picker;
use super::cleaner::CleanerView;
use super::dismiss;
use super::history::HistoryView;
use super::hotkeys::Hotkeys;
use super::monitor::SystemView;
use super::notes::NotesView;
use super::other::OtherView;
use super::paste;
use super::pasteboard::Monitor;
use super::permissions::Accessibility;
use super::recorder::{self, RecorderView};
use super::settings::SettingsView;
use super::system;
use super::tools;
use super::window::{PAGES, PanelWindow, menu_bar_edit_commands};
use crate::dismissal::{self, Closed, Event as Outside, Guard, Toggle};

const POLL_SECONDS: f64 = 0.5;
/// The side of the menu bar mark's square, in points.
const MENU_BAR_ICON: f64 = 18.0;
const HOUSEKEEPING_SECONDS: f64 = 3600.0;
const SHOW_CLIPBOARD_HOTKEY: u32 = 1;
const SHOW_NOTES_HOTKEY: u32 = 2;
/// How often the running time is brought up to date.
const CAPTURE_TICK: f64 = 0.5;
/// The settings key under which the recorder remembers "entire screen" or "area".
const CAPTURE_AREA: &str = "recorder.area";
/// The setting that remembers whether sound is recorded rather than the screen.
const CAPTURE_AUDIO: &str = "recorder.audio";
/// How often the level display moves: once for each of its bars.
const METER_TICK: f64 = 0.05;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Notes,
    Clipboard,
    Recorder,
    System,
    Apps,
    Cleaner,
    Other,
    Settings,
}

impl Page {
    fn of(tab: Tab) -> Page {
        match tab {
            Tab::Notes => Page::Notes,
            Tab::Clipboard => Page::Clipboard,
            Tab::Recorder => Page::Recorder,
            Tab::System => Page::System,
            Tab::Apps => Page::Apps,
            Tab::Cleaner => Page::Cleaner,
            Tab::Other => Page::Other,
        }
    }

    /// The tab to remember; settings are not one.
    fn tab(self) -> Option<Tab> {
        match self {
            Page::Notes => Some(Tab::Notes),
            Page::Clipboard => Some(Tab::Clipboard),
            Page::Recorder => Some(Tab::Recorder),
            Page::System => Some(Tab::System),
            Page::Apps => Some(Tab::Apps),
            Page::Cleaner => Some(Tab::Cleaner),
            Page::Other => Some(Tab::Other),
            Page::Settings => None,
        }
    }
}

/// Which shortcut is being recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Clipboard,
    Notes,
}

/// What choosing a history entry should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Copy, and paste too if the user asked for that in settings.
    Standard,
    Copy,
    Paste,
    PastePlain,
}

/// Why a pick could only be copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteProblem {
    /// The Accessibility permission is missing.
    Permission,
    /// There is no other app to paste into.
    NoTarget,
    Failed(paste::Failure),
}

impl PasteProblem {
    /// What to tell the person, in plain words.
    pub fn explain(&self) -> String {
        match self {
            PasteProblem::Permission => Accessibility::explain(
                "Copied, but not pasted: pasting needs the Accessibility permission. Press \u{2318}V for now.",
            ),
            PasteProblem::NoTarget => {
                "Copied, but there was no app to paste into. Click where you want it and press \u{2318}V.".to_owned()
            }
            PasteProblem::Failed(paste::Failure::NoFocus(app)) => format!(
                "Copied, but not pasted: {app} did not come back to the front. Click there and press \u{2318}V."
            ),
            PasteProblem::Failed(paste::Failure::NoKeys) => {
                "Copied, but macOS would not press the keys. Press \u{2318}V yourself.".to_owned()
            }
        }
    }
}

/// The panel and its pages, built the first time it is opened.
pub struct Ui {
    pub window: PanelWindow,
    pub notes: NotesView,
    pub history: HistoryView,
    pub system: SystemView,
    pub recorder: RecorderView,
    pub apps: AppsView,
    pub cleaner: CleanerView,
    pub other: OtherView,
    pub settings: SettingsView,
}

pub struct App {
    delegate: Retained<Delegate>,
    prefs: Prefs,
    pub notes: Notes,
    pub history: RefCell<Clipboard>,
    settings: RefCell<Settings>,
    rules: RefCell<TextRules>,
    status: Retained<NSStatusItem>,
    look: Cell<Look>,
    /// Notices other menu bar items being used while the panel is open.
    watcher: dismiss::Watcher,
    ui: OnceCell<Ui>,
    page: Cell<Page>,
    monitor: Monitor,
    /// Why the last pick was copied but not pasted, shown on the Clipboard tab.
    paste_problem: RefCell<Option<PasteProblem>>,
    polling: RefCell<Option<Retained<NSTimer>>>,
    hotkeys: Hotkeys,
    /// Shortcuts another program already holds.
    taken: RefCell<Vec<Shortcut>>,
    recording: Cell<Option<Shortcut>>,
    ignore_next: Cell<bool>,
    /// A file chooser is open, so the panel's keyboard commands are off.
    modal: Cell<bool>,
    /// When the panel may close by itself: see `dismissal`.
    guard: Cell<Guard>,
    tools: Vec<Box<dyn Tool>>,
    /// Why a utility could not be switched on, until it is tried again.
    tool_notes: RefCell<Vec<(Id, Note)>>,
    /// The recording under way, and how the last one ended.
    capture: RefCell<Session>,
    /// The screen chosen to record, if not the main one.
    capture_screen: Cell<Option<u64>>,
    /// The overlay in which an area is being chosen.
    picker: RefCell<Option<Picker>>,
    capture_timer: RefCell<Option<Retained<NSTimer>>>,
    /// Moves the level display, only while it can be seen.
    meter_timer: RefCell<Option<Retained<NSTimer>>>,
    /// The system's request for the microphone is on screen.
    asking_microphone: Cell<bool>,
}

/// What the command line asked to show: `--show <tab or "">`.
fn requested_tab() -> Option<String> {
    let arguments: Vec<String> = NSProcessInfo::processInfo().arguments().iter().map(|a| a.to_string()).collect();
    let at = arguments.iter().position(|a| a == "--show")?;
    Some(arguments.get(at + 1).cloned().unwrap_or_default())
}

/// Whether a panel that started before this one is running. (The editor shares the
/// identifier, and a panel from 2.2.0 or earlier has the longer one.)
fn another_instance() -> bool {
    let app = app_id();
    let Some(program) = std::env::current_exe().ok().and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
    else {
        return false;
    };
    let me = NSRunningApplication::currentApplication();
    let started = |a: &NSRunningApplication| a.launchDate().map(|d| d.timeIntervalSinceReferenceDate());
    let mine = (started(&me).unwrap_or(f64::MAX), std::process::id() as i32);
    // Two started together must not both give way: the later one does.
    running_programs(&[&app, &format!("{app}{PANEL_SUFFIX}")], &program)
        .iter()
        .filter(|other| other.processIdentifier() != mine.1)
        .any(|other| (started(other).unwrap_or(0.0), other.processIdentifier()) < mine)
}

/// The product's mark as a template image: macOS tints it for the menu bar behind it (light,
/// dark, or coloured by the wallpaper) and when it is highlighted, so it stays visible.
fn menu_bar_icon() -> Retained<NSImage> {
    mark_image(product().mark, MENU_BAR_ICON)
}

/// blankr.'s panel is only part of the app; Buddy's is all of it.
pub fn quit_title() -> String {
    let product = product();
    if product.has_editor { format!("Quit {} Menu Bar", product.name) } else { format!("Quit {}", product.name) }
}

/// Where recordings are made and where they end up.
fn capture_folders() -> Folders {
    let desktop = user_directory(NSSearchPathDirectory::DesktopDirectory).unwrap_or_else(data_directory);
    Folders { work: blankr_recorder::work_folder(&data_directory()), desktop }
}

/// The AppKit screen for a display's number.
fn screen_of(display: u64) -> Option<Retained<NSScreen>> {
    let key = NSString::from_str("NSScreenNumber");
    NSScreen::screens(mtm()).iter().find(|screen| {
        let number = screen.deviceDescription().objectForKey(&key).and_then(|n| n.downcast::<NSNumber>().ok());
        number.is_some_and(|n| u64::from(n.unsignedIntValue()) == display)
    })
}

fn report(what: &str, error: &blankr_store::Error) {
    let alert = NSAlert::new(mtm());
    alert.setMessageText(&ns(what));
    alert.setInformativeText(&ns(&format!("{error}\nNothing was changed or deleted.")));
    // `activate` is newer than the oldest macOS this runs on.
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm()).activateIgnoringOtherApps(true);
    alert.runModal();
}

impl App {
    /// Decides whether the helper should run at all, and opens its data.
    pub fn launch(delegate: &Delegate) -> Option<App> {
        let prefs = Prefs::shared();
        if another_instance() {
            // A panel that belongs to an editor is started a second time by its login item
            // or the editor, which must not open it unless they ask to. A person opening a
            // panel that stands alone wants to see it.
            if requested_tab().is_some() || !product().has_editor {
                post(messages::SHOW_PANEL, &requested_tab().unwrap_or_default());
            }
            return None;
        }
        // Started at login after being switched off in the editor: tidy up and leave.
        if product().has_editor && prefs.bool(keys::RUN_IN_BACKGROUND) != Some(true) && requested_tab().is_none() {
            let _ = system::set_open_at_login(false);
            return None;
        }
        let directory = data_directory().join("Panel");
        let notes = match Notes::open(&directory) {
            Ok(notes) => notes,
            Err(e) => {
                report(&format!("{} couldn't open your quick notes.", product().name), &e);
                return None;
            }
        };
        let history = match Clipboard::open(&directory) {
            Ok(history) => history,
            Err(e) => {
                report(&format!("{} couldn't open the clipboard history.", product().name), &e);
                return None;
            }
        };
        let settings =
            notes.saved_settings().ok().flatten().unwrap_or_else(|| Settings::first(product().shifted_shortcuts));
        let page = Page::of(settings.tab);
        let status = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
        Some(App {
            delegate: delegate.retain(),
            notes,
            history: RefCell::new(history),
            rules: RefCell::new(TextRules::new(&settings)),
            settings: RefCell::new(settings),
            status,
            watcher: dismiss::Watcher::default(),
            look: Cell::new(saved_look(&prefs)),
            prefs,
            ui: OnceCell::new(),
            page: Cell::new(page),
            monitor: Monitor::new(),
            paste_problem: RefCell::new(None),
            polling: RefCell::new(None),
            hotkeys: Hotkeys::default(),
            taken: RefCell::new(Vec::new()),
            recording: Cell::new(None),
            ignore_next: Cell::new(false),
            modal: Cell::new(false),
            guard: Cell::new(Guard::new()),
            tools: tools::all(),
            tool_notes: RefCell::new(Vec::new()),
            capture: RefCell::default(),
            capture_screen: Cell::new(None),
            picker: RefCell::new(None),
            capture_timer: RefCell::new(None),
            meter_timer: RefCell::new(None),
            asking_microphone: Cell::new(false),
        })
    }

    pub fn start(&self) {
        use_appearance(self.look.get().appearance);
        self.prefs.set_string(keys::PANEL_VERSION, VERSION);
        observe(messages::LOOK_FROM_EDITOR, |message| {
            super::with(|app| {
                if let Some(look) = Look::parse(&message) {
                    app.show_look(look);
                    app.refresh_settings();
                }
            });
        });
        self.install_status_item();
        // The system's light or dark choice, and the accent colour, can change at any time.
        for name in ["AppleInterfaceThemeChangedNotification", "AppleColorPreferencesChangedNotification"] {
            observe_system(name, || {
                // The system finishes switching first.
                after(0.15, || {
                    super::with(App::appearance_changed);
                });
            });
        }
        menu_bar_edit_commands();
        self.register_hotkeys();
        self.update_polling();
        self.housekeeping();
        // "Quit Apps on Close" carries on after a restart, if it was on.
        super::apps::start_background(self);
        // Anything an earlier run was still recording when it died.
        blankr_recorder::recover_later(&capture_folders(), |event| {
            DispatchQueue::main().exec_async(move || {
                super::with(|app| app.capture_event(event));
            });
        });
        timer(HOUSEKEEPING_SECONDS, true, || {
            super::with(App::housekeeping);
        });
        observe(messages::SHOW_PANEL, |tab| {
            super::with(|app| app.show_named(&tab));
        });
        observe(messages::QUIT_PANEL, |reason| {
            super::with(|app| {
                if reason == "disabled" {
                    let _ = system::set_open_at_login(false);
                }
                app.quit();
            });
        });
        blankr_ui::mac::on_display_options_changed(|| {
            super::with(|app| app.refresh_glass());
        });
        #[cfg(feature = "test-hooks")]
        observe("testAppearance", |value| blankr_ui::mac::pretend_system_appearance(value == "dark"));
        #[cfg(feature = "test-hooks")]
        observe("testGlass", |value| {
            super::with(|app| {
                app.change_look(|l| l.transparency = value.parse().unwrap_or(0));
                app.refresh_settings();
            });
        });
        #[cfg(feature = "test-hooks")]
        observe("testTheme", |value| {
            super::with(|app| {
                app.change_look(|l| l.appearance = Appearance::from_key(&value));
                app.refresh_settings();
            });
        });
        // "x,y" in screen coordinates, as if another program had been clicked there.
        #[cfg(feature = "test-hooks")]
        observe("testClick", |at| {
            let mut parts = at.split(',').filter_map(|p| p.parse::<f64>().ok());
            if let (Some(x), Some(y)) = (parts.next(), parts.next()) {
                super::with(|app| app.clicked_elsewhere(NSPoint::new(x, y)));
            }
        });
        #[cfg(feature = "test-hooks")]
        observe("testCapture", |command| {
            super::with(|app| app.test_capture(&command));
        });
        #[cfg(feature = "test-hooks")]
        observe("testSnapshot", |path| {
            super::with(|app| {
                let Some(ui) = app.ui.get() else { return };
                if path.ends_with("-picker.png") {
                    if let Some(picker) = app.picker.borrow().as_ref() {
                        blankr_ui::mac::snapshot(picker.view(), &path);
                    }
                } else if path.ends_with("-status.png") {
                    if let Some(button) = app.status.button(mtm()) {
                        blankr_ui::mac::snapshot(&button, &path);
                    }
                } else if path.ends_with("-recorder.png") {
                    blankr_ui::mac::snapshot(ui.recorder.page(), &path);
                } else if path.ends_with("-page.png") {
                    blankr_ui::mac::snapshot(ui.system.page(), &path);
                } else if let Some(view) = ui.window.window().contentView() {
                    blankr_ui::mac::snapshot(&view, &path);
                }
            });
        });
        #[cfg(feature = "test-hooks")]
        observe("testKey", |key| {
            super::with(|app| app.test_key(&key));
        });
        #[cfg(feature = "test-hooks")]
        observe("testExitKeys", |held| tools::cleaning::test_exit_keys(held == "1"));
        if let Some(tab) = requested_tab() {
            // After launching has settled, so the panel can take the keyboard.
            after(0.1, move || {
                super::with(|app| app.show_named(&tab));
            });
        }
    }

    fn housekeeping(&self) {
        let settings = self.settings();
        if let Err(e) = self.history.borrow().trim(&settings, now()) {
            eprintln!("trimming history failed: {e}");
        }
        if let Err(e) = self.notes.back_up_if_due() {
            eprintln!("backing up notes failed: {e}");
        }
        self.refresh_history();
    }

    pub fn flush(&self) {
        if let Some(ui) = self.ui.get() {
            ui.notes.flush(&self.notes);
        }
    }

    pub fn will_quit(&self) {
        // Input and sleep go back to normal before anything else.
        for tool in &self.tools {
            tool.stop();
        }
        // A recording under way is saved first, with nothing left on screen meanwhile.
        self.picker.take();
        self.hide();
        self.capture.borrow_mut().finish_before_quitting();
        self.flush();
        if self.settings().clear_on_quit
            && let Err(e) = self.history.borrow().clear(false)
        {
            eprintln!("clearing history failed: {e}");
        }
    }

    pub fn quit(&self) {
        NSApplication::sharedApplication(mtm()).terminate(None);
    }

    /// Stops running in the menu bar altogether, until the editor switches it on again.
    pub fn disable_background(&self) {
        self.flush();
        self.prefs.set_bool(keys::RUN_IN_BACKGROUND, false);
        let _ = system::set_open_at_login(false);
        post(messages::BACKGROUND_CHANGED, "");
        self.quit();
    }

    pub fn open_editor(&self) {
        self.flush();
        system::open_editor();
    }

    // Settings

    pub fn settings(&self) -> Settings {
        self.settings.borrow().clone()
    }

    /// Changes, saves and applies the settings.
    pub fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        let before = self.settings();
        let mut after_change = before.clone();
        change(&mut after_change);
        if before == after_change {
            return;
        }
        if let Err(e) = self.notes.save_settings(&after_change) {
            eprintln!("saving settings failed: {e}");
        }
        *self.rules.borrow_mut() = TextRules::new(&after_change);
        *self.settings.borrow_mut() = after_change.clone();
        if (before.clipboard_hotkey, before.notes_hotkey)
            != (after_change.clipboard_hotkey.clone(), after_change.notes_hotkey.clone())
        {
            self.register_hotkeys();
        }
        if (before.clipboard_enabled, before.paused) != (after_change.clipboard_enabled, after_change.paused) {
            self.update_polling();
        }
        if (before.max_items, before.keep_days) != (after_change.max_items, after_change.keep_days) {
            let _ = self.history.borrow().trim(&after_change, now());
        }
        self.update_status_icon();
        self.refresh_history();
    }

    // Appearance

    pub fn look(&self) -> Look {
        self.look.get()
    }

    /// Saves a choice about appearance and shows it at once, here and in the editor.
    pub fn change_look(&self, change: impl FnOnce(&mut Look)) {
        let mut look = self.look.get();
        change(&mut look);
        look.transparency = look.transparency.min(glass::MAXIMUM);
        save_look(&self.prefs, look);
        self.show_look(look);
        if product().has_editor {
            post(messages::LOOK_FROM_PANEL, &look.message());
        }
    }

    fn show_look(&self, look: Look) {
        self.look.set(look);
        use_appearance(look.appearance);
        if let Some(ui) = self.ui.get() {
            ui.window.set_transparency(look.transparency);
            ui.apps.refresh_appearance();
            ui.cleaner.refresh_appearance();
        }
    }

    /// The system's appearance or accent colour changed: repaints everything drawn.
    /// Dynamic colours resolve again by themselves when a view draws; this makes sure
    /// every view does, and redoes what is cached.
    fn appearance_changed(&self) {
        if let Some(ui) = self.ui.get() {
            ui.window.refresh_glass();
            ui.apps.refresh_appearance();
            ui.cleaner.refresh_appearance();
            ui.window.redraw();
        }
        self.update_status_icon();
        self.refresh_settings();
    }

    pub fn refresh_glass(&self) {
        if let Some(ui) = self.ui.get() {
            ui.window.refresh_glass();
            ui.apps.refresh_appearance();
            ui.cleaner.refresh_appearance();
        }
        // The settings page says when macOS is keeping windows solid.
        self.refresh_settings();
    }

    pub fn toggle_pause(&self) {
        self.change_settings(|s| s.paused = !s.paused);
        self.refresh_settings();
    }

    pub fn ignore_next_copy(&self) {
        self.ignore_next.set(true);
        self.refresh_settings();
    }

    pub fn ignoring_next_copy(&self) -> bool {
        self.ignore_next.get()
    }

    pub fn refresh_settings(&self) {
        if self.page.get() == Page::Settings
            && let Some(ui) = self.ui.get()
        {
            ui.settings.rebuild(self);
        }
    }

    /// Runs `change` on the dismissal rules.
    fn guarded<R>(&self, change: impl FnOnce(&mut Guard) -> R) -> R {
        let mut guard = self.guard.get();
        let result = change(&mut guard);
        self.guard.set(guard);
        result
    }

    /// A file chooser, alert or menu of the panel's is open (or has closed): the panel
    /// does not close because the active program or window changes meanwhile.
    pub fn set_modal(&self, modal: bool) {
        self.modal.set(modal);
        self.menu_tracking(modal);
        if !modal && let Some(ui) = self.ui.get() {
            ui.window.take_keyboard();
        }
    }

    /// A menu (a context menu, or the icon's) opened or closed. Only closing the panel
    /// by itself waits; keyboard commands are not affected.
    pub fn menu_tracking(&self, open: bool) {
        self.guarded(|g| if open { g.modal_began() } else { g.modal_ended(dismissal::now()) });
    }

    /// Another program came to the front (Cmd-Tab, a Space switch, a click on a window).
    pub fn program_activated(&self, own_program: bool) {
        self.leave_if(Outside::Activated { own_program });
    }

    /// Closes the open panel if `event` calls for it. Only hides: whatever is running
    /// (recording, clipboard watching, utilities) carries on.
    fn leave_if(&self, event: Outside) {
        if !self.ui.get().is_some_and(|ui| ui.window.visible()) {
            return;
        }
        if self.guard.get().should_dismiss(event, dismissal::now()) {
            self.close(Closed::Left);
        }
    }

    // Clipboard

    fn update_polling(&self) {
        let settings = self.settings();
        let wanted = settings.clipboard_enabled && !settings.paused;
        let mut polling = self.polling.borrow_mut();
        match (wanted, polling.is_some()) {
            (true, false) => {
                // Whatever is on the clipboard already was copied before recording began.
                self.monitor.skip_current();
                let new = timer(POLL_SECONDS, true, || {
                    super::with(App::poll);
                });
                // Lets the system group these wake-ups with others to save power.
                new.setTolerance(POLL_SECONDS / 2.0);
                *polling = Some(new);
            }
            (false, true) => {
                if let Some(old) = polling.take() {
                    old.invalidate();
                }
            }
            _ => {}
        }
    }

    fn poll(&self) {
        if !self.monitor.changed() {
            return;
        }
        if self.ignore_next.replace(false) {
            self.refresh_settings();
            return;
        }
        let settings = self.settings();
        let Some(clip) = self.monitor.read(&settings) else { return };
        if privacy::TextRules::check(&self.rules.borrow(), &clip.text).is_some() {
            return;
        }
        let added = {
            let mut history = self.history.borrow_mut();
            let added = history.add(&clip, now());
            if matches!(added, Ok(Some(_))) {
                let _ = history.trim(&settings, now());
            }
            added
        };
        match added {
            Ok(Some(_)) => self.show_new_copy(),
            Ok(None) => {}
            Err(e) => eprintln!("recording a copy failed: {e}"),
        }
    }

    pub fn clipboard_denied(&self) -> bool {
        self.monitor.denied()
    }

    pub fn clipboard_asks(&self) -> bool {
        self.monitor.asks()
    }

    /// Puts a new copy in view. While the panel sits open beside other work, the
    /// selection follows the latest copy.
    fn show_new_copy(&self) {
        if let Some(ui) = self.ui.get()
            && !ui.window.has_keyboard()
        {
            ui.history.deselect();
        }
        self.refresh_history();
    }

    pub fn refresh_history(&self) {
        if self.page.get() == Page::Clipboard
            && let Some(ui) = self.ui.get()
            && ui.window.visible()
        {
            ui.history.refresh(self);
        }
    }

    pub fn choose(&self, id: i64, choice: Choice) {
        let contents = match self.history.borrow().contents(id) {
            Ok(contents) if !contents.is_empty() => contents,
            _ => return,
        };
        if !self.monitor.write(&contents, choice == Choice::PastePlain) {
            // Nothing was copied, so there is nothing to paste.
            return system::beep();
        }
        let _ = self.history.borrow().touch(id, now());
        self.paste_problem.take();
        let paste = match choice {
            Choice::Standard => self.settings().paste_automatically,
            Choice::Copy => false,
            Choice::Paste | Choice::PastePlain => true,
        };
        if !paste {
            self.refresh_history();
            if let Some(ui) = self.ui.get() {
                ui.history.say("Copied");
            }
            return;
        }
        // A missing permission or app is said while the panel is still there to say it.
        let target = paste::target();
        if !paste::allowed(false) {
            self.show_paste_problem(PasteProblem::Permission);
            // macOS's own question, the first time only.
            paste::allowed(true);
            return;
        }
        let Some(target) = target else { return self.show_paste_problem(PasteProblem::NoTarget) };
        self.close(Closed::Pasting);
        paste::send(target, |result| {
            if let Err(failure) = result {
                super::with(|app| {
                    app.show(Page::Clipboard);
                    app.show_paste_problem(PasteProblem::Failed(failure));
                });
            }
        });
    }

    fn show_paste_problem(&self, problem: PasteProblem) {
        system::beep();
        *self.paste_problem.borrow_mut() = Some(problem);
        self.refresh_history();
    }

    /// What the Clipboard tab should be saying about the last pick, if anything.
    pub fn paste_problem(&self) -> Option<PasteProblem> {
        let problem = self.paste_problem.borrow().clone();
        // Nothing left to say once the permission has been given.
        if problem == Some(PasteProblem::Permission) && paste::allowed(false) {
            self.paste_problem.take();
            return None;
        }
        problem
    }

    pub fn dismiss_paste_problem(&self) {
        self.paste_problem.take();
        self.refresh_history();
    }

    pub fn delete_item(&self, id: i64) {
        if let Err(e) = self.history.borrow().delete(id) {
            eprintln!("deleting failed: {e}");
        }
        self.refresh_history();
    }

    pub fn toggle_pin(&self, id: i64, pinned: bool) {
        if let Ok(false) = self.history.borrow().set_pinned(id, !pinned) {
            // Every shortcut letter is in use.
            system::beep();
        }
        self.refresh_history();
    }

    pub fn clear_history(&self, everything: bool) {
        if let Err(e) = self.history.borrow().clear(everything) {
            eprintln!("clearing history failed: {e}");
        }
        self.refresh_history();
    }

    // Utilities

    fn tool(&self, id: Id) -> Option<&dyn Tool> {
        self.tools.iter().find(|t| t.id() == id).map(|t| &**t)
    }

    pub fn tool_on(&self, id: Id) -> bool {
        self.tool(id).is_some_and(Tool::is_on)
    }

    pub fn tool_note(&self, id: Id) -> Option<Note> {
        self.tool_notes.borrow().iter().find(|(t, _)| *t == id).map(|(_, note)| note.clone())
    }

    pub fn set_tool(&self, id: Id, on: bool) {
        let Some(tool) = self.tool(id) else { return };
        self.tool_notes.borrow_mut().retain(|(t, _)| *t != id);
        if !on {
            tool.stop();
        } else if let Err(note) = tool.start(&self.settings().tool_choices) {
            self.tool_notes.borrow_mut().push((id, note));
        }
        self.tools_changed();
    }

    pub fn set_tool_choice(&self, key: &str, value: u32) {
        self.change_settings(|s| {
            s.tool_choices.insert(key.to_owned(), value);
        });
        self.tools_changed();
    }

    /// A utility was switched, by the user or by itself.
    pub fn tools_changed(&self) {
        self.update_status_icon();
        if self.page.get() == Page::Other
            && let Some(ui) = self.ui.get()
        {
            ui.other.rebuild(self);
        }
    }

    // System monitor

    pub fn read_system(&self) {
        if let Some(ui) = self.ui.get() {
            ui.system.read_if_running();
        }
    }

    // Recorder

    pub fn capture(&self) -> Ref<'_, Session> {
        self.capture.borrow()
    }

    /// What the Record button records.
    pub fn capture_kind(&self) -> Kind {
        if self.settings.borrow().tool_choices.get(CAPTURE_AUDIO) == Some(&1) { Kind::Audio } else { Kind::Screen }
    }

    pub fn set_capture_kind(&self, kind: Kind) {
        self.change_settings(|s| {
            s.tool_choices.insert(CAPTURE_AUDIO.to_owned(), u32::from(kind == Kind::Audio));
        });
        let mut capture = self.capture.borrow_mut();
        // Why the other kind couldn't start no longer matters.
        if capture.notice().is_some_and(Notice::about_starting) {
            capture.set_notice(None);
        }
        drop(capture);
        self.refresh_recorder();
    }

    pub fn capture_area_mode(&self) -> bool {
        self.settings.borrow().tool_choices.get(CAPTURE_AREA) == Some(&1)
    }

    pub fn set_capture_area_mode(&self, area: bool) {
        self.change_settings(|s| {
            s.tool_choices.insert(CAPTURE_AREA.to_owned(), u32::from(area));
        });
        self.refresh_recorder();
    }

    /// The screen that will be recorded.
    pub fn capture_display<'a>(&self, displays: &'a [Display]) -> Option<&'a Display> {
        let chosen = self.capture_screen.get();
        let found = displays.iter().find(|d| Some(d.id) == chosen);
        found.or_else(|| displays.iter().find(|d| d.main)).or_else(|| displays.first())
    }

    pub fn set_capture_display(&self, index: usize) {
        self.capture_screen.set(blankr_recorder::displays().get(index).map(|d| d.id));
        self.refresh_recorder();
    }

    pub fn record_pressed(&self) {
        if self.capture.borrow().busy() || self.picker.borrow().is_some() {
            return;
        }
        if self.capture_kind() == Kind::Audio {
            return self.record_audio();
        }
        if !blankr_recorder::allowed() {
            blankr_recorder::ask_permission();
            self.capture.borrow_mut().set_notice(Some(Notice::Permission));
            return self.refresh_recorder();
        }
        let displays = blankr_recorder::displays();
        let Some(display) = self.capture_display(&displays).cloned() else { return };
        if self.capture_area_mode() {
            self.choose_area(display);
        } else {
            self.begin_capture(&display, None);
        }
    }

    fn record_audio(&self) {
        match audio::access() {
            Access::Allowed => self.begin_audio(),
            // The system's own request, one at a time.
            Access::Ask => {
                if !self.asking_microphone.replace(true) {
                    audio::ask(|granted| {
                        super::with(|app| app.microphone_answered(granted));
                    });
                }
            }
            Access::Denied => self.microphone_answered(false),
        }
    }

    fn microphone_answered(&self, granted: bool) {
        self.asking_microphone.set(false);
        // Not if something else was chosen while the system's request was up.
        if self.capture_kind() != Kind::Audio || self.picker.borrow().is_some() {
            return;
        }
        if granted {
            self.begin_audio();
        } else {
            self.capture.borrow_mut().set_notice(Some(Notice::MicrophonePermission));
            self.refresh_recorder();
        }
    }

    /// Records sound. The panel stays where it is.
    fn begin_audio(&self) {
        self.capture.borrow_mut().start_audio(product().name, &capture_folders(), |event| {
            super::with(|app| app.capture_event(event));
        });
        self.capture_changed();
    }

    fn choose_area(&self, display: Display) {
        let Some(screen) = screen_of(display.id) else { return };
        let scale = f64::from(display.width) / screen.frame().size.width;
        // The panel steps aside while the area is chosen.
        self.hide();
        let picker = Picker::open(&screen, scale, move |corners| {
            super::with(|app| app.area_chosen(&display, scale, corners));
        });
        *self.picker.borrow_mut() = Some(picker);
    }

    fn area_chosen(&self, display: &Display, scale: f64, corners: Option<(NSPoint, NSPoint)>) {
        drop(self.picker.take());
        let area = corners.and_then(|(a, b)| {
            let pixels = |p: NSPoint| (p.x * scale, p.y * scale);
            Area::between(pixels(a), pixels(b), (display.width, display.height))
        });
        match area {
            Some(area) => self.begin_capture(display, Some(area)),
            None => self.show(Page::Recorder),
        }
    }

    fn begin_capture(&self, display: &Display, area: Option<Area>) {
        // Out of the way of what is being recorded.
        self.hide();
        self.capture.borrow_mut().start(product().name, &capture_folders(), display, area, |event| {
            super::with(|app| app.capture_event(event));
        });
        if !self.capture.borrow().busy() {
            self.show(Page::Recorder);
        }
        self.capture_changed();
    }

    pub fn pause_capture(&self) {
        self.capture.borrow_mut().pause_or_resume();
        self.capture_changed();
    }

    pub fn stop_capture(&self) {
        self.capture.borrow_mut().stop();
        self.capture_changed();
    }

    /// Stops a recording of the screen; sound carries on behind a locked screen.
    pub fn stop_screen_capture(&self) {
        if self.capture.borrow().kind() == Kind::Screen {
            self.stop_capture();
        }
    }

    pub fn capture_event(&self, event: Event) {
        let ended = matches!(event, Event::Saved(_) | Event::CutShort(..) | Event::Failed(_));
        #[cfg(feature = "test-hooks")]
        eprintln!("recorder: {event:?}");
        self.capture.borrow_mut().handle(event);
        self.capture_changed();
        // Say where the file went, also when the recording ended by itself.
        if ended {
            self.show(Page::Recorder);
        }
    }

    pub fn reveal_capture(&self) {
        if let Some(Notice::Saved(saved) | Notice::Recovered(saved) | Notice::CutShort(saved, _)) =
            self.capture.borrow().notice()
        {
            recorder::reveal(saved);
        }
    }

    /// The recording started, paused, resumed or ended.
    fn capture_changed(&self) {
        let running = matches!(self.capture.borrow().phase(), Phase::Starting | Phase::Recording | Phase::Paused);
        let mut timer_slot = self.capture_timer.borrow_mut();
        if running && timer_slot.is_none() {
            let ticking = timer(CAPTURE_TICK, true, || {
                super::with(App::capture_tick);
            });
            ticking.setTolerance(CAPTURE_TICK / 5.0);
            *timer_slot = Some(ticking);
        } else if !running && let Some(old) = timer_slot.take() {
            old.invalidate();
        }
        drop(timer_slot);
        self.update_status_icon();
        self.refresh_recorder();
        self.update_meter();
    }

    /// Runs the level display while sound is being recorded and there is someone to see it.
    fn update_meter(&self) {
        let capture = self.capture.borrow();
        let wanted = capture.kind() == Kind::Audio
            && capture.phase() == Phase::Recording
            && self.page.get() == Page::Recorder
            && self.ui.get().is_some_and(|ui| ui.window.visible());
        drop(capture);
        let mut timer_slot = self.meter_timer.borrow_mut();
        if wanted && timer_slot.is_none() {
            let ticking = timer(METER_TICK, true, || {
                super::with(|app| {
                    if let Some(ui) = app.ui.get() {
                        ui.recorder.meter(&app.capture.borrow());
                    }
                });
            });
            ticking.setTolerance(METER_TICK / 5.0);
            *timer_slot = Some(ticking);
        } else if !wanted && let Some(old) = timer_slot.take() {
            old.invalidate();
        }
    }

    fn capture_tick(&self) {
        self.update_status_icon();
        if let Some(ui) = self.ui.get() {
            ui.recorder.tick(&self.capture.borrow());
        }
    }

    fn refresh_recorder(&self) {
        if self.page.get() == Page::Recorder
            && let Some(ui) = self.ui.get()
        {
            ui.recorder.rebuild(self);
        }
    }

    /// Drives the recorder as the pointer would, since tests must not take it over:
    /// "record", "pause", "stop", "kind:audio", "mode:area", "drag:x1,y1,x2,y2",
    /// "confirm" or "show".
    #[cfg(feature = "test-hooks")]
    fn test_capture(&self, command: &str) {
        match command.split_once(':').unwrap_or((command, "")) {
            ("record", _) => self.record_pressed(),
            ("pause", _) => self.pause_capture(),
            ("stop", _) => self.stop_capture(),
            ("show", _) => self.show(Page::Recorder),
            ("kind", which) => self.set_capture_kind(if which == "audio" { Kind::Audio } else { Kind::Screen }),
            ("mode", which) => self.set_capture_area_mode(which == "area"),
            ("drag", corners) => {
                let c: Vec<f64> = corners.split(',').filter_map(|n| n.parse().ok()).collect();
                if let (Some(picker), [x1, y1, x2, y2]) = (self.picker.borrow().as_ref(), &c[..]) {
                    picker.test_drag(NSPoint::new(*x1, *y1), NSPoint::new(*x2, *y2));
                }
            }
            ("confirm", _) => {
                if let Some(picker) = self.picker.borrow().as_ref() {
                    picker.test_confirm();
                }
            }
            _ => eprintln!("unknown recorder command {command}"),
        }
        let capture = self.capture.borrow();
        let loudest = capture.levels().into_iter().fold(0.0_f32, f32::max);
        eprintln!(
            "recorder {command}: {:?}, {}, notice {:?}, loudest {loudest:.2}",
            capture.phase(),
            format_elapsed(capture.elapsed()),
            capture.notice()
        );
    }

    // Shortcuts

    fn register_hotkeys(&self) {
        let settings = self.settings();
        let wanted: [(u32, Shortcut, Option<Hotkey>); 2] = [
            (SHOW_CLIPBOARD_HOTKEY, Shortcut::Clipboard, settings.clipboard_hotkey),
            (SHOW_NOTES_HOTKEY, Shortcut::Notes, settings.notes_hotkey),
        ];
        self.hotkeys.unregister_all();
        let mut taken = Vec::new();
        for (id, which, hotkey) in wanted {
            if let Some(hotkey) = hotkey
                && !self.hotkeys.register(id, &hotkey)
            {
                taken.push(which);
            }
        }
        *self.taken.borrow_mut() = taken;
    }

    pub fn shortcut_taken(&self, which: Shortcut) -> bool {
        self.taken.borrow().contains(&which)
    }

    pub fn hotkey(&self, id: u32) {
        let page = if id == SHOW_CLIPBOARD_HOTKEY { Page::Clipboard } else { Page::Notes };
        // The same shortcut closes the panel; another tab's shortcut switches to it.
        let open = self.ui.get().is_some_and(|ui| ui.window.visible());
        if open && self.page.get() == page {
            self.hide();
        } else {
            self.show(page);
        }
    }

    pub fn recording(&self) -> Option<Shortcut> {
        self.recording.get()
    }

    pub fn start_recording(&self, which: Shortcut) {
        // Otherwise pressing the current shortcut would trigger it instead.
        self.hotkeys.unregister_all();
        self.recording.set(Some(which));
        self.refresh_settings();
    }

    fn stop_recording(&self) {
        if self.recording.take().is_some() {
            self.register_hotkeys();
            self.refresh_settings();
        }
    }

    fn record_key(&self, which: Shortcut, event: &NSEvent) {
        let flags = event.modifierFlags();
        let code = u32::from(event.keyCode());
        // Escape keeps the old shortcut; Delete removes it.
        let new = match code {
            53 => return self.stop_recording(),
            51 if !flags.intersects(
                NSEventModifierFlags::Command | NSEventModifierFlags::Control | NSEventModifierFlags::Option,
            ) =>
            {
                None
            }
            _ => {
                let Some(key) = super::hotkeys::key_name(event) else { return };
                let hotkey = Hotkey {
                    control: flags.contains(NSEventModifierFlags::Control),
                    option: flags.contains(NSEventModifierFlags::Option),
                    shift: flags.contains(NSEventModifierFlags::Shift),
                    command: flags.contains(NSEventModifierFlags::Command),
                    code,
                    key,
                };
                if !hotkey.is_usable() {
                    return system::beep();
                }
                Some(hotkey)
            }
        };
        self.recording.set(None);
        self.change_settings(|s| match which {
            Shortcut::Clipboard => s.clipboard_hotkey = new,
            Shortcut::Notes => s.notes_hotkey = new,
        });
        // Also when nothing changed, because recording released them.
        self.register_hotkeys();
        self.refresh_settings();
    }

    // The panel

    fn install_status_item(&self) {
        let Some(button) = self.status.button(mtm()) else { return };
        // SAFETY: the delegate handles this action and outlives the status item.
        unsafe {
            button.setTarget(Some(&self.delegate));
            button.setAction(Some(sel!(blankrStatusClicked:)));
        }
        button.sendActionOn(NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown);
        self.update_status_icon();
    }

    fn update_status_icon(&self) {
        let Some(button) = self.status.button(mtm()) else { return };
        if self.show_capture_in_menu_bar(&button) {
            return;
        }
        let settings = self.settings();
        let paused = settings.clipboard_enabled && settings.paused;
        self.status.setLength(NSSquareStatusItemLength);
        button.setTitle(&ns(""));
        button.setImagePosition(NSCellImagePosition::ImageOnly);
        button.setContentTintColor(None);
        button.setImage(Some(&menu_bar_icon()));
        button.setAppearsDisabled(paused);
        let name = product().name;
        let help = match (self.tool_on(Id::KeepAwake), paused) {
            (true, true) => format!("{name} \u{2014} Keep Awake on, clipboard recording paused"),
            (true, false) => format!("{name} \u{2014} Keep Awake is on"),
            (false, true) => format!("{name} \u{2014} clipboard recording paused"),
            (false, false) => format!("{name} quick notes, clipboard and utilities"),
        };
        button.setToolTip(Some(&ns(&help)));
        button.setAccessibilityLabel(Some(&ns(name)));
    }

    /// While recording, the menu bar shows a red dot and the time instead of the icon.
    fn show_capture_in_menu_bar(&self, button: &NSStatusBarButton) -> bool {
        let capture = self.capture.borrow();
        let phase = capture.phase();
        if phase == Phase::Ready {
            return false;
        }
        let paused = phase == Phase::Paused;
        let sound = capture.kind() == Kind::Audio;
        let name = match (paused, sound) {
            (true, _) => "pause.circle.fill",
            (false, true) => "mic.circle.fill",
            (false, false) => "record.circle.fill",
        };
        // SAFETY: AppKit's weight constant.
        let weight = unsafe { NSFontWeightMedium };
        let time = format_elapsed(capture.elapsed());
        self.status.setLength(NSVariableStatusItemLength);
        // A red dot, or white pause bars on orange.
        let (white, red, orange) = (NSColor::whiteColor(), NSColor::systemRedColor(), NSColor::systemOrangeColor());
        let colors: &[&NSColor] = if paused { &[&white, &orange] } else { &[&red] };
        button.setContentTintColor(None);
        button.setImage(colored_symbol(name, 15.0, weight, colors).as_deref());
        button.setImagePosition(NSCellImagePosition::ImageLeading);
        // Digits of one width, so the menu bar doesn't shift every second.
        button.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(12.0, weight)));
        button.setTitle(&ns(&format!(" {time}")));
        button.setAppearsDisabled(false);
        let state = match (paused, sound) {
            (true, _) => "recording paused",
            (false, true) => "recording audio",
            (false, false) => "recording the screen",
        };
        button.setToolTip(Some(&ns(&format!("{} \u{2014} {state}", product().name))));
        button.setAccessibilityLabel(Some(&ns(&format!("{}, {state}, {time}", product().name))));
        true
    }

    pub fn status_clicked(&self) {
        let event = NSApplication::sharedApplication(mtm()).currentEvent();
        let secondary = event.is_some_and(|e| {
            e.r#type() == NSEventType::RightMouseDown || e.modifierFlags().contains(NSEventModifierFlags::Control)
        });
        if secondary {
            self.show_status_menu();
            return;
        }
        let open = self.ui.get().is_some_and(|ui| ui.window.visible());
        match self.guard.get().toggle(open, true, dismissal::now()) {
            Toggle::Hide => self.hide(),
            Toggle::Ignore => {}
            Toggle::Show => self.open_from_icon(),
        }
    }

    fn open_from_icon(&self) {
        if self.capture.borrow().busy() {
            self.show(Page::Recorder);
        } else {
            self.show(self.page.get());
        }
    }

    fn show_status_menu(&self) {
        let Some(button) = self.status.button(mtm()) else { return };
        let settings = self.settings();
        let menu = NSMenu::new(mtm());
        let item = |title: &str, action: Sel| -> Retained<NSMenuItem> {
            // SAFETY: the delegate implements every action used here.
            unsafe {
                let item = menu.addItemWithTitle_action_keyEquivalent(&ns(title), Some(action), &ns(""));
                item.setTarget(Some(&self.delegate));
                item
            }
        };
        let capture = self.capture.borrow().phase();
        if matches!(capture, Phase::Starting | Phase::Recording | Phase::Paused) {
            item("Stop Recording", sel!(blankrStopCapture:));
            if capture != Phase::Starting {
                let title = if capture == Phase::Paused { "Resume Recording" } else { "Pause Recording" };
                item(title, sel!(blankrPauseCapture:));
            }
            menu.addItem(&NSMenuItem::separatorItem(mtm()));
        }
        if product().has_editor {
            item(&format!("Open {}", product().name), sel!(blankrOpenEditor:));
        }
        item("New Quick Note", sel!(blankrNewNote:));
        if settings.clipboard_enabled {
            let pause = item("Pause Clipboard Recording", sel!(blankrTogglePause:));
            if settings.paused {
                pause.setState(NSControlStateValueOn);
            }
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm()));
        let awake = item("Keep Awake", sel!(blankrToggleKeepAwake:));
        if self.tool_on(Id::KeepAwake) {
            awake.setState(NSControlStateValueOn);
        }
        item("Start Cleaning Mode", sel!(blankrStartCleaning:));
        menu.addItem(&NSMenuItem::separatorItem(mtm()));
        item("Settings\u{2026}", sel!(blankrShowSettings:));
        menu.addItem(&NSMenuItem::separatorItem(mtm()));
        let quit = item(&quit_title(), sel!(terminate:));
        // SAFETY: the application handles terminate:.
        unsafe { quit.setTarget(Some(&NSApplication::sharedApplication(mtm()))) };
        let below = NSPoint::new(0.0, button.bounds().size.height + 6.0);
        menu.popUpMenuPositioningItem_atLocation_inView(None, below, Some(&button));
    }

    fn ui(&self) -> &Ui {
        if let Some(ui) = self.ui.get() {
            return ui;
        }
        self.ui.get_or_init(|| {
            let (notes, history) = (NotesView::new(), HistoryView::new());
            let (system, recorder) = (SystemView::new(), RecorderView::new());
            let (apps, cleaner) = (AppsView::new(), CleanerView::new());
            let (other, settings) = (OtherView::new(), SettingsView::new());
            let pages: [&NSView; PAGES] = [
                &notes.view,
                &history.view,
                &recorder.view,
                &system.view,
                &apps.view,
                &cleaner.view,
                &other.view,
                &settings.view,
            ];
            let window = PanelWindow::new(&self.delegate, pages);
            window.set_transparency(self.look.get().transparency);
            Ui { window, notes, history, system, recorder, apps, cleaner, other, settings }
        })
    }

    /// Where the status item is on screen.
    fn status_frame(&self) -> objc2_foundation::NSRect {
        self.status.button(mtm()).and_then(|b| b.window()).map_or_else(|| rect(0.0, 0.0, 0.0, 0.0), |w| w.frame())
    }

    pub fn show_named(&self, tab: &str) {
        let page = match tab {
            "notes" => Page::Notes,
            "clipboard" => Page::Clipboard,
            "recorder" => Page::Recorder,
            "system" => Page::System,
            "apps" => Page::Apps,
            "cleaner" => Page::Cleaner,
            "other" => Page::Other,
            "settings" => Page::Settings,
            _ => self.page.get(),
        };
        self.show(page);
    }

    pub fn show(&self, page: Page) {
        // Whoever is in front now is where a pick should go.
        paste::remember();
        paste::cancel();
        let anchor = self.status_frame();
        let ui = self.ui();
        let was_visible = ui.window.visible();
        self.switch_to(page);
        if !was_visible {
            ui.window.place_below(anchor);
        }
        self.guarded(|g| g.shown(dismissal::now()));
        // Opening the panel is when somebody is back from System Settings.
        Accessibility::recheck();
        ui.window.show();
        self.watcher.start(|at| {
            super::with(|app| app.clicked_elsewhere(at));
        });
        self.load_page(page, !was_visible);
        self.update_meter();
    }

    /// A click in another program or on the desktop (clicks on the panel itself are not
    /// reported here), which closes the panel. The panel's own icon toggles it instead.
    fn clicked_elsewhere(&self, at: NSPoint) {
        let own_icon = dismiss::within(at, self.status_frame());
        self.leave_if(Outside::Click { own_icon });
    }

    fn switch_to(&self, page: Page) {
        let previous = self.page.replace(page);
        if page != Page::System {
            self.ui().system.stop();
        }
        if previous != page {
            match previous {
                Page::Apps => self.ui().apps.on_hide(),
                Page::Cleaner => self.ui().cleaner.on_hide(),
                _ => {}
            }
            self.stop_recording();
            if previous == Page::Notes {
                self.flush();
            }
        }
        if let Some(tab) = page.tab() {
            self.change_settings(|s| s.tab = tab);
        }
        self.ui().window.show_page(page);
    }

    /// Fills the page with current data and gives it the keyboard.
    fn load_page(&self, page: Page, reopened: bool) {
        let ui = self.ui();
        match page {
            Page::Notes => ui.notes.reload(&self.notes),
            Page::Clipboard => {
                if reopened {
                    ui.history.reset_search();
                }
                ui.history.refresh(self);
                ui.history.focus();
            }
            Page::Recorder => ui.recorder.rebuild(self),
            Page::System => ui.system.start(),
            Page::Apps => ui.apps.on_show(self),
            Page::Cleaner => ui.cleaner.on_show(self),
            Page::Other => ui.other.rebuild(self),
            Page::Settings => ui.settings.rebuild(self),
        }
    }

    pub fn show_settings(&self) {
        self.show(Page::Settings);
    }

    pub fn toggle_settings(&self) {
        if self.page.get() == Page::Settings {
            self.show(Page::of(self.settings().tab));
        } else {
            self.show(Page::Settings);
        }
    }

    pub fn new_note(&self) {
        self.show(Page::Notes);
        self.ui().notes.create(&self.notes);
    }

    /// Closes the panel on request (Esc, its icon or shortcut, or to step aside).
    pub fn hide(&self) {
        self.close(Closed::Asked);
    }

    /// Takes the panel off the screen. This is all it does: the panel's own timers stop
    /// because nobody can see them, but nothing the user started (recording, clipboard
    /// watching, utilities, hotkeys) is touched.
    fn close(&self, how: Closed) {
        let Some(ui) = self.ui.get() else { return };
        if !ui.window.visible() {
            return;
        }
        self.guarded(|g| g.hidden(dismissal::now(), how));
        self.stop_recording();
        self.watcher.stop();
        // Why a paste failed is old news next time; a missing permission is not.
        if self.paste_problem.borrow().as_ref().is_some_and(|p| *p != PasteProblem::Permission) {
            self.paste_problem.take();
        }
        // Nothing is read while nobody can see it.
        ui.system.stop();
        ui.apps.on_hide();
        ui.cleaner.on_hide();
        ui.notes.flush(&self.notes);
        // Without the fade when a paste is waiting for the keyboard.
        if how == Closed::Pasting {
            ui.window.hide_at_once();
        } else {
            ui.window.hide();
        }
        self.update_meter();
        // A day's backup, taken while nobody is typing.
        let _ = self.notes.back_up_if_due();
        // The list is reloaded next time; no need to keep copies of it in memory.
        ui.history.release();
    }

    /// The panel lost the keyboard (a chooser opened, or the user went elsewhere and the
    /// panel is about to close): what was typed is written out straight away.
    pub fn resigned_key(&self) {
        self.stop_recording();
        self.flush();
    }

    /// Times such as "5 min ago" may be out of date after the panel sat open.
    pub fn became_key(&self) {
        self.refresh_history();
        // Perhaps back from System Settings, where Full Disk Access was switched on.
        if self.page.get() == Page::Cleaner
            && let Some(ui) = self.ui.get()
        {
            ui.cleaner.on_focus();
        }
    }

    // Notes

    pub fn with_notes_view(&self, action: impl FnOnce(&NotesView, &Notes)) {
        if let Some(ui) = self.ui.get() {
            action(&ui.notes, &self.notes);
        }
    }

    pub fn with_settings_view(&self, action: impl FnOnce(&SettingsView)) {
        if let Some(ui) = self.ui.get() {
            action(&ui.settings);
        }
    }

    pub fn with_history_view(&self, action: impl FnOnce(&HistoryView)) {
        if let Some(ui) = self.ui.get() {
            action(&ui.history);
        }
    }

    // Keyboard

    /// Feeds a key to the panel as "code,flags,characters", since a test must not take the
    /// keyboard from whoever is using the computer.
    #[cfg(feature = "test-hooks")]
    fn test_key(&self, key: &str) {
        use objc2_foundation::NSString;
        let mut parts = key.splitn(3, ',');
        let code: u16 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let flags: usize = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let typed = NSString::from_str(parts.next().unwrap_or(""));
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown,
            NSPoint::new(0.0, 0.0),
            NSEventModifierFlags(flags),
            0.0,
            0,
            None,
            &typed,
            &typed,
            false,
            code,
        );
        if let (Some(ui), Some(event)) = (self.ui.get(), event) {
            let handled = self.key_pressed(Some(ui.window.window()), &event);
            eprintln!("test key {key}: handled {handled}");
        }
    }

    /// Returns true when the key was a panel command.
    pub fn key_pressed(&self, window: Option<&NSWindow>, event: &NSEvent) -> bool {
        let Some(ui) = self.ui.get() else { return false };
        if !window.is_some_and(|w| ui.window.is(w)) || self.modal.get() {
            return false;
        }
        if let Some(which) = self.recording.get() {
            self.record_key(which, event);
            return true;
        }
        let flags = event.modifierFlags()
            & (NSEventModifierFlags::Command
                | NSEventModifierFlags::Control
                | NSEventModifierFlags::Option
                | NSEventModifierFlags::Shift);
        let command = flags == NSEventModifierFlags::Command;
        let option = flags == NSEventModifierFlags::Option;
        let code = event.keyCode();
        let typed = event.charactersIgnoringModifiers().map(|s| s.to_string().to_lowercase()).unwrap_or_default();
        let page = self.page.get();

        // Escape
        if code == 53 {
            match page {
                Page::Notes if ui.notes.renaming() => return false,
                Page::Settings => self.toggle_settings(),
                Page::Clipboard if ui.history.has_query() => {
                    ui.history.reset_search();
                    ui.history.refresh(self);
                }
                _ => self.hide(),
            }
            return true;
        }
        if command {
            match typed.as_str() {
                "w" => {
                    self.hide();
                    return true;
                }
                "," => {
                    self.show(Page::Settings);
                    return true;
                }
                "n" => {
                    self.new_note();
                    return true;
                }
                _ => {}
            }
            if let Some(n) = typed.parse::<usize>().ok().filter(|n| (1..=9).contains(n)) {
                match page {
                    Page::Notes => ui.notes.select_nth(&self.notes, n - 1),
                    Page::Clipboard => {
                        if let Some(id) = ui.history.nth(n - 1) {
                            self.choose(id, Choice::Standard);
                        }
                    }
                    Page::Recorder | Page::System | Page::Apps | Page::Cleaner | Page::Other | Page::Settings => {}
                }
                return true;
            }
        }
        if page != Page::Clipboard {
            return false;
        }
        match code {
            125 => ui.history.move_selection(1),
            126 => ui.history.move_selection(-1),
            36 | 76 => {
                if let Some((id, _)) = ui.history.selected() {
                    let choice = if flags == NSEventModifierFlags::Option | NSEventModifierFlags::Shift {
                        Choice::PastePlain
                    } else if option {
                        Choice::Paste
                    } else {
                        Choice::Standard
                    };
                    self.choose(id, choice);
                }
            }
            51 if command || option => {
                if let Some((id, _)) = ui.history.selected() {
                    self.delete_item(id);
                }
            }
            35 if option => {
                if let Some((id, pinned)) = ui.history.selected() {
                    self.toggle_pin(id, pinned);
                }
            }
            _ => {
                let letter = typed.chars().next().filter(|_| command);
                let Some(id) = letter.and_then(|l| ui.history.pinned(l)) else { return false };
                self.choose(id, Choice::Standard);
            }
        }
        true
    }
}
