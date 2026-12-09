//! The menu bar (macOS) or system tray (Windows) panel: Quick Notes, Clipboard History
//! and utilities. blankr. and buddi both run this, each as its own [`Product`].

mod dismissal;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

pub use blankr_ui::{BLANKR, BUDDI, Product};

/// Runs the panel as `product` until it is quit.
pub fn run(product: &'static Product) {
    blankr_ui::set_product(product);
    #[cfg(target_os = "macos")]
    mac::run();
    #[cfg(windows)]
    win::run();
    #[cfg(not(any(target_os = "macos", windows)))]
    eprintln!("{} runs on macOS and Windows.", product.name);
}
