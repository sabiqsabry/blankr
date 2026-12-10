//! Choices made in the panel. Stored as JSON, so new options default sensibly after an
//! update.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A global shortcut: modifier keys plus one key, named as on the keyboard ("V", "N").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    pub control: bool,
    pub option: bool,
    pub shift: bool,
    /// ⌘ on macOS, the Windows key on Windows.
    pub command: bool,
    /// The platform's virtual key code.
    pub code: u32,
    pub key: String,
}

impl Hotkey {
    /// ⌃⌘ on macOS (clear of the common clipboard tools), Ctrl+Alt on Windows.
    fn standard(key: &str, mac_code: u32) -> Hotkey {
        let windows = cfg!(windows);
        Hotkey {
            control: true,
            option: windows,
            shift: false,
            command: !windows,
            code: if windows { u32::from(key.as_bytes()[0]) } else { mac_code },
            key: key.to_owned(),
        }
    }

    /// With Shift added, for a second product that must not share the first one's keys.
    fn shifted(mut self) -> Hotkey {
        self.shift = true;
        self
    }

    /// As menus show it: "⌃⌘V" or "Ctrl+Alt+V".
    pub fn display(&self) -> String {
        let mut out = String::new();
        let names: [(bool, &str, &str); 4] = [
            (self.control, "\u{2303}", "Ctrl+"),
            (self.option, "\u{2325}", "Alt+"),
            (self.shift, "\u{21E7}", "Shift+"),
            (self.command, "\u{2318}", "Win+"),
        ];
        for (held, mac, windows) in names {
            if held {
                out.push_str(if cfg!(windows) { windows } else { mac });
            }
        }
        out.push_str(&self.key);
        out
    }

    /// A global shortcut must not swallow ordinary typing.
    pub fn is_usable(&self) -> bool {
        self.control || self.option || self.command
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sort {
    #[default]
    LastCopied,
    FirstCopied,
    MostCopied,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tab {
    #[default]
    Notes,
    Clipboard,
    Recorder,
    System,
    /// "App Manager".
    Apps,
    /// "Cleaner".
    Cleaner,
    Other,
}

impl Tab {
    /// Every tab in the order the panel shows them.
    pub const ALL: [Tab; 7] =
        [Tab::Notes, Tab::Clipboard, Tab::Recorder, Tab::System, Tab::Apps, Tab::Cleaner, Tab::Other];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Nothing is recorded until the user turns this on.
    pub clipboard_enabled: bool,
    pub paused: bool,
    /// Unpinned entries kept.
    pub max_items: u32,
    /// Days an unpinned entry is kept; 0 keeps it until the limit pushes it out.
    pub keep_days: u32,
    /// Choosing an entry also pastes it where you were typing. On for new installations;
    /// what is already saved is kept.
    pub paste_automatically: bool,
    pub skip_sensitive: bool,
    /// Application identifiers (bundle ids, or executable names on Windows).
    pub excluded_apps: Vec<String>,
    /// Regular expressions; text matching any of them is not recorded.
    pub ignore_patterns: Vec<String>,
    pub clear_on_quit: bool,
    pub sort: Sort,
    pub clipboard_hotkey: Option<Hotkey>,
    pub notes_hotkey: Option<Hotkey>,
    /// The panel tab last shown.
    pub tab: Tab,
    /// Choices made for the utilities on the "Other" tab, by option key.
    pub tool_choices: BTreeMap<String, u32>,
    /// App Manager: close an app when its last window closes.
    pub quit_apps_on_close: bool,
    /// App Manager: apps that "Quit Apps on Close" leaves alone (bundle ids, or program
    /// names on Windows). Empty until the user adds some.
    pub keep_running: Vec<String>,
    /// App Manager: how the list is ordered (see `blankr_core::apps::Order`).
    pub apps_order: u32,
}

/// Password managers are never recorded unless the user removes them from the list.
fn default_excluded_apps() -> Vec<String> {
    let apps: &[&str] = if cfg!(windows) {
        &[
            "1password.exe",
            "bitwarden.exe",
            "keepass.exe",
            "keepassxc.exe",
            "dashlane.exe",
            "lastpass.exe",
            "protonpass.exe",
        ]
    } else {
        &[
            "com.apple.keychainaccess",
            "com.apple.Passwords",
            "com.1password.1password",
            "com.agilebits.onepassword7",
            "com.bitwarden.desktop",
            "org.keepassxc.keepassxc",
        ]
    };
    apps.iter().map(|a| (*a).to_owned()).collect()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            clipboard_enabled: false,
            paused: false,
            max_items: 200,
            keep_days: 0,
            paste_automatically: true,
            skip_sensitive: true,
            excluded_apps: default_excluded_apps(),
            ignore_patterns: Vec::new(),
            clear_on_quit: false,
            sort: Sort::LastCopied,
            // kVK_ANSI_V and kVK_ANSI_N.
            clipboard_hotkey: Some(Hotkey::standard("V", 9)),
            notes_hotkey: Some(Hotkey::standard("N", 45)),
            tab: Tab::Notes,
            tool_choices: BTreeMap::new(),
            quit_apps_on_close: false,
            keep_running: Vec::new(),
            apps_order: 0,
        }
    }
}

impl Settings {
    /// What a new installation starts with. `shifted` adds Shift to the shortcuts.
    pub fn first(shifted: bool) -> Settings {
        let mut settings = Settings::default();
        if shifted {
            settings.clipboard_hotkey = settings.clipboard_hotkey.map(Hotkey::shifted);
            settings.notes_hotkey = settings.notes_hotkey.map(Hotkey::shifted);
        }
        settings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_private_and_older_files_still_load() {
        let s = Settings::default();
        assert!(!s.clipboard_enabled && s.skip_sensitive && s.paste_automatically);
        // Somebody's saved choice survives the change of default.
        let off: Settings = serde_json::from_str(r#"{"paste_automatically": false}"#).unwrap();
        assert!(!off.paste_automatically);
        assert!(!s.excluded_apps.is_empty());
        let partial: Settings = serde_json::from_str(r#"{"max_items": 50, "unknown": 1}"#).unwrap();
        assert_eq!(partial.max_items, 50);
        assert_eq!(partial.clipboard_hotkey, s.clipboard_hotkey);
        assert!(!partial.quit_apps_on_close && partial.keep_running.is_empty() && partial.apps_order == 0);
    }

    #[test]
    fn a_saved_tab_still_loads_after_the_tabs_were_reordered() {
        // Tabs are saved by name, so moving them in the bar changes nothing.
        for (name, tab) in [("System", Tab::System), ("Recorder", Tab::Recorder), ("Other", Tab::Other)] {
            let saved: Settings = serde_json::from_str(&format!(r#"{{"tab": "{name}"}}"#)).unwrap();
            assert_eq!(saved.tab, tab);
        }
        for (name, tab) in [("Apps", Tab::Apps), ("Cleaner", Tab::Cleaner)] {
            let saved: Settings = serde_json::from_str(&format!(r#"{{"tab": "{name}"}}"#)).unwrap();
            assert_eq!(saved.tab, tab);
        }
        assert_eq!(Tab::ALL.len(), 7);
    }

    #[test]
    fn a_second_product_starts_with_different_shortcuts() {
        let (first, second) = (Settings::first(false), Settings::first(true));
        assert_eq!(first, Settings::default());
        assert_ne!(first.clipboard_hotkey, second.clipboard_hotkey);
        assert!(second.notes_hotkey.is_some_and(|k| k.shift && k.is_usable()));
    }

    #[test]
    fn shows_shortcuts() {
        let hotkey = Hotkey::standard("V", 9);
        assert_eq!(hotkey.display(), if cfg!(windows) { "Ctrl+Alt+V" } else { "\u{2303}\u{2318}V" });
        assert!(hotkey.is_usable());
    }
}
