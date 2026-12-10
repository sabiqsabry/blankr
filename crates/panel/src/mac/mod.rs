//! The macOS menu bar helper: application lifecycle and the events that reach it.

mod app;
mod apps;
mod area;
mod cleaner;
mod dismiss;
mod history;
mod hotkeys;
mod login;
mod monitor;
mod notes;
mod other;
mod paste;
mod pasteboard;
mod permissions;
mod recorder;
mod settings;
mod system;
mod tools;
mod window;

use std::cell::OnceCell;
use std::ptr::NonNull;
use std::rc::Rc;

use app::App;
use blankr_core::tools::Id;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSEvent, NSEventMask,
    NSMenuDidBeginTrackingNotification, NSMenuDidEndTrackingNotification, NSRunningApplication, NSWindow,
    NSWindowDelegate, NSWorkspace, NSWorkspaceDidActivateApplicationNotification,
    NSWorkspaceScreensDidSleepNotification, NSWorkspaceSessionDidResignActiveNotification,
    NSWorkspaceWillPowerOffNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationSuspensionBehavior, NSObject, NSObjectProtocol,
};

thread_local! {
    static APP: OnceCell<Rc<App>> = const { OnceCell::new() };
}

/// Runs `action` on the helper, once it exists.
fn with<R>(action: impl FnOnce(&App) -> R) -> Option<R> {
    let app = APP.with(|app| app.get().cloned())?;
    Some(action(&app))
}

define_class!(
    // SAFETY: NSObject allows subclassing; this subclass has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlankrPanelDelegate"]
    pub struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            let Some(app) = App::launch(self) else {
                NSApplication::sharedApplication(self.mtm()).terminate(None);
                return;
            };
            let app = Rc::new(app);
            APP.with(|slot| {
                let _ = slot.set(app);
            });
            install_key_monitor();
            observe_system(self);
            with(App::start);
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn terminate_after_last_window(&self, _application: &NSApplication) -> bool {
            false
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _notification: &NSNotification) {
            with(App::will_quit);
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowDidBecomeKey:))]
        fn window_became_key(&self, _notification: &NSNotification) {
            with(App::became_key);
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_resigned_key(&self, _notification: &NSNotification) {
            with(App::resigned_key);
        }
    }

    impl Delegate {
        #[unsafe(method(blankrStatusClicked:))]
        fn status_clicked(&self, _sender: Option<&AnyObject>) {
            with(App::status_clicked);
        }

        #[unsafe(method(blankrOpenEditor:))]
        fn open_editor(&self, _sender: Option<&AnyObject>) {
            with(App::open_editor);
        }

        #[unsafe(method(blankrNewNote:))]
        fn new_note(&self, _sender: Option<&AnyObject>) {
            with(App::new_note);
        }

        #[unsafe(method(blankrToggleKeepAwake:))]
        fn toggle_keep_awake(&self, _sender: Option<&AnyObject>) {
            with(|app| app.set_tool(Id::KeepAwake, !app.tool_on(Id::KeepAwake)));
        }

        #[unsafe(method(blankrStartCleaning:))]
        fn start_cleaning(&self, _sender: Option<&AnyObject>) {
            // After the menu has closed.
            blankr_ui::mac::after(0.2, || {
                with(|app| {
                    app.set_tool(Id::Cleaning, true);
                    // A reason it couldn't start is shown on the Other tab.
                    if app.tool_note(Id::Cleaning).is_some() {
                        app.show_named("other");
                    }
                });
            });
        }

        #[unsafe(method(blankrTogglePause:))]
        fn toggle_pause(&self, _sender: Option<&AnyObject>) {
            with(App::toggle_pause);
        }

        #[unsafe(method(blankrPauseCapture:))]
        fn pause_capture(&self, _sender: Option<&AnyObject>) {
            with(App::pause_capture);
        }

        #[unsafe(method(blankrStopCapture:))]
        fn stop_capture(&self, _sender: Option<&AnyObject>) {
            with(App::stop_capture);
        }

        #[unsafe(method(blankrShowSettings:))]
        fn show_settings(&self, _sender: Option<&AnyObject>) {
            with(App::show_settings);
        }

        #[unsafe(method(blankrSystemWillStop:))]
        fn system_will_stop(&self, _notification: &NSNotification) {
            tools::cleaning::finish();
            with(App::stop_capture);
            with(App::flush);
        }

        // The screen locking or sleeping.
        #[unsafe(method(blankrScreenAway:))]
        fn screen_away(&self, _notification: &NSNotification) {
            tools::cleaning::finish();
            // The screen is not recorded behind a lock.
            with(App::stop_screen_capture);
        }

        // Another program came to the front: the panel closes, unless it is this program.
        #[unsafe(method(blankrProgramActivated:))]
        fn program_activated(&self, _notification: &NSNotification) {
            paste::remember();
            let own = NSRunningApplication::currentApplication().processIdentifier();
            let front = NSWorkspace::sharedWorkspace().frontmostApplication();
            let own_program = front.is_some_and(|app| app.processIdentifier() == own);
            with(|app| app.program_activated(own_program));
        }

        // A menu of this program's opened or closed (the panel waits for it).
        #[unsafe(method(blankrMenuBegan:))]
        fn menu_began(&self, _notification: &NSNotification) {
            with(|app| app.menu_tracking(true));
        }

        #[unsafe(method(blankrMenuEnded:))]
        fn menu_ended(&self, _notification: &NSNotification) {
            with(|app| app.menu_tracking(false));
        }

        #[unsafe(method(applicationDidChangeScreenParameters:))]
        fn screens_changed(&self, _notification: &NSNotification) {
            tools::cleaning::screens_changed();
        }
    }
);

fn observe_system(delegate: &Delegate) {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: AppKit's notification names; the delegate lives as long as the program.
    unsafe {
        // Sleeping, switching off, or the computer changing hands.
        for name in [
            NSWorkspaceWillPowerOffNotification,
            NSWorkspaceWillSleepNotification,
            NSWorkspaceSessionDidResignActiveNotification,
        ] {
            center.addObserver_selector_name_object(delegate, sel!(blankrSystemWillStop:), Some(name), None);
        }
        // Switching programs closes the panel, wherever the switch comes from.
        center.addObserver_selector_name_object(
            delegate,
            sel!(blankrProgramActivated:),
            Some(NSWorkspaceDidActivateApplicationNotification),
            None,
        );
        let menus = objc2_foundation::NSNotificationCenter::defaultCenter();
        menus.addObserver_selector_name_object(
            delegate,
            sel!(blankrMenuBegan:),
            Some(NSMenuDidBeginTrackingNotification),
            None,
        );
        menus.addObserver_selector_name_object(
            delegate,
            sel!(blankrMenuEnded:),
            Some(NSMenuDidEndTrackingNotification),
            None,
        );
        let asleep = NSWorkspaceScreensDidSleepNotification;
        center.addObserver_selector_name_object(delegate, sel!(blankrScreenAway:), Some(asleep), None);
        let system_wide = NSDistributedNotificationCenter::defaultCenter();
        for name in ["com.apple.screenIsLocked", "com.apple.screensaver.didstart"] {
            let name = blankr_ui::mac::ns(name);
            // At once: held back otherwise, as this program is hardly ever the active one.
            system_wide.addObserver_selector_name_object_suspensionBehavior(
                delegate,
                sel!(blankrScreenAway:),
                Some(&name),
                None,
                NSNotificationSuspensionBehavior::DeliverImmediately,
            );
        }
    }
}

/// The panel's keyboard commands, seen before whichever view has the keyboard.
fn install_key_monitor() {
    let block = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a valid event, on the main thread.
        let (event_ref, mtm) = unsafe { (event.as_ref(), MainThreadMarker::new_unchecked()) };
        let window: Option<Retained<NSWindow>> = event_ref.window(mtm);
        let handled = with(|app| app.key_pressed(window.as_deref(), event_ref));
        if handled == Some(true) { std::ptr::null_mut() } else { event.as_ptr() }
    });
    // SAFETY: the handler returns the event it was given, or null to swallow it.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &block) };
    // Installed for the life of the program.
    std::mem::forget(monitor);
}

pub use login::helper_main as login_helper;

pub fn run() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let application = NSApplication::sharedApplication(mtm);
    application.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    #[cfg(feature = "test-hooks")]
    if let Ok(appearance) = std::env::var("BLANKR_TEST_APPEARANCE") {
        blankr_ui::mac::pretend_system_appearance(appearance == "dark");
    }
    // SAFETY: plain NSObject initialization.
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(mtm), init] };
    application.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    application.run();
}
