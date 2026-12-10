//! When the open panel closes by itself. This is the decision only, with no window or
//! operating system in it, so macOS and Windows follow the same rules and the rules can be
//! tested.
//!
//! The panel closes when the user clicks anywhere outside it (another program, the desktop,
//! another menu bar or tray item) or switches to another program. Closing only hides the
//! window: recording, clipboard watching and every utility carry on.
//!
//! Three things must not close it:
//! - **Its own activity.** A file chooser, alert or menu opened from the panel briefly
//!   changes which program or window is active; the code says so with [`Guard::modal_began`]
//!   and [`Guard::modal_ended`].
//! - **Its own showing.** Appearing in front of a program can be followed at once by an
//!   activation change, so those are ignored for a moment after [`Guard::shown`].
//! - **The click that closed it.** On Windows the tray click that follows losing focus
//!   would show the panel again; [`Guard::toggle`] ignores it.
//!
//! Times are seconds from any steady clock, passed in by the caller.

#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

/// Activation changes this soon after the panel appears are not the user leaving.
pub const SHOW_GRACE: f64 = 0.5;
/// After a file chooser, alert or menu closes, macOS hands activation back to the program
/// that was in front; that is not the user leaving either.
pub const MODAL_GRACE: f64 = 0.6;
/// A tray click this soon after the panel closed by losing focus is the click that closed it.
pub const REOPEN_GUARD: f64 = 0.3;

/// Seconds on a steady clock, for the times passed to [`Guard`].
pub fn now() -> f64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Something that happened outside the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A mouse button went down in another program or on the desktop. `own_icon` is true
    /// for the panel's own menu bar or tray icon, which toggles the panel by itself.
    Click { own_icon: bool },
    /// Another program became the one in front (Cmd-Tab, a Space switch, a click on a
    /// window). `own_program` is true when it is this program, such as for a file chooser.
    Activated { own_program: bool },
}

/// How the panel was last closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    /// By the user through the panel itself (Esc, Cmd-W, its icon, its shortcut).
    Asked,
    /// By clicking elsewhere or switching away.
    Left,
    /// By choosing a history entry to paste into the program that was in use.
    Pasting,
}

/// What a press of the icon or shortcut should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    Show,
    Hide,
    /// The press that closed the panel; nothing more to do.
    Ignore,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Guard {
    shown_at: Option<f64>,
    modal_depth: u32,
    modal_ended_at: Option<f64>,
    closed: Option<(f64, Closed)>,
}

impl Guard {
    pub const fn new() -> Guard {
        Guard { shown_at: None, modal_depth: 0, modal_ended_at: None, closed: None }
    }

    /// The panel appeared (or was brought forward).
    pub fn shown(&mut self, now: f64) {
        self.shown_at = Some(now);
    }

    /// The panel went away, and why.
    pub fn hidden(&mut self, now: f64, how: Closed) {
        self.closed = Some((now, how));
    }

    /// A file chooser, alert, menu or picker is open. These nest.
    pub fn modal_began(&mut self) {
        self.modal_depth += 1;
    }

    pub fn modal_ended(&mut self, now: f64) {
        self.modal_depth = self.modal_depth.saturating_sub(1);
        self.modal_ended_at = Some(now);
    }

    pub fn modal(&self) -> bool {
        self.modal_depth > 0
    }

    /// Whether an open panel should close because of `event`.
    pub fn should_dismiss(&self, event: Event, now: f64) -> bool {
        if self.modal() {
            return false;
        }
        match event {
            Event::Click { own_icon } => !own_icon,
            Event::Activated { own_program } => {
                !own_program
                    && !within(self.shown_at, now, SHOW_GRACE)
                    && !within(self.modal_ended_at, now, MODAL_GRACE)
            }
        }
    }

    /// What pressing the icon or a shortcut does. `pointer` is true for the icon (a click),
    /// false for a keyboard shortcut.
    pub fn toggle(&self, visible: bool, pointer: bool, now: f64) -> Toggle {
        if visible {
            Toggle::Hide
        } else if pointer && self.closed.is_some_and(|(at, how)| how == Closed::Left && now - at < REOPEN_GUARD) {
            Toggle::Ignore
        } else {
            Toggle::Show
        }
    }
}

fn within(since: Option<f64>, now: f64, span: f64) -> bool {
    since.is_some_and(|at| now - at < span)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTHER: Event = Event::Activated { own_program: false };
    const CLICK: Event = Event::Click { own_icon: false };

    #[test]
    fn leaving_closes_it() {
        let mut guard = Guard::new();
        guard.shown(0.0);
        assert!(guard.should_dismiss(CLICK, 0.1));
        assert!(guard.should_dismiss(OTHER, 1.0));
    }

    #[test]
    fn the_own_icon_is_left_to_the_toggle() {
        let guard = Guard::new();
        assert!(!guard.should_dismiss(Event::Click { own_icon: true }, 5.0));
    }

    #[test]
    fn activation_right_after_showing_is_ignored() {
        let mut guard = Guard::new();
        guard.shown(10.0);
        assert!(!guard.should_dismiss(OTHER, 10.2));
        assert!(guard.should_dismiss(OTHER, 10.0 + SHOW_GRACE + 0.01));
        // Showing again (a tab change) renews the grace.
        guard.shown(20.0);
        assert!(!guard.should_dismiss(OTHER, 20.3));
    }

    #[test]
    fn its_own_program_becoming_active_is_not_leaving() {
        let guard = Guard::new();
        assert!(!guard.should_dismiss(Event::Activated { own_program: true }, 100.0));
    }

    #[test]
    fn nothing_closes_it_while_a_chooser_or_menu_is_open() {
        let mut guard = Guard::new();
        guard.shown(0.0);
        guard.modal_began();
        assert!(!guard.should_dismiss(CLICK, 5.0));
        assert!(!guard.should_dismiss(OTHER, 5.0));
        // Nested: a menu inside a chooser.
        guard.modal_began();
        guard.modal_ended(6.0);
        assert!(guard.modal());
        guard.modal_ended(7.0);
        assert!(!guard.modal());
    }

    #[test]
    fn the_program_handed_back_to_after_a_chooser_is_not_leaving() {
        let mut guard = Guard::new();
        guard.shown(0.0);
        guard.modal_began();
        guard.modal_ended(10.0);
        assert!(!guard.should_dismiss(OTHER, 10.2));
        // A real click is never held back by this.
        assert!(guard.should_dismiss(CLICK, 10.2));
        assert!(guard.should_dismiss(OTHER, 10.0 + MODAL_GRACE + 0.01));
    }

    #[test]
    fn extra_ends_do_not_underflow() {
        let mut guard = Guard::new();
        guard.modal_ended(1.0);
        assert!(!guard.modal());
        guard.modal_began();
        assert!(guard.modal());
    }

    #[test]
    fn the_icon_toggles() {
        let guard = Guard::new();
        assert_eq!(guard.toggle(false, true, 1.0), Toggle::Show);
        assert_eq!(guard.toggle(true, true, 2.0), Toggle::Hide);
        assert_eq!(guard.toggle(true, false, 2.0), Toggle::Hide);
    }

    #[test]
    fn the_click_that_closed_it_does_not_reopen_it() {
        let mut guard = Guard::new();
        guard.hidden(5.0, Closed::Left);
        assert_eq!(guard.toggle(false, true, 5.1), Toggle::Ignore);
        assert_eq!(guard.toggle(false, true, 5.0 + REOPEN_GUARD + 0.01), Toggle::Show);
        // A shortcut is a deliberate press, not that click.
        assert_eq!(guard.toggle(false, false, 5.1), Toggle::Show);
    }

    #[test]
    fn after_a_paste_it_opens_again_at_once() {
        let mut guard = Guard::new();
        guard.hidden(5.0, Closed::Pasting);
        assert_eq!(guard.toggle(false, true, 5.05), Toggle::Show);
    }

    #[test]
    fn closing_it_on_purpose_allows_opening_again_at_once() {
        let mut guard = Guard::new();
        guard.hidden(5.0, Closed::Asked);
        assert_eq!(guard.toggle(false, true, 5.05), Toggle::Show);
    }
}
