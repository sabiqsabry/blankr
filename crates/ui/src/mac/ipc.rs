//! Short messages between the editor and the helper, via the distributed notification
//! center. They carry no document or clipboard data.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSDistributedNotificationCenter, NSNotification, NSOperationQueue, NSString};

use super::ns;

fn full_name(message: &str) -> Retained<NSString> {
    ns(&format!("{}.{message}", super::app_id()))
}

pub fn post(message: &str, value: &str) {
    let value = ns(value);
    // SAFETY: a string object and no user info, both allowed.
    unsafe {
        NSDistributedNotificationCenter::defaultCenter().postNotificationName_object_userInfo_deliverImmediately(
            &full_name(message),
            Some(&value),
            None,
            true,
        );
    }
}

/// Calls `handler` on the main thread for as long as the program runs.
pub fn observe(message: &str, handler: impl Fn(String) + 'static) {
    listen(&full_name(message), handler);
}

/// The same for a notification the system itself posts, such as
/// `AppleInterfaceThemeChangedNotification`, whose name is not this app's.
pub fn observe_system(name: &str, handler: impl Fn() + 'static) {
    listen(&ns(name), move |_| handler());
}

fn listen(name: &NSString, handler: impl Fn(String) + 'static) {
    let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
        // SAFETY: the center passes a valid notification.
        let object: Option<Retained<AnyObject>> = unsafe { notification.as_ref() }.object();
        let value = object.and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string());
        handler(value.unwrap_or_default());
    });
    // SAFETY: delivered on the main queue, so the handler stays on the main thread.
    let token = unsafe {
        NSDistributedNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(name),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &block,
        )
    };
    // The observer lives as long as the program.
    std::mem::forget(token);
}
