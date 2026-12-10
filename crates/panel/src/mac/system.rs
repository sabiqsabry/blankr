//! Things the helper asks macOS for: opening the editor or System Settings, and the login
//! item (in `login.rs`). Pasting is in `paste.rs`, the Accessibility permission in `permissions.rs`.

use blankr_ui::mac::{ns, running_programs};
use blankr_ui::product;
use objc2_app_kit::{NSBeep, NSWorkspace};
use objc2_foundation::NSURL;

use super::login::outer_app;
pub use super::login::{LoginState, login_state, set_open_at_login};

/// Whether the other product's panel (Buddy's, or blankr.'s) is running.
pub fn companion_running() -> bool {
    let other = &product().companion;
    !running_programs(&[other.id, other.mac_panel], other.mac_program).is_empty()
}

pub fn beep() {
    NSBeep();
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

// Opening things

pub(super) fn open_settings(address: &str) {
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

/// The editor is the app this helper lives inside. `open` brings forward a running editor
/// and starts one otherwise; asking LaunchServices directly would answer with this panel,
/// which has the editor's identifier.
pub fn open_editor() {
    let Some(app) = outer_app() else { return beep() };
    std::thread::spawn(move || std::process::Command::new("/usr/bin/open").arg(app).status());
}
