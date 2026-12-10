//! Opening at login.
//!
//! buddi is its own login item. blankr.'s panel has the same identifier as its editor, so
//! that macOS lists one program, "blankr.", for every permission; and an app's login item
//! is filed under its identifier, which the two would then take from each other. So the
//! item belongs to a very small program of its own, at the place and under the identifier
//! the panel had up to 2.2.0, which keeps the items people already have working. At login
//! it starts the panel and ends; the panel runs it with `--login-item` to ask about the
//! item or change it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use blankr_ui::mac::ns;
use blankr_ui::product;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSBundle, NSError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginState {
    Off,
    On,
    /// Switched off by the user in System Settings, or waiting for approval there.
    NeedsApproval,
}

const FLAG: &str = "--login-item";

impl LoginState {
    fn word(self) -> &'static str {
        match self {
            LoginState::Off => "off",
            LoginState::On => "on",
            LoginState::NeedsApproval => "approval",
        }
    }

    fn from_word(word: &str) -> Option<LoginState> {
        [LoginState::Off, LoginState::On, LoginState::NeedsApproval].into_iter().find(|s| s.word() == word)
    }
}

/// The app this program is packed inside, if it is.
pub(super) fn outer_app() -> Option<PathBuf> {
    outer_of(Path::new(&NSBundle::mainBundle().bundlePath().to_string()))
}

fn outer_of(bundle: &Path) -> Option<PathBuf> {
    bundle.ancestors().skip(1).find(|p| p.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf)
}

// The login item of the running bundle

/// Loaded on demand; it is only used in settings.
fn service() -> Option<Retained<AnyObject>> {
    let framework = NSBundle::bundleWithPath(&ns("/System/Library/Frameworks/ServiceManagement.framework"))?;
    // SAFETY: loading a system framework runs only Apple's initializers.
    if !unsafe { framework.load() } {
        return None;
    }
    let class = AnyClass::get(c"SMAppService")?;
    // SAFETY: SMAppService.mainApp returns the service object for this bundle.
    unsafe { msg_send![class, mainAppService] }
}

fn own_state() -> LoginState {
    let Some(service) = service() else { return LoginState::Off };
    // SAFETY: `status` is an NSInteger enum.
    let status: isize = unsafe { msg_send![&*service, status] };
    match status {
        1 => LoginState::On,
        2 => LoginState::NeedsApproval,
        _ => LoginState::Off,
    }
}

fn set_own(open: bool) -> Result<(), String> {
    let service = service().ok_or("Login items are not available")?;
    if !open && own_state() == LoginState::Off {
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

// Asking the login program

/// The login program's file, for a product that has one.
fn helper(relative: &str) -> Result<PathBuf, String> {
    outer_app()
        .and_then(|app| {
            let bundle = NSBundle::bundleWithPath(&ns(app.join(relative).to_str()?))?;
            Some(PathBuf::from(bundle.executablePath()?.to_string()))
        })
        .ok_or_else(|| "Login items are not available".to_owned())
}

fn ask(relative: &str, wanted: &str) -> Result<LoginState, String> {
    let output = Command::new(helper(relative)?).args([FLAG, wanted]).output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    LoginState::from_word(String::from_utf8_lossy(&output.stdout).trim())
        .ok_or_else(|| "Login items are not available".to_owned())
}

thread_local! {
    /// The last answer, so that drawing settings does not start a program every time.
    static KNOWN: std::cell::Cell<Option<(LoginState, Instant)>> = const { std::cell::Cell::new(None) };
}

const KNOWN_FOR: Duration = Duration::from_secs(2);

pub fn login_state() -> LoginState {
    let Some(relative) = product().login_helper else { return own_state() };
    if let Some((state, at)) = KNOWN.get()
        && at.elapsed() < KNOWN_FOR
    {
        return state;
    }
    let state = ask(relative, "status").unwrap_or(LoginState::Off);
    KNOWN.set(Some((state, Instant::now())));
    state
}

pub fn set_open_at_login(open: bool) -> Result<(), String> {
    let Some(relative) = product().login_helper else { return set_own(open) };
    KNOWN.set(None);
    ask(relative, if open { "on" } else { "off" }).map(|_| ())
}

// The login program itself

// The login program uses nothing of Foundation but classes it looks up by name, so the
// linker would leave the framework out and the lookups would fail. This holds on to it.
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    static NSFoundationVersionNumber: f64;
}

/// All the login program does. `panel` is where the panel's app is inside the outer one.
pub fn helper_main(panel: &str) {
    // SAFETY: a constant the system sets before the program starts.
    std::hint::black_box(unsafe { NSFoundationVersionNumber });
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.first().is_some_and(|a| a == FLAG) {
        let changed = match arguments.get(1).map(String::as_str) {
            Some("on") => set_own(true),
            Some("off") => set_own(false),
            Some("status") => Ok(()),
            _ => Err("unknown request".to_owned()),
        };
        match changed {
            Ok(()) => println!("{}", own_state().word()),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    // Opened by macOS at login. Through LaunchServices, so that the panel answers for its
    // own permissions, and as a new instance, because the editor has the same identifier.
    // A panel already running makes the new one leave at once.
    if let Some(app) = outer_app() {
        let _ = Command::new("/usr/bin/open").args(["-g", "-n"]).arg(app.join(panel)).status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_around_a_nested_program_is_found() {
        let app = Path::new("/Applications/x.app");
        for inside in ["Contents/Helpers/x.app", "Contents/Library/LoginItems/x panel.app"] {
            assert_eq!(outer_of(&app.join(inside)).as_deref(), Some(app));
        }
        assert_eq!(outer_of(app), None);
    }

    #[test]
    fn the_answers_survive_the_trip() {
        for state in [LoginState::Off, LoginState::On, LoginState::NeedsApproval] {
            assert_eq!(LoginState::from_word(state.word()), Some(state));
        }
        assert_eq!(LoginState::from_word(""), None);
    }
}
