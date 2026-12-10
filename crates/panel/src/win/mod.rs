//! The Windows tray panel: starting up and keeping to one copy.

mod app;
mod apps;
mod area;
mod cleaner;
mod clipboard;
mod dismiss;
mod history;
mod hotkeys;
mod indicator;
mod monitor;
mod notes;
mod other;
mod page;
mod paste;
mod permissions;
mod recorder;
mod settings;
mod slider;
mod system;
mod tools;
mod tray;
mod window;

use std::cell::OnceCell;
use std::rc::Rc;

use app::App;
use blankr_ui::win::{Prefs, app_id, listen, message_loop, post, quit_programs, single_instance, start_up};
use blankr_ui::{keys, messages, product};

thread_local! {
    static APP: OnceCell<Rc<App>> = const { OnceCell::new() };
}

/// Runs `action` on the helper, once it exists.
fn with<R>(action: impl FnOnce(&App) -> R) -> Option<R> {
    let app = APP.with(|app| app.get().cloned())?;
    Some(action(&app))
}

/// What the command line asked to show: `--show <tab or "">`.
fn requested_tab() -> Option<String> {
    let arguments: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    let at = arguments.iter().position(|a| a == "--show")?;
    Some(arguments.get(at + 1).cloned().unwrap_or_default())
}

pub fn run() {
    // The Cleaner's administrator step (`--elevated-remove`): it does its one job and ends,
    // before any window, tray icon, hotkey or single-copy lock exists.
    if let Some(code) = cleaner::run_elevated() {
        std::process::exit(code);
    }
    start_up();
    // How an installer closes a running panel before replacing it.
    if std::env::args_os().any(|a| a == "--quit") {
        quit_programs(&[("panel", messages::QUIT_PANEL, "update")]);
        return;
    }
    let show = requested_tab();
    let Some(_instance) = single_instance(&format!("{}.panel", app_id())) else {
        // Already running. Signing in asks for nothing; a person asks for the panel.
        if !std::env::args_os().any(|a| a == "--login") {
            post("panel", messages::SHOW_PANEL, show.as_deref().unwrap_or(""));
        }
        return;
    };
    // Started at sign-in after being switched off in the editor: tidy up and leave.
    if product().has_editor && Prefs::shared().bool(keys::RUN_IN_BACKGROUND) != Some(true) && show.is_none() {
        let _ = system::set_open_at_login(false);
        return;
    }
    listen("panel");
    let Some(app) = App::launch() else { return };
    let app = Rc::new(app);
    APP.with(|slot| {
        let _ = slot.set(app);
    });
    with(|app| app.start(show));
    message_loop(|message| with(|app| app.translate(message)) == Some(true));
    with(App::will_quit);
}
