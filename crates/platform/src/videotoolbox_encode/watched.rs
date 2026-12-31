//! The watchdog of the hardware encoder's calls.
//!
//! A hung encoder returns from no call: `VTCompressionSessionEncodeFrame` and `CompleteFrames` never come back, and a
//! new session on the same hardware makes it worse. So a session lives on a thread of its own ([`Watched`]), every use
//! of it is a job sent there, and the caller waits for the answer for a bounded time and hears a cancel meanwhile. A
//! session that did not answer is never touched again: its thread keeps it (dropping it would call into the hung
//! encoder), and [`Health`] refuses every later session, also after the app is started again ([`super::marker`]). Nothing
//! here joins such a thread, so quitting does not wait for it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How long one job waits for its answer. A normal picture takes milliseconds; the first call may load the encoder.
pub(super) const LIMITS: Limits = Limits { answer: Duration::from_secs(20), grace: Duration::from_millis(500) };

#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    /// Time awake without an answer after which the encoder has stopped answering.
    pub(super) answer: Duration,
    /// Time a cancelled caller still waits for an answer that is on its way.
    pub(super) grace: Duration,
}

/// What this process knows of the hardware behind the sessions. One for the app; the tests make their own.
pub(super) struct Health {
    hung: AtomicBool,
    /// Jobs whose caller was cancelled and that have not answered yet.
    unanswered: AtomicUsize,
    /// Told once, when the encoder has stopped answering.
    tell: fn(),
}

/// The app's.
pub(super) static HARDWARE: Health = Health::new(super::encoder_hung);

impl Health {
    pub(super) const fn new(tell: fn()) -> Health {
        Health { hung: AtomicBool::new(false), unanswered: AtomicUsize::new(0), tell }
    }

    /// Whether a job went without an answer for the whole limit. It stays so until the Mac is restarted
    /// ([`super::marker`]).
    pub(super) fn hung(&self) -> bool {
        self.hung.load(Ordering::SeqCst)
    }

    /// Whether a new session must not be opened now: the encoder stopped answering, or a job of a cancelled export is
    /// still out and it is not yet known whether it will.
    pub(super) fn refuses(&self) -> bool {
        self.hung() || self.unanswered.load(Ordering::SeqCst) > 0
    }

    pub(super) fn trip(&self) {
        if !self.hung.swap(true, Ordering::SeqCst) {
            log::error!("the hardware video encoder stopped answering: no further hardware session until the Mac is restarted");
            (self.tell)();
        }
    }
}

/// Why there is no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Silent {
    Hung,
    Cancelled,
    /// No session is opened while the job of a cancelled export is still out.
    Busy,
    /// The session's thread ended (a panic on it).
    Gone,
}

type Job<T> = Box<dyn FnOnce(&mut Option<T>) + Send>;

/// A `T` on a thread of its own. `T` is made, used and dropped there and needs not be [`Send`].
pub(super) struct Watched<T: 'static> {
    jobs: Option<Sender<Job<T>>>,
    /// The thread keeps its `T` for good instead of dropping it.
    leak: Arc<AtomicBool>,
    health: &'static Health,
    limits: Limits,
    /// The cancel of the export that used it last: it is also heard while the session is closed.
    cancel: Option<Arc<AtomicBool>>,
}

impl<T: 'static> Watched<T> {
    /// A thread with nothing on it yet, or `None` where no hardware session may be opened ([`Health::refuses`]).
    pub(super) fn start(health: &'static Health, limits: Limits) -> Result<Watched<T>, Silent> {
        if health.refuses() {
            return Err(if health.hung() { Silent::Hung } else { Silent::Busy });
        }
        let (jobs, inbox) = mpsc::channel::<Job<T>>();
        let leak = Arc::new(AtomicBool::new(false));
        let keep = leak.clone();
        std::thread::Builder::new()
            .name("filmcraft-hw-encoder".into())
            .spawn(move || {
                let mut value: Option<T> = None;
                for job in inbox {
                    job(&mut value);
                }
                if keep.load(Ordering::SeqCst) || health.hung() {
                    std::mem::forget(value);
                }
            })
            .map_err(|why| {
                log::warn!("no thread for the hardware encoder: {why}");
                Silent::Gone
            })?;
        Ok(Watched { jobs: Some(jobs), leak, health, limits, cancel: None })
    }

    /// Run `job` on the session's thread and wait for what it returns. After an error the `Watched` is spent: every
    /// later call fails at once.
    pub(super) fn call<R: Send + 'static>(&mut self, job: impl FnOnce(&mut Option<T>) -> R + Send + 'static) -> Result<R, Silent> {
        if let Some(cancel) = filmcraft_export::current_cancel() {
            self.cancel = Some(cancel);
        }
        if self.health.hung() {
            self.give_up();
            return Err(Silent::Hung);
        }
        let jobs = self.jobs.as_ref().ok_or(Silent::Hung)?;
        let (reply, answer) = mpsc::sync_channel(1);
        jobs.send(Box::new(move |value| {
            let _ = reply.send(job(value));
        }))
        .map_err(|_| Silent::Gone)?;
        let mut waited = Duration::ZERO;
        let why = match wait(&answer, self.health, self.limits, self.cancel.as_deref(), &mut waited) {
            Ok(answer) => return Ok(answer),
            Err(why) => why,
        };
        match why {
            // the job may still answer: somebody has to see whether it does
            Silent::Cancelled => self.watch_on(answer, waited),
            Silent::Hung | Silent::Busy | Silent::Gone => self.give_up(),
        }
        Err(why)
    }

    /// Test only: keep the session's thread busy until `until` is told or dropped.
    #[cfg(test)]
    pub(super) fn stall(&self, until: Receiver<()>) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Box::new(move |_| {
                let _ = until.recv();
            }));
        }
    }

    /// Never use the session again. Its thread ends once the job it is on returns, if it ever does.
    fn give_up(&mut self) {
        if self.health.hung() {
            self.leak.store(true, Ordering::SeqCst);
        }
        self.jobs = None;
    }

    /// Go on waiting for the job of a cancelled caller, on a thread of its own. Answered: the session's thread closes it
    /// and sessions may open again. Not answered within the limit: the encoder has stopped answering.
    fn watch_on<R: Send + 'static>(&mut self, answer: Receiver<R>, mut waited: Duration) {
        let (health, limits, leak) = (self.health, self.limits, self.leak.clone());
        health.unanswered.fetch_add(1, Ordering::SeqCst);
        // the sender is kept until the answer is in, so that the thread does not end, and drop its value, before it is
        // known whether to keep it
        let jobs = self.jobs.take();
        let spawned = std::thread::Builder::new().name("filmcraft-hw-watch".into()).spawn(move || {
            if matches!(wait(&answer, health, limits, None, &mut waited), Err(Silent::Hung)) {
                leak.store(true, Ordering::SeqCst);
            }
            health.unanswered.fetch_sub(1, Ordering::SeqCst);
            drop(jobs);
        });
        if let Err(why) = spawned {
            log::warn!("no thread to watch the hardware encoder: {why}");
            self.health.trip();
            self.leak.store(true, Ordering::SeqCst);
        }
    }
}

/// The answer of a job, or why none is waited for any longer. `waited` counts time awake: every slice of the wait counts
/// for no more than twice its length, so a computer that slept, or a process that was stopped, is not taken for a silent
/// encoder.
fn wait<R>(answer: &Receiver<R>, health: &Health, limits: Limits, cancel: Option<&AtomicBool>, waited: &mut Duration) -> Result<R, Silent> {
    let slice = (limits.grace / 4).max(Duration::from_millis(1));
    loop {
        let started = Instant::now();
        match answer.recv_timeout(slice) {
            Ok(answer) => return Ok(answer),
            Err(RecvTimeoutError::Disconnected) => return Err(Silent::Gone),
            Err(RecvTimeoutError::Timeout) => {}
        }
        *waited += started.elapsed().min(slice * 2);
        if *waited >= limits.answer {
            health.trip();
        }
        if health.hung() {
            return Err(Silent::Hung);
        }
        if *waited >= limits.grace && cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(Silent::Cancelled);
        }
    }
}

impl<T: 'static> Drop for Watched<T> {
    fn drop(&mut self) {
        // close the session and wait for that, so that it is gone before the next one opens
        if self.jobs.is_some() && !self.health.hung() {
            let _ = self.call(|value| drop(value.take()));
        }
    }
}
