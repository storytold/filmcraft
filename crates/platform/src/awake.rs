//! Keeps the Mac from idle sleep while something is exported (`filmcraft_export::register_awake_hook`).
//!
//! The activity the app holds for its whole life against App Nap allows idle sleep on purpose. This one does not. The
//! display may still sleep. A closed lid, a forced restart and a power cut are not prevented.
//!
//! The system's token may not move between threads, so each hold has a small thread of its own that begins the activity
//! and drops the token again, which ends it.

use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;

use objc2::rc::autoreleasepool;
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// One hold. Dropping it closes the channel its thread waits on, and returns once the activity has ended.
struct Hold {
    release: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.release = None;
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            log::warn!("the thread that kept the Mac awake panicked");
        }
    }
}

/// Hold the Mac awake, saying `reason`, until the guard is dropped.
pub fn hold(reason: &str) -> Box<dyn Send> {
    let (release, released) = channel::<()>();
    let (held, holding) = channel::<()>();
    let reason = reason.to_string();
    let thread = std::thread::Builder::new().name("filmcraft-awake".into()).spawn(move || {
        autoreleasepool(|_| {
            let reason = NSString::from_str(&reason);
            let _token = NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiated, &reason);
            // The receiver waits for this; `released` ends with an error when the guard is dropped.
            let _ = held.send(());
            let _ = released.recv();
        });
    });
    match thread {
        Ok(thread) => {
            // an error means the thread ended before it held anything: there is nothing to wait for
            let _ = holding.recv();
            Box::new(Hold { release: Some(release), thread: Some(thread) })
        }
        Err(e) => {
            log::warn!("the Mac may sleep during this export: {e}");
            Box::new(())
        }
    }
}
