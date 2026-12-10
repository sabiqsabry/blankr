//! The helper's state and what ties its parts together.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;

use blankr_core::VERSION;
use blankr_core::theme::{Appearance, Look};
use blankr_core::tools::{Id, Note, Tool};
use blankr_recorder::session::{Folders, Kind, Notice, Phase, Session};
use blankr_recorder::{Display, Event, format_elapsed};
use blankr_store::privacy::TextRules;
use blankr_store::{Clipboard, Hotkey, Notes, Settings, Tab, now};
use blankr_ui::win::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use blankr_ui::win::windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use blankr_ui::win::windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
use blankr_ui::win::windows::Win32::UI::Input::KeyboardAndMouse::*;
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::*;
use blankr_ui::win::{
    Debounce, MenuItem, Modifiers, Prefs, WindowSpec, after, alert, beep, create_window, data_directory,
    desktop_directory, every, focused, is_appearance_change, modifiers, observe, popup_menu, quit_loop, show,
    stop_timer, use_look,
};
use blankr_ui::{keys, messages, product, save_look, saved_look};

use super::apps::AppsView;
use super::area::Picker;
use super::cleaner::CleanerView;
use super::clipboard::Monitor;
use super::dismiss;
use super::history::HistoryView;
use super::hotkeys::{self, Problem};
use super::indicator::Indicator;
use super::monitor::MonitorView;
use super::notes::NotesView;
use super::other::OtherView;
use super::paste::{self, PasteProblem};
use super::recorder::{self, RecorderView};
use super::settings::SettingsView;
use super::system;
use super::tools;
use super::tray;
use super::window::PanelWindow;
use crate::dismissal::{self, Closed, Event as Outside, Guard, Toggle};

const HOUSEKEEPING_SECONDS: f64 = 3600.0;
/// Programs often set several formats one after another.
const SETTLE_SECONDS: f64 = 0.1;
const SHOW_CLIPBOARD_HOTKEY: i32 = 1;
const SHOW_NOTES_HOTKEY: i32 = 2;
/// How often the time on screen is brought up to date while recording.
const CAPTURE_TICK: f64 = 0.25;
/// Where the settings keep whether an area is to be chosen.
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

const PAGES: [Page; 8] = [
    Page::Notes,
    Page::Clipboard,
    Page::Recorder,
    Page::System,
    Page::Apps,
    Page::Cleaner,
    Page::Other,
    Page::Settings,
];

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

/// The panel and its pages, built the first time it is opened.
pub struct Ui {
    pub window: PanelWindow,
    pub notes: NotesView,
    pub history: HistoryView,
    pub system: MonitorView,
    pub recorder: RecorderView,
    pub apps: AppsView,
    pub cleaner: CleanerView,
    pub other: OtherView,
    pub settings: SettingsView,
}

impl Ui {
    fn page(&self, page: Page) -> HWND {
        match page {
            Page::Notes => self.notes.view.hwnd,
            Page::Clipboard => self.history.view.hwnd,
            Page::Recorder => self.recorder.page.view.hwnd,
            Page::System => self.system.page.view.hwnd,
            Page::Apps => self.apps.page.view.hwnd,
            Page::Cleaner => self.cleaner.page.view.hwnd,
            Page::Other => self.other.page.view.hwnd,
            Page::Settings => self.settings.page.view.hwnd,
        }
    }

    fn layout(&self) {
        self.window.layout();
        let scale = self.window.scale();
        let (x, y, width, height) = self.window.page_area();
        for page in PAGES {
            blankr_ui::win::move_window(self.page(page), x, y, width, height);
        }
        self.notes.layout(scale);
        self.history.layout(scale);
        self.system.layout(scale);
        self.recorder.page.layout();
        self.apps.layout(scale);
        self.cleaner.layout(scale);
        self.other.page.layout();
        self.settings.page.layout();
    }
}

pub struct App {
    prefs: Prefs,
    /// A hidden window that receives the tray icon's, shortcuts' and system's messages.
    hub: HWND,
    pub notes: Notes,
    pub history: RefCell<Clipboard>,
    settings: RefCell<Settings>,
    rules: RefCell<TextRules>,
    ui: OnceCell<Ui>,
    page: Cell<Page>,
    monitor: Monitor,
    listening: Cell<bool>,
    settle: Debounce,
    /// Where each program that was copied from lives, for its icon and name.
    programs: RefCell<BTreeMap<String, String>>,
    /// Shortcuts that couldn't be registered.
    problems: RefCell<Vec<(Shortcut, Problem)>>,
    recording: Cell<Option<Shortcut>>,
    ignore_next: Cell<bool>,
    /// Why the last pick was copied but not pasted.
    paste_problem: Cell<Option<PasteProblem>>,
    /// A file chooser is open, so the panel's keyboard commands are off.
    modal: Cell<bool>,
    /// When the panel may close by itself: see `dismissal`.
    guard: Cell<Guard>,
    tools: Vec<Box<dyn Tool>>,
    /// Why a utility could not be switched on, until it is tried again.
    tool_notes: RefCell<Vec<(Id, Note)>>,
    capture: RefCell<Session>,
    /// The screen chosen for recording, if not the main one.
    capture_screen: Cell<Option<u64>>,
    picker: RefCell<Option<Picker>>,
    indicator: RefCell<Option<Indicator>>,
    capture_timer: Cell<Option<usize>>,
    /// Moves the level display, only while it can be seen.
    meter_timer: Cell<Option<usize>>,
    /// What the tray icon shows, so it is only told of changes.
    tray_shown: RefCell<(String, tray::Mark, bool)>,
}

fn capture_folders() -> Folders {
    let desktop = desktop_directory().unwrap_or_else(data_directory);
    Folders { work: blankr_recorder::work_folder(&data_directory()), desktop }
}

fn report(what: &str, error: &blankr_store::Error) {
    alert(None, what, &format!("{error}\nNothing was changed or deleted."));
}

/// What the item that ends the program is called.
pub fn quit_title() -> String {
    let product = product();
    if product.has_editor { format!("Quit {} Tray", product.name) } else { format!("Quit {}", product.name) }
}

fn programs_file() -> PathBuf {
    data_directory().join("Panel").join("programs.json")
}

fn create_hub() -> HWND {
    let title = format!("{} tray", product().name);
    create_window(
        WindowSpec {
            class: "Blankr.Hub",
            title: &title,
            // Never shown. A message-only window would miss the system's broadcasts.
            style: WS_OVERLAPPED,
            ex_style: WS_EX_TOOLWINDOW,
            frame: RECT::default(),
            parent: None,
        },
        Box::new(|_, message, wparam, lparam| super::with(|app| app.hub_message(message, wparam, lparam)).flatten()),
    )
}

impl App {
    /// Opens the helper's data. `None` if it can't be.
    pub fn launch() -> Option<App> {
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
        let programs =
            std::fs::read(programs_file()).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default();
        Some(App {
            prefs: Prefs::shared(),
            hub: create_hub(),
            notes,
            history: RefCell::new(history),
            rules: RefCell::new(TextRules::new(&settings)),
            settings: RefCell::new(settings),
            ui: OnceCell::new(),
            page: Cell::new(page),
            monitor: Monitor::default(),
            listening: Cell::new(false),
            settle: Debounce::default(),
            programs: RefCell::new(programs),
            problems: RefCell::default(),
            recording: Cell::new(None),
            ignore_next: Cell::new(false),
            paste_problem: Cell::new(None),
            modal: Cell::new(false),
            guard: Cell::new(Guard::new()),
            tools: tools::all(),
            tool_notes: RefCell::default(),
            capture: RefCell::default(),
            capture_screen: Cell::new(None),
            picker: RefCell::default(),
            indicator: RefCell::default(),
            capture_timer: Cell::new(None),
            meter_timer: Cell::new(None),
            tray_shown: RefCell::new((String::new(), tray::Mark::App, false)),
        })
    }

    pub fn start(&self, show: Option<String>) {
        self.prefs.set_string(keys::PANEL_VERSION, VERSION);
        use_look(self.look());
        tray::add(self.hub, self.tray_tip(), self.tray_mark(), 10);
        paste::follow_foreground();
        // SAFETY: asking to hear when the screen locks, for this window.
        unsafe {
            let _ = WTSRegisterSessionNotification(self.hub, NOTIFY_FOR_THIS_SESSION);
        }
        self.register_hotkeys();
        self.update_listening();
        self.housekeeping();
        // Anything an earlier run was still recording when it died.
        blankr_recorder::recover_later(&capture_folders(), recorder::listener(self.hub));
        every(HOUSEKEEPING_SECONDS, || {
            super::with(App::housekeeping);
        });
        observe(messages::SHOW_PANEL, |tab| {
            super::with(|app| app.show_named(&tab));
        });
        observe(messages::LOOK_FROM_EDITOR, |message| {
            super::with(|app| {
                if let Some(look) = Look::parse(&message) {
                    app.show_look(look);
                    app.reload_colors();
                }
            });
        });
        observe(messages::QUIT_PANEL, |reason| {
            super::with(|app| {
                if reason == "disabled" {
                    let _ = system::set_open_at_login(false);
                }
                app.quit();
            });
        });
        #[cfg(feature = "test-hooks")]
        {
            // "key,modifiers": a virtual key code and 1 Ctrl, 2 Shift, 4 Alt.
            observe("testKey", |value| {
                let mut parts = value.splitn(2, ',').map(|p| p.parse::<u32>().unwrap_or(0));
                let (key, held) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
                let held = Modifiers { control: held & 1 != 0, shift: held & 2 != 0, alt: held & 4 != 0, win: false };
                super::with(|app| app.key_pressed(key, held));
            });
            observe("testTool", |value| {
                super::with(|app| match value.as_str() {
                    "awake" => app.set_tool(Id::KeepAwake, !app.tool_on(Id::KeepAwake)),
                    "cleaning" => app.set_tool(Id::Cleaning, !app.tool_on(Id::Cleaning)),
                    "record" => app.change_settings(|s| s.clipboard_enabled = !s.clipboard_enabled),
                    _ => {}
                });
            });
            observe("testCapture", |command| {
                super::with(|app| app.test_capture(&command));
            });
            observe("testExitKeys", |held| tools::cleaning::test_exit_keys(held == "1"));
            observe("testGlass", |value| {
                super::with(|app| {
                    app.choose_transparency(value.parse().unwrap_or(0));
                    app.refresh_settings();
                });
            });
            observe("testTheme", |value| {
                super::with(|app| app.choose_appearance(Appearance::from_key(&value)));
            });
        }
        if let Some(tab) = show {
            // After the message loop has started, so the panel can take the keyboard.
            after(0.1, move || {
                super::with(|app| app.show_named(&tab));
            });
        }
    }

    // System messages

    fn hub_message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        const WTS_SESSION_LOCK: usize = 7;
        const WTS_SESSION_UNLOCK: usize = 8;
        // Signing out of the session, or switching to another user.
        const WTS_CONSOLE_DISCONNECT: usize = 2;
        const WTS_REMOTE_DISCONNECT: usize = 4;
        match message {
            tray::MESSAGE => {
                match (lparam.0 & 0xFFFF) as u32 {
                    tray::SELECT | tray::KEY_SELECT => self.tray_clicked(),
                    WM_CONTEXTMENU => {
                        let at = tray::event_point(wparam.0);
                        after(0.0, move || {
                            super::with(|app| app.tray_menu(at));
                        });
                    }
                    _ => {}
                }
                Some(LRESULT(0))
            }
            recorder::MESSAGE => {
                for event in recorder::take_events() {
                    self.capture_event(event);
                }
                Some(LRESULT(0))
            }
            WM_ENTERIDLE => {
                recorder::menu_opened(wparam, lparam);
                None
            }
            WM_HOTKEY => {
                self.hotkey(wparam.0 as i32);
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                self.settle.schedule(SETTLE_SECONDS, || {
                    super::with(App::copied);
                });
                Some(LRESULT(0))
            }
            WM_WTSSESSION_CHANGE => {
                if matches!(wparam.0, WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT) {
                    tools::cleaning::finish();
                    tools::keep_awake::session_locked(true);
                    self.interrupt_capture(wparam.0 != WTS_SESSION_LOCK);
                    // Nobody is looking.
                    if let Some(ui) = self.ui.get() {
                        ui.system.stop();
                    }
                } else if wparam.0 == WTS_SESSION_UNLOCK {
                    tools::keep_awake::session_locked(false);
                    if self.page.get() == Page::System
                        && let Some(ui) = self.ui.get()
                        && ui.window.visible()
                    {
                        ui.system.start();
                    }
                }
                Some(LRESULT(0))
            }
            // A mouse button, heard of only while the panel is open.
            WM_INPUT => {
                if dismiss::clicked_elsewhere(lparam, tray::position(self.hub)) {
                    after(0.0, || {
                        super::with(|app| app.leave_if(Outside::Click { own_icon: false }));
                    });
                }
                // Windows tidies up after this message.
                None
            }
            WM_POWERBROADCAST => {
                if wparam.0 == PBT_APMSUSPEND as usize {
                    tools::cleaning::finish();
                    self.interrupt_capture(true);
                    self.flush();
                }
                Some(LRESULT(1))
            }
            WM_DISPLAYCHANGE => {
                after(0.0, || {
                    tools::cleaning::screens_changed();
                    super::with(|app| {
                        // The screen under an area picker may have changed.
                        drop(app.picker.take());
                        app.rescaled();
                    });
                });
                None
            }
            // Asked to close, as by an installer.
            WM_CLOSE => {
                self.quit();
                Some(LRESULT(0))
            }
            WM_QUERYENDSESSION => {
                tools::cleaning::finish();
                self.flush();
                Some(LRESULT(1))
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    self.will_quit();
                }
                Some(LRESULT(0))
            }
            _ if is_appearance_change(message, wparam, lparam) => {
                after(0.0, || {
                    super::with(App::apply_appearance);
                });
                None
            }
            other if other == tray::taskbar_created() => {
                tray::add(self.hub, self.tray_tip(), self.tray_mark(), 3);
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    /// The chosen theme and glass, shared with the editor.
    pub fn look(&self) -> Look {
        saved_look(&self.prefs)
    }

    /// Saves a choice and shows it at once, here and in the editor.
    fn change_look(&self, look: Look) {
        save_look(&self.prefs, look);
        self.show_look(look);
        if product().has_editor {
            blankr_ui::win::post("editor", messages::LOOK_FROM_PANEL, &look.message());
        }
    }

    /// Changes only the glass, while the slider moves: the settings page stays put.
    pub fn choose_transparency(&self, percent: u8) {
        self.change_look(Look { transparency: percent.min(100), ..self.look() });
    }

    pub fn choose_appearance(&self, appearance: Appearance) {
        self.change_look(Look { appearance, ..self.look() });
        self.reload_colors();
    }

    /// Puts a theme and glass setting on the panel.
    fn show_look(&self, look: Look) {
        let theme_changed = use_look(look);
        let Some(ui) = self.ui.get() else { return };
        ui.window.theme_changed();
        ui.apps.refresh_appearance(ui.window.scale());
        ui.cleaner.refresh_appearance(ui.window.scale());
        if theme_changed {
            ui.notes.apply_colors();
            ui.history.apply_colors();
        }
    }

    /// Rebuilds the page in view, for new colors and so that settings can say what
    /// Windows allows.
    fn reload_colors(&self) {
        if self.ui.get().is_some_and(|ui| ui.window.visible()) {
            self.load_page(self.page.get(), false);
        }
    }

    /// Follows the system's light or dark choice and its transparency setting.
    fn apply_appearance(&self) {
        self.show_look(self.look());
        self.reload_colors();
        // The taskbar may have turned light or dark too.
        self.update_tray();
    }

    fn housekeeping(&self) {
        let settings = self.settings();
        if let Err(e) = self.history.borrow().trim(&settings, now()) {
            eprintln!("{}: trimming history failed: {e}", product().name);
        }
        if let Err(e) = self.notes.back_up_if_due() {
            eprintln!("{}: backing up notes failed: {e}", product().name);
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
        drop(self.picker.take());
        drop(self.indicator.take());
        self.hide();
        self.capture.borrow_mut().finish_before_quitting();
        self.flush();
        if self.settings().clear_on_quit
            && let Err(e) = self.history.borrow().clear(false)
        {
            eprintln!("{}: clearing history failed: {e}", product().name);
        }
        tray::remove(self.hub);
    }

    pub fn quit(&self) {
        quit_loop();
    }

    /// Stops running in the tray altogether, until the editor switches it on again.
    pub fn disable_background(&self) {
        self.flush();
        self.prefs.set_bool(keys::RUN_IN_BACKGROUND, false);
        let _ = system::set_open_at_login(false);
        blankr_ui::win::post("editor", messages::BACKGROUND_CHANGED, "");
        self.quit();
    }

    fn open_editor(&self) {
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
            eprintln!("{}: saving settings failed: {e}", product().name);
        }
        *self.rules.borrow_mut() = TextRules::new(&after_change);
        *self.settings.borrow_mut() = after_change.clone();
        if (&before.clipboard_hotkey, &before.notes_hotkey)
            != (&after_change.clipboard_hotkey, &after_change.notes_hotkey)
        {
            self.register_hotkeys();
        }
        if (before.clipboard_enabled, before.paused) != (after_change.clipboard_enabled, after_change.paused) {
            self.update_listening();
        }
        if (before.max_items, before.keep_days) != (after_change.max_items, after_change.keep_days) {
            let _ = self.history.borrow().trim(&after_change, now());
        }
        self.update_tray();
        self.refresh_history();
    }

    fn toggle_pause(&self) {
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
            ui.settings.rebuild(self, ui.window.scale());
        }
    }

    /// Runs `change` on the dismissal rules.
    fn guarded<R>(&self, change: impl FnOnce(&mut Guard) -> R) -> R {
        let mut guard = self.guard.get();
        let result = change(&mut guard);
        self.guard.set(guard);
        result
    }

    /// Another window came to the front (or a click landed elsewhere): the panel closes
    /// unless it is this program's own window.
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

    /// A file chooser or alert of the panel's is open (or has closed): the panel does
    /// not close because the active window changes meanwhile.
    pub fn set_modal(&self, modal: bool) {
        self.modal.set(modal);
        self.guarded(|g| if modal { g.modal_began() } else { g.modal_ended(dismissal::now()) });
        if !modal && let Some(ui) = self.ui.get() {
            ui.window.take_keyboard();
        }
    }

    /// The panel's window, once it exists.
    pub fn panel(&self) -> Option<HWND> {
        self.ui.get().map(|ui| ui.window.hwnd)
    }

    // Programs

    pub fn program_path(&self, id: &str) -> Option<String> {
        self.programs.borrow().get(id).cloned()
    }

    pub fn remember_program(&self, id: &str, path: &str) {
        if self.program_path(id).as_deref() == Some(path) {
            return;
        }
        self.programs.borrow_mut().insert(id.to_owned(), path.to_owned());
        let saved = serde_json::to_vec(&*self.programs.borrow())
            .map_err(std::io::Error::other)
            .and_then(|data| std::fs::write(programs_file(), data));
        if let Err(e) = saved {
            eprintln!("{}: saving the program list failed: {e}", product().name);
        }
    }

    // Clipboard

    fn update_listening(&self) {
        let settings = self.settings();
        let wanted = settings.clipboard_enabled && !settings.paused;
        if wanted == self.listening.get() {
            return;
        }
        // SAFETY: listening for the hidden window of this thread.
        unsafe {
            if wanted {
                // Whatever is on the clipboard already was copied before recording began.
                self.monitor.skip_current();
                self.listening.set(AddClipboardFormatListener(self.hub).is_ok());
            } else {
                let _ = RemoveClipboardFormatListener(self.hub);
                self.listening.set(false);
                self.settle.cancel();
            }
        }
    }

    fn copied(&self) {
        if !self.listening.get() || !self.monitor.changed() {
            return;
        }
        if self.ignore_next.replace(false) {
            self.refresh_settings();
            return;
        }
        let settings = self.settings();
        let Some(copy) = self.monitor.read(self.hub, &settings) else { return };
        if self.rules.borrow().check(&copy.clip.text).is_some() {
            return;
        }
        if let (Some(id), Some(path)) = (&copy.clip.app_id, &copy.program) {
            self.remember_program(id, path);
        }
        let added = {
            let mut history = self.history.borrow_mut();
            let added = history.add(&copy.clip, now());
            if matches!(added, Ok(Some(_))) {
                let _ = history.trim(&settings, now());
            }
            added
        };
        match added {
            Ok(Some(_)) => self.show_new_copy(),
            Ok(None) => {}
            Err(e) => eprintln!("{}: recording a copy failed: {e}", product().name),
        }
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
        if !self.monitor.write(self.hub, &contents, choice == Choice::PastePlain) {
            // Another program is holding the clipboard.
            return beep();
        }
        let _ = self.history.borrow().touch(id, now());
        self.paste_problem.set(None);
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
        match paste::target() {
            Ok(target) => {
                // The order matters: only the program in front may hand the front on.
                paste::bring_forward(target);
                self.close(Closed::Pasting);
                paste::send(target, |problem| {
                    super::with(|app| {
                        app.show(Page::Clipboard);
                        app.show_paste_problem(problem);
                    });
                });
            }
            // Said while the panel is still there to say it.
            Err(problem) => self.show_paste_problem(problem),
        }
    }

    fn show_paste_problem(&self, problem: PasteProblem) {
        beep();
        self.paste_problem.set(Some(problem));
        self.refresh_history();
        // A few words where the count is, too, when Windows is what refused.
        if let PasteProblem::Blocked(blocked) = problem
            && let Some(ui) = self.ui.get()
        {
            ui.history.say(blocked.short());
        }
    }

    /// Why the last pick was only copied, if the Clipboard tab should still say so.
    pub fn paste_problem(&self) -> Option<PasteProblem> {
        self.paste_problem.get()
    }

    pub fn delete_item(&self, id: i64) {
        if let Err(e) = self.history.borrow().delete(id) {
            eprintln!("{}: deleting failed: {e}", product().name);
        }
        self.refresh_history();
    }

    pub fn toggle_pin(&self, id: i64, pinned: bool) {
        if let Ok(false) = self.history.borrow().set_pinned(id, !pinned) {
            // Every shortcut letter is in use.
            beep();
        }
        self.refresh_history();
    }

    pub fn clear_history(&self, everything: bool) {
        if let Err(e) = self.history.borrow().clear(everything) {
            eprintln!("{}: clearing history failed: {e}", product().name);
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
        self.update_tray();
        if self.page.get() == Page::Other
            && let Some(ui) = self.ui.get()
        {
            ui.other.rebuild(self, ui.window.scale());
        }
    }

    // Recorder

    /// What the Record button records.
    fn capture_kind(&self) -> Kind {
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
    fn capture_display<'a>(&self, displays: &'a [Display]) -> Option<&'a Display> {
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
            return self.begin_audio();
        }
        let displays = blankr_recorder::displays();
        let Some(display) = self.capture_display(&displays).cloned() else { return };
        if self.capture_area_mode() {
            self.choose_area(display);
        } else {
            self.begin_capture(&display, None);
        }
    }

    fn choose_area(&self, display: Display) {
        // The panel steps aside while the area is chosen.
        self.hide();
        let chosen = display.clone();
        let picker = Picker::open(&display, move |area| {
            super::with(|app| {
                drop(app.picker.take());
                match area {
                    Some(area) => app.begin_capture(&chosen, Some(area)),
                    None => app.show(Page::Recorder),
                }
            });
        });
        *self.picker.borrow_mut() = picker;
    }

    fn begin_capture(&self, display: &Display, area: Option<blankr_recorder::Area>) {
        // Out of the way of what is being recorded, and out of the video from the start.
        self.hide();
        recorder::hide_from_capture(true);
        let events = recorder::listener(self.hub);
        self.capture.borrow_mut().start(product().name, &capture_folders(), display, area, events);
        if self.capture.borrow().busy() {
            let indicator = Indicator::open(display, true);
            drop(self.indicator.replace(indicator));
        } else {
            self.show(Page::Recorder);
        }
        self.capture_changed();
    }

    /// Records sound. The panel stays where it is.
    fn begin_audio(&self) {
        let events = recorder::listener(self.hub);
        self.capture.borrow_mut().start_audio(product().name, &capture_folders(), events);
        if self.capture.borrow().busy() {
            let displays = blankr_recorder::displays();
            let main = displays.iter().find(|d| d.main);
            drop(self.indicator.replace(main.and_then(|d| Indicator::open(d, false))));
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

    /// The screen is being locked, the computer is going to sleep or it is changing
    /// hands: save what there is. Behind a lock alone, sound carries on.
    fn interrupt_capture(&self, sound_too: bool) {
        drop(self.picker.take());
        let capture = self.capture.borrow();
        let stop = capture.busy() && (sound_too || capture.kind() == Kind::Screen);
        drop(capture);
        if stop {
            self.stop_capture();
        }
    }

    fn capture_event(&self, event: Event) {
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

    /// Opens the folder with the saved file selected.
    pub fn reveal_capture(&self) {
        let saved = match self.capture.borrow().notice() {
            Some(Notice::Saved(saved) | Notice::Recovered(saved) | Notice::CutShort(saved, _)) => saved.clone(),
            _ => return,
        };
        system::reveal(&saved);
    }

    /// The recording started, paused, resumed or ended.
    fn capture_changed(&self) {
        let phase = self.capture.borrow().phase();
        let running = matches!(phase, Phase::Starting | Phase::Recording | Phase::Paused);
        match (running, self.capture_timer.get()) {
            (true, None) => self.capture_timer.set(Some(every(CAPTURE_TICK, || {
                super::with(App::capture_tick);
            }))),
            (false, Some(timer)) => {
                stop_timer(timer);
                self.capture_timer.set(None);
            }
            _ => {}
        }
        if !running {
            drop(self.indicator.take());
        }
        if phase == Phase::Ready {
            recorder::hide_from_capture(false);
        }
        self.capture_tick();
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
        match (wanted, self.meter_timer.get()) {
            (true, None) => self.meter_timer.set(Some(every(METER_TICK, || {
                super::with(|app| {
                    if let Some(ui) = app.ui.get() {
                        let levels = app.capture.borrow().levels();
                        ui.recorder.meter(levels);
                    }
                });
            }))),
            (false, Some(timer)) => {
                stop_timer(timer);
                self.meter_timer.set(None);
            }
            _ => {}
        }
    }

    fn capture_tick(&self) {
        self.update_tray();
        let (phase, elapsed) = {
            let capture = self.capture.borrow();
            (capture.phase(), capture.elapsed())
        };
        if let Some(indicator) = self.indicator.borrow().as_ref() {
            indicator.update(phase == Phase::Paused, elapsed);
        }
        if let Some(ui) = self.ui.get() {
            ui.recorder.tick(elapsed);
        }
    }

    fn refresh_recorder(&self) {
        if self.page.get() != Page::Recorder {
            return;
        }
        let Some(ui) = self.ui.get() else { return };
        let displays = blankr_recorder::displays();
        let chosen = self.capture_display(&displays).map(|d| d.id);
        let chosen = displays.iter().position(|d| Some(d.id) == chosen).unwrap_or(0);
        let panel_left_out = self.indicator.borrow().is_some();
        let state = {
            let capture = self.capture.borrow();
            let kind = if capture.phase() == Phase::Ready { self.capture_kind() } else { capture.kind() };
            recorder::State {
                kind,
                levels: capture.levels(),
                phase: capture.phase(),
                elapsed: capture.elapsed(),
                picture: capture.picture(),
                notice: capture.notice().cloned(),
                area_mode: self.capture_area_mode(),
                displays,
                chosen,
                panel_left_out,
            }
        };
        ui.recorder.rebuild(&state, ui.window.scale());
    }

    /// Drives the recorder as the pointer would: "record", "pause", "stop", "kind:audio",
    /// "kind:screen", "mode:area", "mode:whole", "drag:x1,y1,x2,y2" (screen pixels),
    /// "confirm" or "show". "visible" lets screenshots show the panel's windows again.
    #[cfg(feature = "test-hooks")]
    fn test_capture(&self, command: &str) {
        match command.split_once(':').unwrap_or((command, "")) {
            ("record", _) => self.record_pressed(),
            ("show", _) => self.show(Page::Recorder),
            ("visible", _) => recorder::hide_from_capture(false),
            ("pause", _) => self.pause_capture(),
            ("stop", _) => self.stop_capture(),
            ("kind", which) => self.set_capture_kind(if which == "audio" { Kind::Audio } else { Kind::Screen }),
            ("mode", which) => self.set_capture_area_mode(which == "area"),
            ("drag", corners) => {
                let c: Vec<i32> = corners.split(',').filter_map(|n| n.parse().ok()).collect();
                if let (Some(picker), [x1, y1, x2, y2]) = (self.picker.borrow().as_ref(), &c[..]) {
                    picker.test_drag((*x1, *y1), (*x2, *y2));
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

    fn unregister_hotkeys(&self) {
        hotkeys::unregister(self.hub, SHOW_CLIPBOARD_HOTKEY);
        hotkeys::unregister(self.hub, SHOW_NOTES_HOTKEY);
    }

    fn register_hotkeys(&self) {
        let settings = self.settings();
        let wanted: [(i32, Shortcut, Option<Hotkey>); 2] = [
            (SHOW_CLIPBOARD_HOTKEY, Shortcut::Clipboard, settings.clipboard_hotkey),
            (SHOW_NOTES_HOTKEY, Shortcut::Notes, settings.notes_hotkey),
        ];
        self.unregister_hotkeys();
        let mut problems = Vec::new();
        for (id, which, hotkey) in wanted {
            if let Some(hotkey) = hotkey
                && let Err(problem) = hotkeys::register(self.hub, id, &hotkey)
            {
                problems.push((which, problem));
            }
        }
        *self.problems.borrow_mut() = problems;
    }

    pub fn shortcut_problem(&self, which: Shortcut) -> Option<Problem> {
        self.problems.borrow().iter().find(|(s, _)| *s == which).map(|(_, p)| *p)
    }

    fn hotkey(&self, id: i32) {
        let page = if id == SHOW_CLIPBOARD_HOTKEY { Page::Clipboard } else { Page::Notes };
        // The same shortcut closes the panel; another tab's shortcut switches to it.
        if self.ui.get().is_some_and(|ui| ui.window.visible()) && self.page.get() == page {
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
        self.unregister_hotkeys();
        self.recording.set(Some(which));
        self.refresh_settings();
        if let Some(ui) = self.ui.get() {
            blankr_ui::win::focus(ui.window.hwnd);
        }
    }

    fn stop_recording(&self) {
        if self.recording.take().is_some() {
            self.register_hotkeys();
            self.refresh_settings();
        }
    }

    fn record_key(&self, which: Shortcut, key: u32, held: Modifiers) {
        // Escape keeps the old shortcut; Delete removes it.
        let new = if key == u32::from(VK_ESCAPE.0) {
            return self.stop_recording();
        } else if key == u32::from(VK_DELETE.0) && !(held.control || held.alt || held.win) {
            None
        } else {
            let Some(hotkey) = hotkeys::recorded(key, held) else { return };
            if !hotkey.is_usable() {
                return beep();
            }
            Some(hotkey)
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

    // The tray

    fn tray_mark(&self) -> tray::Mark {
        match self.capture.borrow().phase() {
            Phase::Ready => tray::Mark::App,
            Phase::Paused => tray::Mark::Paused,
            _ => tray::Mark::Recording,
        }
    }

    fn update_tray(&self) {
        // The mark's colour follows the taskbar's light or dark setting, read each time.
        let now = (self.tray_tip(), self.tray_mark(), tray::taskbar_light());
        if *self.tray_shown.borrow() != now {
            tray::update(self.hub, &now.0, now.1);
            *self.tray_shown.borrow_mut() = now;
        }
    }

    fn tray_tip(&self) -> String {
        {
            let capture = self.capture.borrow();
            let name = product().name;
            let time = format_elapsed(capture.elapsed());
            match capture.phase() {
                Phase::Ready => {}
                Phase::Paused => return format!("{name} \u{2014} recording paused at {time}"),
                Phase::Saving => return format!("{name} \u{2014} saving the recording"),
                _ if capture.kind() == Kind::Audio => return format!("{name} \u{2014} recording audio, {time}"),
                _ => return format!("{name} \u{2014} recording the screen, {time}"),
            }
        }
        let settings = self.settings();
        let paused = settings.clipboard_enabled && settings.paused;
        let name = product().name;
        match (self.tool_on(Id::KeepAwake), paused) {
            (true, true) => format!("{name} \u{2014} Keep Awake on, clipboard recording paused"),
            (true, false) => format!("{name} \u{2014} Keep Awake is on"),
            (false, true) => format!("{name} \u{2014} clipboard recording paused"),
            (false, false) => format!("{name} \u{2014} quick notes, clipboard and utilities"),
        }
    }

    /// A click on the tray icon. Clicking it while the panel is open first takes the
    /// foreground from the panel, which closes it; this click must then not open it
    /// again, so a press just after the panel closed that way is ignored.
    fn tray_clicked(&self) {
        let open = self.ui.get().is_some_and(|ui| ui.window.visible());
        match self.guard.get().toggle(open, true, dismissal::now()) {
            Toggle::Hide => self.hide(),
            Toggle::Ignore => {}
            Toggle::Show => {
                if self.capture.borrow().busy() {
                    self.show(Page::Recorder);
                } else {
                    self.show(self.page.get());
                }
            }
        }
    }

    fn tray_menu(&self, at: POINT) {
        let settings = self.settings();
        let check = |id, title, checked| MenuItem::Command { id, title, checked, enabled: true };
        let (open, quit) = (format!("Open {}", product().name), quit_title());
        let mut items = Vec::new();
        let phase = self.capture.borrow().phase();
        if matches!(phase, Phase::Starting | Phase::Recording | Phase::Paused) {
            items.push(MenuItem::new(8, "Stop Recording"));
            if phase != Phase::Starting {
                let title = if phase == Phase::Paused { "Resume Recording" } else { "Pause Recording" };
                items.push(MenuItem::new(9, title));
            }
            items.push(MenuItem::Separator);
        }
        if product().has_editor {
            items.push(MenuItem::new(1, &open));
        }
        items.push(MenuItem::new(2, "New Quick Note"));
        if settings.clipboard_enabled {
            items.push(check(3, "Pause Clipboard Recording", settings.paused));
        }
        items.extend([
            MenuItem::Separator,
            check(4, "Keep Awake", self.tool_on(Id::KeepAwake)),
            MenuItem::new(5, "Start Cleaning Mode"),
            MenuItem::Separator,
            MenuItem::new(6, "Settings\u{2026}"),
            MenuItem::Separator,
            MenuItem::new(7, &quit),
        ]);
        match popup_menu(self.hub, at, &items) {
            Some(1) => self.open_editor(),
            Some(2) => self.new_note(),
            Some(3) => self.toggle_pause(),
            Some(4) => self.set_tool(Id::KeepAwake, !self.tool_on(Id::KeepAwake)),
            // After the menu has closed.
            Some(5) => {
                after(0.2, || {
                    super::with(|app| {
                        app.set_tool(Id::Cleaning, true);
                        // A reason it couldn't start is shown on the Other tab.
                        if app.tool_note(Id::Cleaning).is_some() {
                            app.show_named("other");
                        }
                    });
                });
            }
            Some(6) => self.show(Page::Settings),
            Some(7) => self.quit(),
            Some(8) => self.stop_capture(),
            Some(9) => self.pause_capture(),
            _ => {}
        }
    }

    // The panel

    fn ui(&self) -> &Ui {
        if let Some(ui) = self.ui.get() {
            return ui;
        }
        let ui = self.ui.get_or_init(|| {
            let window = PanelWindow::new();
            let parent = window.hwnd;
            let ui = Ui {
                notes: NotesView::new(parent),
                history: HistoryView::new(parent),
                system: MonitorView::new(parent),
                recorder: RecorderView::new(parent),
                apps: AppsView::new(parent),
                cleaner: CleanerView::new(parent),
                other: OtherView::new(parent),
                settings: SettingsView::new(parent),
                window,
            };
            for page in PAGES {
                show(ui.page(page), false);
            }
            ui
        });
        ui.window.theme_changed();
        ui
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
        let ui = self.ui();
        let was_visible = ui.window.visible();
        self.switch_to(page);
        if !was_visible {
            ui.window.place_near(tray::position(self.hub));
            ui.layout();
        }
        let capture = self.capture.borrow();
        let filming = capture.busy() && capture.kind() == Kind::Screen;
        drop(capture);
        if filming {
            recorder::hide_from_capture(true);
        }
        self.guarded(|g| g.shown(dismissal::now()));
        ui.window.show();
        dismiss::watch(self.hub, true);
        self.load_page(page, !was_visible);
        self.update_meter();
    }

    /// The screens or their scaling changed: put an open panel back in place.
    pub fn rescaled(&self) {
        if let Some(ui) = self.ui.get()
            && ui.window.visible()
        {
            ui.window.place_near(tray::position(self.hub));
            ui.layout();
            self.load_page(self.page.get(), false);
        }
    }

    fn switch_to(&self, page: Page) {
        let previous = self.page.replace(page);
        if previous != page {
            self.stop_recording();
            if previous == Page::Notes {
                self.flush();
            }
            if previous == Page::System
                && let Some(ui) = self.ui.get()
            {
                ui.system.stop();
            }
            if let Some(ui) = self.ui.get() {
                match previous {
                    Page::Apps => ui.apps.on_hide(),
                    Page::Cleaner => ui.cleaner.on_hide(),
                    _ => {}
                }
            }
        }
        if let Some(tab) = page.tab() {
            self.change_settings(|s| s.tab = tab);
        }
        let ui = self.ui();
        ui.window.show_page(page);
        for other in PAGES {
            show(ui.page(other), other == page);
        }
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
            Page::Recorder => self.refresh_recorder(),
            Page::System => ui.system.start(),
            Page::Apps => ui.apps.on_show(self, ui.window.scale()),
            Page::Cleaner => ui.cleaner.on_show(self, ui.window.scale()),
            Page::Other => ui.other.rebuild(self, ui.window.scale()),
            Page::Settings => ui.settings.rebuild(self, ui.window.scale()),
        }
    }

    /// A reading for the System tab, if it is still in view.
    pub fn read_system(&self) {
        if self.page.get() == Page::System
            && let Some(ui) = self.ui.get()
            && ui.window.visible()
        {
            ui.system.read_if_running();
        }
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
        // Why a paste failed is old news next time.
        self.paste_problem.set(None);
        ui.notes.flush(&self.notes);
        ui.window.hide();
        self.update_meter();
        dismiss::watch(self.hub, false);
        ui.system.stop();
        ui.apps.on_hide();
        ui.cleaner.on_hide();
        // A day's backup, taken while nobody is typing.
        let _ = self.notes.back_up_if_due();
        // The list is reloaded next time; no need to keep copies of it in memory.
        ui.history.release();
    }

    /// The panel lost the keyboard (a dialog opened, or the user went elsewhere and the
    /// panel is about to close): what was typed is written out straight away.
    pub fn resigned_key(&self) {
        self.stop_recording();
        self.flush();
    }

    /// Times such as "5 min ago" may be out of date after the panel sat open.
    pub fn became_key(&self) {
        if self.ui.get().is_some_and(|ui| ui.window.has_keyboard()) {
            self.refresh_history();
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

    /// Sees each message before it is delivered; true means it has been dealt with.
    pub fn translate(&self, message: &MSG) -> bool {
        if !matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
            return false;
        }
        let Some(ui) = self.ui.get() else { return false };
        let panel = ui.window.hwnd;
        // SAFETY: a query.
        let ours = message.hwnd == panel || unsafe { IsChild(panel, message.hwnd).as_bool() };
        if !ours || self.modal.get() {
            return false;
        }
        let key = message.wParam.0 as u32;
        let held = modifiers();
        // Tab moves between controls, except where it types a tab.
        if key == u32::from(VK_TAB.0) && !held.control && !held.alt && self.recording.get().is_none() {
            if self.page.get() == Page::Notes && ui.notes.is_text(focused()) {
                return false;
            }
            // SAFETY: the panel and the current message.
            return unsafe { IsDialogMessageW(panel, message).as_bool() };
        }
        self.key_pressed(key, held)
    }

    /// Returns true when the key was a panel command.
    fn key_pressed(&self, key: u32, held: Modifiers) -> bool {
        let Some(ui) = self.ui.get() else { return false };
        if let Some(which) = self.recording.get() {
            self.record_key(which, key, held);
            return true;
        }
        let command = held.control && !held.alt && !held.shift && !held.win;
        let option = held.alt && !held.control && !held.win;
        let virtual_key = VIRTUAL_KEY(key as u16);
        let page = self.page.get();

        if virtual_key == VK_ESCAPE {
            match page {
                // The rename field cancels itself.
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
            match virtual_key {
                VK_W => {
                    self.hide();
                    return true;
                }
                VK_OEM_COMMA => {
                    self.show(Page::Settings);
                    return true;
                }
                VK_N => {
                    self.new_note();
                    return true;
                }
                _ => {}
            }
            let number = match key {
                0x31..=0x39 => Some(key as usize - 0x31),
                0x61..=0x69 => Some(key as usize - 0x61),
                _ => None,
            };
            if let Some(n) = number {
                match page {
                    Page::Notes => ui.notes.select_nth(&self.notes, n),
                    Page::Clipboard => {
                        if let Some(id) = ui.history.nth(n) {
                            self.choose(id, Choice::Standard);
                        }
                    }
                    Page::Recorder | Page::System | Page::Apps | Page::Cleaner | Page::Other | Page::Settings => {}
                }
                return true;
            }
        }
        if page == Page::Notes {
            return virtual_key == VK_RETURN
                && !(held.control || held.alt || held.shift)
                && ui.notes.is_text(focused())
                && ui.notes.insert_newline();
        }
        if page != Page::Clipboard {
            return false;
        }
        match virtual_key {
            VK_DOWN => ui.history.move_selection(1),
            VK_UP => ui.history.move_selection(-1),
            // On a button, Enter is left to the button.
            VK_RETURN if ui.history.owns(focused()) || cfg!(feature = "test-hooks") => {
                if let Some((id, _)) = ui.history.selected() {
                    let choice = if option && held.shift {
                        Choice::PastePlain
                    } else if option {
                        Choice::Paste
                    } else {
                        Choice::Standard
                    };
                    self.choose(id, choice);
                }
            }
            VK_DELETE | VK_BACK if option || (command && virtual_key == VK_DELETE) => {
                if let Some((id, _)) = ui.history.selected() {
                    self.delete_item(id);
                }
            }
            VK_P if option => {
                if let Some((id, pinned)) = ui.history.selected() {
                    self.toggle_pin(id, pinned);
                }
            }
            _ => {
                let letter = u8::try_from(key)
                    .ok()
                    .filter(|k| command && k.is_ascii_uppercase())
                    .map(|k| char::from(k.to_ascii_lowercase()));
                let Some(id) = letter.and_then(|l| ui.history.pinned(l)) else { return false };
                self.choose(id, Choice::Standard);
            }
        }
        true
    }
}
