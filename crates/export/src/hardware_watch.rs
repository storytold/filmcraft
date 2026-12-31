//! What an export tells its hardware encoder while it waits for the hardware: that the export was cancelled
//! ([`with_cancel`]). And that the hardware stopped answering ([`note_hardware_silent`], [`HARDWARE_SILENT`]).

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The error of an export whose hardware encoder stopped answering.
pub const HARDWARE_SILENT: &str = "The Mac's video encoder stopped answering. Restart the Mac before using hardware encoding again.";

/// The error of an export that asks for the encoder while a cancelled export's call to it is still out.
pub const HARDWARE_BUSY: &str = "The Mac's video encoder has not answered the cancelled export yet. Wait half a minute and export again.";

static SILENT: AtomicBool = AtomicBool::new(false);

/// The computer's hardware encoder stopped answering, in this run or before it in the same boot.
pub fn note_hardware_silent() {
    SILENT.store(true, Ordering::SeqCst);
}

/// Whether [`note_hardware_silent`] was told.
pub fn hardware_silent() -> bool {
    SILENT.load(Ordering::SeqCst)
}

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
