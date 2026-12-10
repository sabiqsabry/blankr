//! Which app is running. blankr. and buddi are built from the same panel code;
//! everything that tells them apart is here, so both can be installed and used side by
//! side.

use std::sync::OnceLock;

use blankr_core::mark::{BLANKR_MARK, BUDDI_MARK, Mark};

#[derive(Debug)]
pub struct Product {
    /// As people see it.
    pub name: &'static str,
    /// The app's identifier. Preferences, messages and single-copy checks use it.
    pub id: &'static str,
    /// Its folder under Application Support or `%APPDATA%`, and its name in the list of
    /// programs that start at sign-in.
    pub folder: &'static str,
    /// The name the system's permission lists show for the program. blankr.'s panel runs
    /// under the app's own identity, so this is the product's name there.
    pub panel_program: &'static str,
    /// blankr.'s panel belongs to a text editor; buddi stands alone.
    pub has_editor: bool,
    /// macOS: where inside the app the program that is its login item lives, for a panel
    /// that cannot be that itself (it shares the app's identifier).
    pub login_helper: Option<&'static str>,
    /// Whether the usual global shortcuts add Shift, so two products don't share them.
    pub shifted_shortcuts: bool,
    /// The other product, which may be installed alongside.
    pub companion: Companion,
    /// Its brand mark in one colour, for the menu bar and the tray.
    pub mark: &'static Mark,
}

#[derive(Debug)]
pub struct Companion {
    pub name: &'static str,
    /// Its identifier, as in [`Product::id`].
    pub id: &'static str,
    /// The identifier its panel has on macOS besides [`Companion::id`] (blankr.'s panel
    /// used it up to 2.2.0).
    pub mac_panel: &'static str,
    /// The file name of its panel's program on macOS, which tells it from an editor.
    pub mac_program: &'static str,
}

/// blankr.'s identifier with this on the end: the panel's up to 2.2.0, and now that of
/// the small program that is its login item.
pub const PANEL_SUFFIX: &str = ".panel";

/// Always written in lowercase, with the full stop.
pub const BLANKR: Product = Product {
    name: "blankr.",
    id: "com.blankr.app",
    // As earlier versions spelled it, where existing notes and settings are.
    folder: "Blankr",
    panel_program: "blankr.",
    has_editor: true,
    login_helper: Some("Contents/Library/LoginItems/blankr. panel.app"),
    shifted_shortcuts: false,
    companion: Companion { name: "buddi", id: "com.buddi.app", mac_panel: "com.buddi.app", mac_program: "buddi" },
    mark: &BLANKR_MARK,
};

/// The panel as an app of its own. Always written in lowercase, without a full stop.
pub const BUDDI: Product = Product {
    name: "buddi",
    id: "com.buddi.app",
    folder: "buddi",
    panel_program: "buddi",
    has_editor: false,
    login_helper: None,
    shifted_shortcuts: true,
    companion: Companion {
        name: "blankr.",
        id: "com.blankr.app",
        mac_panel: "com.blankr.app.panel",
        mac_program: "blankr-panel",
    },
    mark: &BUDDI_MARK,
};

static PRODUCT: OnceLock<&Product> = OnceLock::new();

/// Called once, before anything else, by a program that is not blankr.
pub fn set_product(product: &'static Product) {
    let _ = PRODUCT.set(product);
}

pub fn product() -> &'static Product {
    PRODUCT.get().copied().unwrap_or(&BLANKR)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Anything the two share would let one disturb the other.
    #[test]
    fn names_are_written_the_one_way() {
        assert_eq!((BLANKR.name, BUDDI.name), ("blankr.", "buddi"));
    }

    #[test]
    fn the_two_products_share_nothing_that_matters() {
        assert_ne!(BLANKR.id, BUDDI.id);
        assert_ne!(BLANKR.folder.to_lowercase(), BUDDI.folder.to_lowercase());
        assert_ne!(BLANKR.panel_program, BUDDI.panel_program);
        assert_ne!(BLANKR.shifted_shortcuts, BUDDI.shifted_shortcuts);
        assert_ne!(BLANKR.mark, BUDDI.mark);
        for (one, other) in [(&BLANKR, &BUDDI), (&BUDDI, &BLANKR)] {
            let suffix = if other.has_editor { PANEL_SUFFIX } else { "" };
            assert_eq!((one.companion.name, one.companion.id), (other.name, other.id));
            assert_eq!(one.companion.mac_panel, format!("{}{suffix}", other.id));
        }
    }
}
