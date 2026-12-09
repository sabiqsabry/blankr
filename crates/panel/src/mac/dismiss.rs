//! Hearing about clicks made in other programs, so the open panel can close. (Switching
//! programs is heard through the workspace notification in `mod.rs`; the rules for both
//! are in `crate::dismissal`.)

use std::cell::RefCell;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask};
use objc2_foundation::{NSPoint, NSRect};

/// Watches for clicks made in other programs, only while the panel is open. Watching
/// mouse buttons needs no permission and changes nothing about where the click goes;
/// clicks on this program's own windows (the panel, its menus, its pickers) are not
/// reported.
#[derive(Default)]
pub struct Watcher(RefCell<Option<Retained<AnyObject>>>);

impl Watcher {
    pub fn start(&self, clicked: impl Fn(NSPoint) + 'static) {
        if self.0.borrow().is_some() {
            return;
        }
        let block = RcBlock::new(move |_: NonNull<NSEvent>| clicked(NSEvent::mouseLocation()));
        let buttons = NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;
        *self.0.borrow_mut() = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(buttons, &block);
    }

    pub fn stop(&self) {
        if let Some(monitor) = self.0.borrow_mut().take() {
            // SAFETY: the object AppKit returned when watching began, removed once.
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
    }
}

pub fn within(point: NSPoint, area: NSRect) -> bool {
    point.x >= area.origin.x
        && point.x <= area.origin.x + area.size.width
        && point.y >= area.origin.y
        && point.y <= area.origin.y + area.size.height
}

#[cfg(test)]
mod tests {
    use super::*;
    use blankr_ui::mac::rect;

    #[test]
    fn the_icon_is_told_apart_from_its_neighbors() {
        let icon = rect(1000.0, 924.0, 30.0, 32.0);
        assert!(within(NSPoint::new(1015.0, 940.0), icon));
        assert!(!within(NSPoint::new(1040.0, 940.0), icon));
    }
}
