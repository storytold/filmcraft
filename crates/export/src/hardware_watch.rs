//! What an export tells its hardware encoder while it waits for the hardware: that the export was cancelled
//! ([`with_cancel`]). And what the export says when that hardware stops answering ([`HARDWARE_SILENT`]).

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The error of an export whose hardware encoder stopped answering.
pub const HARDWARE_SILENT: &str = "The Mac's video encoder stopped answering. Restart the Mac before using hardware encoding again.";

thread_local! {
    static CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Puts the outer flag back, also when the work panics.
struct Outer(Option<Arc<AtomicBool>>);

impl Drop for Outer {
    fn drop(&mut self) {
        CANCEL.set(self.0.take());
    }
}

/// Run `work` as part of the export that `cancel` cancels: an encoder called on this thread inside it gives up its wait
/// for the hardware when the flag is set ([`current_cancel`]).
pub fn with_cancel<R>(cancel: Arc<AtomicBool>, work: impl FnOnce() -> R) -> R {
    let _outer = Outer(CANCEL.replace(Some(cancel)));
    work()
}

/// The cancel flag of the export this thread is working for.
pub fn current_cancel() -> Option<Arc<AtomicBool>> {
    CANCEL.with_borrow(Clone::clone)
}
