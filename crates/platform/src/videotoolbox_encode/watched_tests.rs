//! The watchdog against a made-up encoder that never answers. No hardware session is opened here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use super::watched::{Health, Limits, Silent, Watched};

const SHORT: Limits = Limits { answer: Duration::from_millis(300), grace: Duration::from_millis(100) };
const LONG: Limits = Limits { answer: Duration::from_secs(30), grace: Duration::from_millis(100) };

fn health() -> &'static Health {
    Box::leak(Box::new(Health::new(|| {})))
}

/// The made-up session: says when it is dropped.
struct Session(Arc<AtomicBool>);

impl Drop for Session {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A watched session and whether it has been dropped.
fn session(health: &'static Health, limits: Limits) -> (Watched<Session>, Arc<AtomicBool>) {
    let dropped = Arc::new(AtomicBool::new(false));
    let mut watched = Watched::<Session>::start(health, limits).expect("a thread");
    let flag = dropped.clone();
    watched.call(move |value| *value = Some(Session(flag))).expect("it answers");
    (watched, dropped)
}

/// A call into the made-up encoder that returns when `release` is dropped or sent to.
fn stuck(release: mpsc::Receiver<()>) -> impl FnOnce(&mut Option<Session>) + Send {
    move |_| {
        let _ = release.recv();
    }
}

/// `work` on a thread, so that a wait that never ends fails the test instead of stopping it.
fn within<R: Send + 'static>(seconds: u64, work: impl FnOnce() -> R + Send + 'static) -> R {
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tell.send(work());
    });
    told.recv_timeout(Duration::from_secs(seconds)).expect("the wait did not end")
}

fn settled(until: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    while !until() && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    until()
}

#[test]
fn an_encoder_that_never_answers_ends_the_call_and_every_later_session() {
    let health = health();
    let (mut watched, dropped) = session(health, SHORT);
    let (release, waits) = mpsc::channel();
    let (watched, answer) = within(5, move || {
        let answer = watched.call(stuck(waits));
        (watched, answer)
    });
    assert_eq!(answer, Err(Silent::Hung));
    assert!(health.hung() && health.refuses());

    // a later export of the same process opens nothing
    assert!(matches!(Watched::<Session>::start(health, SHORT), Err(Silent::Hung)));

    // nothing waits for the hung one: not a second call, not dropping it
    let started = Instant::now();
    within(5, move || {
        let mut watched = watched;
        assert_eq!(watched.call(|_| ()), Err(Silent::Hung));
        drop(watched);
    });
    assert!(started.elapsed() < Duration::from_millis(250), "{:?}", started.elapsed());
    // the call returns after all: the session is still not dropped, for that would call into the encoder
    drop(release);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!dropped.load(Ordering::SeqCst));
}

#[test]
fn another_session_of_a_hung_encoder_is_not_called_again() {
    let health = health();
    let (mut idle, dropped) = session(health, SHORT);
    let (mut hung, _) = session(health, SHORT);
    let (_release, waits) = mpsc::channel();
    assert_eq!(within(5, move || hung.call(stuck(waits))), Err(Silent::Hung));
    let reached = Arc::new(Mutex::new(false));
    let flag = reached.clone();
    assert_eq!(idle.call(move |_| *flag.lock().unwrap() = true), Err(Silent::Hung));
    drop(idle);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!*reached.lock().unwrap() && !dropped.load(Ordering::SeqCst));
}

#[test]
fn cancel_ends_the_wait_and_an_encoder_that_answers_after_all_is_used_again() {
    let health = health();
    let (mut watched, dropped) = session(health, LONG);
    let (release, waits) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let press = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        flag.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let answer = within(5, move || filmcraft_export::with_cancel(cancel, || watched.call(stuck(waits))));
    assert_eq!(answer, Err(Silent::Cancelled));
    assert!(started.elapsed() < Duration::from_millis(1200), "{:?}", started.elapsed());
    press.join().unwrap();
    assert!(!health.hung());
    assert!(matches!(Watched::<Session>::start(health, LONG), Err(Silent::Busy)), "no new session while the job is out");
    drop(release);
    assert!(settled(|| !health.refuses()), "it answered: sessions may open again");
    assert!(settled(|| dropped.load(Ordering::SeqCst)), "and the old one is closed");
}

#[test]
fn a_cancelled_job_that_never_answers_counts_as_hung() {
    let health = health();
    let (mut watched, dropped) = session(health, SHORT);
    let (_release, waits) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(true));
    let limits_grace_first = within(5, move || filmcraft_export::with_cancel(cancel, || watched.call(stuck(waits))));
    assert_eq!(limits_grace_first, Err(Silent::Cancelled));
    assert!(settled(|| health.hung()));
    assert!(!dropped.load(Ordering::SeqCst));
}

#[test]
fn closing_a_session_that_answers_waits_for_it() {
    let (watched, dropped) = session(health(), LONG);
    drop(watched);
    assert!(dropped.load(Ordering::SeqCst));
}
