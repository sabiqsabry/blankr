//! blankr.'s login item on macOS: starts the panel and ends. The panel cannot be its own
//! login item, because it shares the app's identifier; see `blankr_panel`'s `login.rs`.
//! Not shipped on Windows.

fn main() {
    #[cfg(target_os = "macos")]
    blankr_panel::login_helper("Contents/Helpers/blankr.app");
}
