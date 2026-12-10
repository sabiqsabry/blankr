//! Tells the App Manager when the Mac runs short of memory, so it can let go of what it
//! only keeps for speed. A kernel notification: nothing runs until the pressure changes.

use block2::RcBlock;
use dispatch2::{
    _dispatch_source_type_memorypressure, DispatchObject, DispatchQueue, DispatchRetained, DispatchSource,
    dispatch_source_memorypressure_flags_t as Flags,
};

/// Calls `on_pressure` on the main thread each time the system reports Warning or Critical.
/// Keep the result for as long as the notice is wanted.
pub fn watch(on_pressure: impl Fn() + 'static) -> DispatchRetained<DispatchSource> {
    let mask = (Flags::DISPATCH_MEMORYPRESSURE_WARN.0 | Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0) as usize;
    let main = DispatchQueue::main();
    // SAFETY: the type is the system's own constant; the handle is unused for this type.
    let source = unsafe {
        DispatchSource::new(std::ptr::addr_of!(_dispatch_source_type_memorypressure).cast_mut(), 0, mask, Some(main))
    };
    let block = RcBlock::new(on_pressure);
    // SAFETY: the source copies the block; it runs on the main queue, where it was made.
    unsafe { source.set_event_handler_with_block(RcBlock::as_ptr(&block)) };
    source.activate();
    source
}
