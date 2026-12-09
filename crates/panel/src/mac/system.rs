//! Things the helper asks macOS for: opening at login, pasting into other apps, and
//! opening the editor or System Settings.

use std::ffi::c_void;
use std::path::PathBuf;

use blankr_ui::mac::ns;
use blankr_ui::product;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_app_kit::{NSBeep, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventTapLocation};
use objc2_foundation::{NSBundle, NSDictionary, NSError, NSNumber, NSString, NSURL};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
}

/// The V key on the ANSI layout.
const KEY_V: u16 = 9;

/// Whether the other product's panel (Buddy's, or blankr.'s) is running.
pub fn companion_running() -> bool {
    let id = ns(product().companion.mac_panel);
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&id).count() > 0
}

pub fn beep() {
    NSBeep();
}

// Open at login

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginState {
    Off,
    On,
    /// Switched off by the user in System Settings, or waiting for approval there.
    NeedsApproval,
}

/// The login item for this program. Loaded on demand; it is only used in settings.
fn login_service() -> Option<Retained<AnyObject>> {
    let framework = NSBundle::bundleWithPath(&ns("/System/Library/Frameworks/ServiceManagement.framework"))?;
    // SAFETY: loading a system framework runs only Apple's initializers.
    if !unsafe { framework.load() } {
        return None;
    }
    let class = AnyClass::get(c"SMAppService")?;
    // SAFETY: SMAppService.mainApp returns the service object for this bundle.
    unsafe { msg_send![class, mainAppService] }
}

pub fn login_state() -> LoginState {
    let Some(service) = login_service() else { return LoginState::Off };
    // SAFETY: `status` is an NSInteger enum.
    let status: isize = unsafe { msg_send![&*service, status] };
    match status {
        1 => LoginState::On,
        2 => LoginState::NeedsApproval,
        _ => LoginState::Off,
    }
}

pub fn set_open_at_login(open: bool) -> Result<(), String> {
    let service = login_service().ok_or("Login items are not available")?;
    if !open && login_state() == LoginState::Off {
        return Ok(());
    }
    // SAFETY: both methods take an error pointer and return success as a BOOL.
    let result: Result<(), Retained<NSError>> = unsafe {
        if open {
            msg_send![&*service, registerAndReturnError: _]
        } else {
            msg_send![&*service, unregisterAndReturnError: _]
        }
    };
    result.map_err(|e| e.localizedDescription().to_string())
}

pub fn open_screen_recording_settings() {
    open_settings("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture");
}

pub fn open_microphone_settings() {
    open_settings("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone");
}

pub fn open_login_settings() {
    open_settings("x-apple.systempreferences:com.apple.LoginItems-Settings.extension");
}

// Pasting

/// Whether macOS lets this program press keys in other apps. With `prompt`, macOS shows
/// its request if not.
pub fn accessibility_trusted(prompt: bool) -> bool {
    let key = NSString::from_str("AXTrustedCheckOptionPrompt");
    let value = NSNumber::new_bool(prompt);
    let options = NSDictionary::from_slices(&[&*key], &[&*value]);
    // SAFETY: NSDictionary is toll-free bridged with the CFDictionary expected here.
    unsafe { AXIsProcessTrustedWithOptions(Retained::as_ptr(&options).cast()) != 0 }
}

/// Presses ⌘V in whichever app has the keyboard.
pub fn paste() {
    for down in [true, false] {
        let event = CGEvent::new_keyboard_event(None, KEY_V, down);
        CGEvent::set_flags(event.as_deref(), CGEventFlags::MaskCommand);
        CGEvent::post(CGEventTapLocation::SessionEventTap, event.as_deref());
    }
}

// Opening things

fn open_settings(address: &str) {
    if let Some(url) = NSURL::URLWithString(&ns(address)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

pub fn open_privacy_settings() {
    open_settings("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension");
}

/// System Settings at Full Disk Access. The address works from macOS 13 to the newest; if
/// the system does not understand it, the Privacy & Security page opens instead.
#[cfg_attr(feature = "test-hooks", allow(dead_code))]
pub fn open_full_disk_access() {
    let opened = NSURL::URLWithString(&ns("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"))
        .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url));
    if !opened {
        open_privacy_settings();
    }
}

pub fn open_accessibility_settings() {
    open_settings("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility");
}

/// The editor is the app this helper lives inside.
pub fn open_editor() {
    let helper = PathBuf::from(NSBundle::mainBundle().bundlePath().to_string());
    // <app>/Contents/Library/LoginItems/blankr. panel.app
    let Some(app) = helper.ancestors().nth(4).filter(|p| p.extension().is_some_and(|e| e == "app")) else {
        return beep();
    };
    let url = NSURL::fileURLWithPath_isDirectory(&ns(&app.to_string_lossy()), true);
    let configuration = NSWorkspaceOpenConfiguration::configuration();
    NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(&url, &configuration, None);
}
