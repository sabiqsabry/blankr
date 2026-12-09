//! Win32 building blocks shared by the Windows editor and the tray helper.
//!
//! Everything runs on one thread. Windows calls back synchronously, so state is only
//! borrowed long enough to read or change it, never across a call that might re-enter.

mod draw;
mod glass;
mod ipc;
mod prefs;
pub mod richedit;
mod timer;
mod widgets;
mod window;

use std::path::PathBuf;

pub use blankr_core::theme::blend;
pub use draw::{Align, Canvas, Encoding, Font, Image, convert_image, icon_font, text_height, text_width};
pub use glass::{
    GlassSupport, Layer, apply_glass, glass_support, ink, is_appearance_change, is_glass, keep_active, set_layer,
    system_dark, taskbar_light, use_look, window_fill,
};
pub use ipc::{companion_running, listen, observe, post, quit_programs, running, wait_until};
pub use prefs::Prefs;
pub use timer::{Debounce, after, every, stop_timer};
pub use widgets::{
    Button, ButtonState, Paint, Surface, child_message, forget, label, set_colors, set_label_font, set_list_drawing,
    surface_message, tooltip,
};
pub use window::*;
pub use windows;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::GUID;

/// The typeface of notes, and of Markdown source and code.
pub const NOTE_FACE: &str = "Segoe UI";
pub const CODE_FACE: &str = "Consolas";

/// A test copy keeps everything in a folder of its own and uses its own names, so it
/// never touches an installed one. Only builds made for testing look for this.
pub fn test_directory() -> Option<PathBuf> {
    if !cfg!(feature = "test-hooks") {
        return None;
    }
    std::env::var_os("BLANKR_TEST_DIR").map(PathBuf::from)
}

/// The identifier the app's programs know each other by.
pub fn app_id() -> String {
    match test_directory() {
        Some(_) => format!("{}.test", crate::product().id),
        None => crate::product().id.to_owned(),
    }
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    // SAFETY: the returned string is read once and then freed.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let result = path.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(path.0.cast_const().cast()));
        result
    }
}

/// `%APPDATA%\Blankr`, or the other product's folder.
pub fn data_directory() -> PathBuf {
    if let Some(test) = test_directory() {
        return test.join("data");
    }
    known_folder(&FOLDERID_RoamingAppData).unwrap_or_else(std::env::temp_dir).join(crate::product().folder)
}

pub fn desktop_directory() -> Option<PathBuf> {
    match test_directory() {
        Some(test) => Some(test.join("Desktop")),
        None => known_folder(&FOLDERID_Desktop),
    }
}

/// UTF-16 with a terminating zero.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The text up to the first zero.
pub fn from_wide(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}
