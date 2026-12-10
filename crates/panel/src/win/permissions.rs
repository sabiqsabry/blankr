//! Why something did not work, in words a person can use.
//!
//! Windows has no list of permissions to switch on, as macOS's Accessibility. What it has
//! is rights: a program started as administrator ("elevated") is out of reach of one that
//! is not (User Interface Privilege Isolation), so keys and window messages sent to it, and
//! asking it to end, are refused. Each place that can hit this says so through `Blocked`
//! instead of ignoring the refusal.

/// What Windows refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    /// The program to paste into runs as administrator.
    PasteIntoAdministrator,
    /// Windows did not accept the Ctrl+V keys.
    PasteRefused,
    /// Windows did not let Cleaning Mode take over the keyboard.
    KeyboardLock,
    /// An app would not be asked to close, or ended.
    QuitRefused,
}

impl Blocked {
    /// A few words, for the small message beside the clipboard list.
    pub fn short(self) -> &'static str {
        match self {
            Blocked::PasteIntoAdministrator => "Copied. Can't paste into an admin app.",
            Blocked::PasteRefused => "Copied. Windows blocked the paste.",
            Blocked::KeyboardLock => "Windows blocked Cleaning Mode.",
            Blocked::QuitRefused => "Windows would not allow that.",
        }
    }

    /// The whole explanation.
    pub fn why(self) -> &'static str {
        match self {
            Blocked::PasteIntoAdministrator => {
                "The program in front was started as administrator, and Windows does not let a normal program press \
                 keys in it. The text is copied: press Ctrl+V yourself."
            }
            Blocked::PasteRefused => {
                "Windows did not accept the keys for pasting, usually because a program with more rights is in \
                 front. The text is copied: press Ctrl+V yourself."
            }
            Blocked::KeyboardLock => {
                "Windows did not allow the keyboard to be switched off. A program started as administrator may be \
                 in the way. Close it, or start this program as administrator, and try again."
            }
            Blocked::QuitRefused => {
                "Windows did not allow this. The app was probably started as administrator, which a normal \
                 program is not allowed to close. Close it yourself, or start this program as administrator."
            }
        }
    }
}

/// Whether Windows said "access denied" (as opposed to the window or process being gone).
pub fn access_denied(error: &blankr_ui::win::windows::core::Error) -> bool {
    error.code().0 as u32 == 0x8007_0005
}
