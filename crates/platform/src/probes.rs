//! The threads that ask ahead of time which hardware encoders work
//! ([`warm_encoder_probes`](crate::warm_encoder_probes)), kept so that a program can wait for them
//! before it exits.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};

static STARTED: AtomicBool = AtomicBool::new(false);
static THREADS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// Run `probe` on a thread of its own named `name`.
pub(crate) fn spawn(name: &str, probe: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    let thread = Builder::new().name(name.into()).spawn(probe)?;
    STARTED.store(true, Ordering::Relaxed);
    THREADS.lock().unwrap_or_else(PoisonError::into_inner).push(thread);
    Ok(())
}

/// Whether a probe was started ahead of time in this process.
pub fn started() -> bool {
    STARTED.load(Ordering::Relaxed)
}

/// Wait until every probe started ahead of time has ended, at most `limit`; false if one still runs
/// then. Call it before the process exits: the exit ends the other threads where they stand, and a
/// graphics driver whose call was cut off so can wait for it forever in its own exit handler.
/// One waiter at a time: a second one that calls meanwhile returns at once.
pub fn wait(limit: Duration) -> bool {
    let end = Instant::now() + limit;
    let mut threads = std::mem::take(&mut *THREADS.lock().unwrap_or_else(PoisonError::into_inner));
    loop {
        let (ended, running): (Vec<_>, Vec<_>) = threads.into_iter().partition(JoinHandle::is_finished);
        for thread in ended {
            // a probe that panicked has ended too
            let _ = thread.join();
        }
        if running.is_empty() {
            return true;
        }
        if Instant::now() >= end {
            log::warn!("{} hardware encoder probe(s) still running", running.len());
            THREADS.lock().unwrap_or_else(PoisonError::into_inner).extend(running);
            return false;
        }
        threads = running;
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_ends_with_the_probe_or_at_the_limit() {
        let (go, held) = std::sync::mpsc::channel::<()>();
        spawn("held-probe", move || {
            let _ = held.recv();
        })
        .unwrap();
        assert!(!wait(Duration::ZERO), "the probe runs: the limit ends the wait");
        assert!(!wait(Duration::ZERO), "and the next wait still knows of it");
        drop(go);
        assert!(wait(Duration::from_secs(60)), "the probe ended");
        assert!(wait(Duration::ZERO), "nothing is left to wait for");
    }
}
