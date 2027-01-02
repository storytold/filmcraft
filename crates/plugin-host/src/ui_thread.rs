//! One thread that owns the calls a plug-in format reserves for the host's UI (main) thread:
//! loading, initialising, configuring, activating and shutting plug-ins down. The renderer's
//! threads hand those calls over and wait; processing stays on them.

#[cfg(target_os = "linux")]
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;

type Job = Box<dyn FnOnce() + Send>;

struct Ui {
    jobs: Mutex<Sender<Job>>,
    id: ThreadId,
}

fn ui(name: &'static str, cell: &'static OnceLock<Option<Ui>>) -> Option<&'static Ui> {
    cell.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || run_jobs(&rx)).ok()?;
        Some(Ui { jobs: Mutex::new(tx), id: thread.thread().id() })
    })
    .as_ref()
}

/// The thread's loop: jobs as they come and, while it has editor windows, their ticks between.
fn run_jobs(rx: &Receiver<Job>) {
    loop {
        #[cfg(target_os = "linux")]
        if crate::editor::any() {
            match rx.recv_timeout(crate::editor::TICK) {
                Ok(job) => job(),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            crate::editor::tick_all();
            continue;
        }
        let Ok(job) = rx.recv() else { return };
        job();
    }
}

/// A UI thread of its own, started on first use.
pub(crate) struct UiThread {
    name: &'static str,
    cell: OnceLock<Option<Ui>>,
}

impl UiThread {
    pub(crate) const fn new(name: &'static str) -> UiThread {
        UiThread { name, cell: OnceLock::new() }
    }

    /// Queues `job` on this UI thread without waiting for it (at once when already there).
    #[cfg(target_os = "linux")]
    pub(crate) fn post(&'static self, job: Job) {
        let Some(ui) = ui(self.name, &self.cell) else { return };
        if std::thread::current().id() == ui.id {
            job();
            return;
        }
        // a send fails only once the thread is gone, with nothing left to do for it
        let _ = ui.jobs.lock().unwrap_or_else(|e| e.into_inner()).send(job);
    }

    /// Runs `f` on this UI thread and waits for its result (`None` when the thread could not be
    /// started or `f` panicked). Called from the UI thread itself, `f` runs right away.
    pub(crate) fn run<R: Send + 'static>(&'static self, f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
        let ui = ui(self.name, &self.cell)?;
        if std::thread::current().id() == ui.id {
            return std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
        }
        let (tx, rx) = sync_channel(1);
        let job: Job = Box::new(move || {
            if let Ok(r) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
                let _ = tx.send(r);
            }
        });
        ui.jobs.lock().unwrap_or_else(|e| e.into_inner()).send(job).ok()?;
        rx.recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static T: UiThread = UiThread::new("test-ui");

    #[test]
    fn jobs_run_on_one_thread_and_a_nested_call_does_not_wait_for_itself() {
        let a = T.run(|| std::thread::current().id()).unwrap();
        let b = std::thread::spawn(|| T.run(|| std::thread::current().id()).unwrap()).join().unwrap();
        assert_eq!(a, b);
        assert_ne!(a, std::thread::current().id());
        assert_eq!(T.run(|| T.run(|| 7)).flatten(), Some(7));
        assert_eq!(T.run(|| -> u8 { panic!("a plug-in panicked") }), None, "a panic is no result");
        assert_eq!(T.run(|| 1), Some(1), "and the thread goes on");
    }
}
