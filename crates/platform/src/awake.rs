//! Keeps the Mac from idle sleep while something is exported (`filmcraft_export::register_awake_hook`).
//!
//! The activity the app holds for its whole life against App Nap allows idle sleep on purpose. This one does not. The
//! display may still sleep. A closed lid, a forced restart and a power cut are not prevented.

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// The token of one activity, which ends when this is dropped.
struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

// SAFETY: the token is an opaque object that is only ever handed back to `NSProcessInfo`, which may be used from any
// thread; nothing is read or written through it, so it may be dropped on another thread than the one that made it.
unsafe impl Send for Activity {}

impl Drop for Activity {
    fn drop(&mut self) {
        // SAFETY: the token is the one `beginActivityWithOptions_reason` returned, and it is ended once, here.
        unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
    }
}

/// Hold the Mac awake, saying `reason`, until the guard is dropped.
pub fn hold(reason: &str) -> Box<dyn Send> {
    let reason = NSString::from_str(reason);
    Box::new(Activity(NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiated, &reason)))
}
