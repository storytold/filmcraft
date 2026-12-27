//! Bluetooth outputs: wake the headphones before the first sound, and keep them awake for a while.
//!
//! Headphones on Bluetooth sleep while nothing plays. The link takes most of a second to wake, and
//! what is sent meanwhile is lost: a short sound was never heard at all. So a stream on a sleeping
//! link plays silence for [`WAKE`] before its mixer (and the clock) starts, and once a playback or
//! scrub stream closes a silent one keeps the link awake for [`KEEP`]. Then the headphones are free
//! again, for a phone they are also paired with. Other outputs have no [`Gate`] and are not touched.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use filmcraft_engine::settings::AudioHardwarePrefs;

/// The silence a sleeping link is woken with.
pub(crate) const WAKE: Duration = Duration::from_millis(800);
/// How much longer than [`WAKE`] a stream may take to its first sound before nobody waits for it.
const WAKE_GRACE: Duration = Duration::from_secs(2);
/// How long the link stays awake after the last stream on it closed.
const KEEP: Duration = Duration::from_secs(30);
/// Without a device callback for this long, the link counts as asleep.
pub(crate) const GAP: Duration = Duration::from_millis(500);

/// Whether a CoreAudio device UID is a Bluetooth output's: the headphones' address, then `:output`
/// (`AA-BB-CC-DD-EE-FF:output`). cpal does not report the transport type, and asking CoreAudio for
/// it needs `unsafe`, which ADR 0001 keeps away from audio output.
pub(crate) fn is_bluetooth_uid(uid: &str) -> bool {
    let Some(address) = uid.strip_suffix(":output") else { return false };
    let mut parts = 0;
    address.split(['-', ':']).all(|part| {
        parts += 1;
        part.len() == 2 && part.bytes().all(|b| b.is_ascii_hexdigit())
    }) && parts == 6
}

/// Which output to keep awake.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Output {
    pub(crate) hw: AudioHardwarePrefs,
    pub(crate) document_rate: Option<u32>,
    pub(crate) uid: String,
}

/// The Bluetooth links of this Mac, shared by every stream: one stream's sound wakes its
/// headphones for the next one.
pub(crate) struct Link {
    epoch: Instant,
    headsets: Mutex<HashMap<String, Arc<Headset>>>,
    keeper: Sender<Output>,
}

impl Link {
    /// The links, with `open` opening the silent stream (on a thread of its own, which then owns it:
    /// `cpal::Stream` is `!Send`) and `alive` telling whether an open one still plays.
    pub(crate) fn new<S>(open: impl FnMut(&Output) -> Option<S> + Send + 'static, alive: impl Fn(&S) -> bool + Send + 'static) -> Self {
        Self::keeping(KEEP, open, alive)
    }

    fn keeping<S>(keep: Duration, open: impl FnMut(&Output) -> Option<S> + Send + 'static, alive: impl Fn(&S) -> bool + Send + 'static) -> Self {
        let (keeper, outputs) = channel();
        if let Err(e) = std::thread::Builder::new().name("filmcraft-wireless".into()).spawn(move || run_keeper(&outputs, keep, open, alive)) {
            log::warn!("the thread that keeps wireless headphones awake could not start: {e}");
        }
        Self { epoch: Instant::now(), headsets: Mutex::default(), keeper }
    }

    /// The gate of a stream that opens now on the headphones `uid`.
    pub(crate) fn gate(&self, uid: &str) -> Gate {
        self.gate_at(uid, self.epoch.elapsed())
    }

    /// [`gate`](Self::gate) for a stream that opens at `opened` after this link was made.
    pub(crate) fn gate_at(&self, uid: &str, opened: Duration) -> Gate {
        let headset = self.headsets.lock().unwrap_or_else(PoisonError::into_inner).entry(uid.to_owned()).or_default().clone();
        Gate { headset, epoch: self.epoch, opened, started: AtomicBool::new(false) }
    }

    /// Keep `output` awake for [`KEEP`] from now on.
    fn hold(&self, output: Output) {
        if self.keeper.send(output).is_err() {
            log::warn!("the thread that keeps wireless headphones awake is gone");
        }
    }
}

/// What one pair of headphones got from the streams on them.
#[derive(Default)]
struct Headset {
    /// When the running callbacks began and when the last one was, in µs since the link's epoch plus one; 0 = never.
    since: AtomicU64,
    last: AtomicU64,
}

impl Headset {
    /// A device callback runs at `now`. Returns whether the headphones already play what they get.
    fn tick(&self, now: Duration) -> bool {
        let at = stamp(now);
        if self.asleep(at) {
            self.since.store(at, Ordering::SeqCst);
        }
        self.last.store(at, Ordering::SeqCst);
        self.awake(now)
    }

    /// Whether sound sent at `now` is heard.
    fn awake(&self, now: Duration) -> bool {
        let at = stamp(now);
        !self.asleep(at) && at.saturating_sub(self.since.load(Ordering::SeqCst)) >= micros(WAKE)
    }

    fn asleep(&self, at: u64) -> bool {
        let last = self.last.load(Ordering::SeqCst);
        last == 0 || at.saturating_sub(last) > micros(GAP)
    }
}

/// Holds one stream back until its headphones are awake. Only the start waits: once the stream
/// has started, a late callback never silences it again. A [`release`](Gate::release)d gate does
/// not wait at all.
pub(crate) struct Gate {
    headset: Arc<Headset>,
    epoch: Instant,
    opened: Duration,
    started: AtomicBool,
}

impl Gate {
    pub(crate) fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    /// The stream plays at once: it continues something that already runs, and waiting would
    /// put it behind.
    pub(crate) fn release(&self) {
        self.started.store(true, Ordering::SeqCst);
    }

    /// The stream's callback runs at `now`. Returns whether it plays its sound, not silence.
    pub(crate) fn tick(&self, now: Duration) -> bool {
        // the headphones hear of every callback, also of a stream that no longer waits
        if self.headset.tick(now) {
            self.started.store(true, Ordering::SeqCst);
        }
        self.started.load(Ordering::SeqCst)
    }

    /// Whether the stream still waits for its headphones at `now`. Ends by itself: a device that
    /// never calls back is left to the UI's stall check.
    pub(crate) fn waking(&self, now: Duration) -> bool {
        !self.started.load(Ordering::SeqCst) && !self.headset.awake(now) && now.saturating_sub(self.opened) < WAKE + WAKE_GRACE
    }
}

/// An open stream that asks for its Bluetooth headphones to be kept awake when it closes.
pub(crate) struct Kept<S> {
    /// The request goes out first, so the silent stream opens while this one still closes.
    _keep: Option<KeepAwake>,
    _stream: S,
}

impl<S> Kept<S> {
    /// `stream` on `output`, or on an output that needs no waking (`None`).
    pub(crate) fn new(stream: S, link: &Arc<Link>, output: Option<Output>) -> Self {
        Self { _keep: output.map(|output| KeepAwake(link.clone(), output)), _stream: stream }
    }
}

struct KeepAwake(Arc<Link>, Output);

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.0.hold(self.1.clone());
    }
}

fn micros(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

fn stamp(now: Duration) -> u64 {
    micros(now).saturating_add(1)
}

/// The keeper thread: owns the silent stream and closes it `keep` after the last request.
fn run_keeper<S>(outputs: &Receiver<Output>, keep: Duration, mut open: impl FnMut(&Output) -> Option<S>, alive: impl Fn(&S) -> bool) {
    let mut held: Option<(S, Output)> = None;
    loop {
        let next = if held.is_some() { outputs.recv_timeout(keep) } else { outputs.recv().map_err(RecvTimeoutError::from) };
        match next {
            Ok(output) if held.as_ref().is_some_and(|(stream, current)| *current == output && alive(stream)) => {}
            Ok(output) => {
                // the old device, or a stream that died, is let go first
                drop(held.take());
                held = open(&output).map(|stream| (stream, output));
            }
            Err(RecvTimeoutError::Timeout) => held = None,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Times of device callbacks from `from` until just before they have woken the headphones, close
/// enough together that these do not fall asleep.
#[cfg(test)]
pub(crate) fn callbacks_until_awake(from: Duration) -> impl Iterator<Item = Duration> {
    let last = from + WAKE - Duration::from_millis(1);
    std::iter::successors(Some(from), |t| Some(*t + GAP / 2)).take_while(move |t| *t < last).chain([last])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn output(uid: &str) -> Output {
        Output { hw: AudioHardwarePrefs::default(), document_rate: None, uid: uid.into() }
    }

    #[test]
    fn only_a_bluetooth_address_is_a_bluetooth_output() {
        assert!(is_bluetooth_uid("AC-80-0A-12-34-EF:output"));
        assert!(is_bluetooth_uid("ac:80:0a:12:34:ef:output"));
        for other in ["BuiltInSpeakerDevice", "AC-80-0A-12-34-EF:input", "AC-80-0A-12-34:output", "AppleUSBAudioEngine:Maker:DAC:1:output", ":output", ""] {
            assert!(!is_bluetooth_uid(other), "{other}");
        }
    }

    #[test]
    fn headphones_wake_once_and_sleep_after_a_pause() {
        let link = Link::new(|_| None::<()>, |()| true);
        let gate = |at: Duration| link.gate_at("a", at);
        let first = gate(ms(0));
        for t in callbacks_until_awake(ms(0)) {
            assert!(!first.tick(t), "still waking at {t:?}");
        }
        assert!(first.tick(WAKE));
        let next = WAKE + GAP - ms(1);
        assert!(gate(next).tick(next), "another stream takes over within moments: still awake");
        // nothing was sent for longer: asleep, and they have to wake again
        let asleep = next + GAP + ms(1);
        let late = gate(asleep);
        for t in callbacks_until_awake(asleep) {
            assert!(!late.tick(t), "waking again at {t:?}");
        }
        let awake = asleep + WAKE;
        assert!(late.tick(awake));
        assert!(gate(awake).tick(awake), "the same headphones");
        assert!(!link.gate_at("b", awake).tick(awake), "other headphones are asleep");
    }

    /// The silent stream on the headphones used before still runs when others are chosen.
    #[test]
    fn a_stream_on_other_headphones_wakes_only_its_own() {
        let link = Link::new(|_| None::<()>, |()| true);
        let old = link.gate_at("a", ms(0));
        for t in callbacks_until_awake(ms(0)) {
            old.tick(t);
        }
        assert!(old.tick(WAKE));
        let new = link.gate_at("b", WAKE);
        // the first callback of the new stream comes a while after it opened
        let first = WAKE + GAP / 2;
        for t in callbacks_until_awake(first) {
            assert!(old.tick(t));
            assert!(!new.tick(t), "{:?} after their first callback the new headphones still wake", t - first);
        }
        assert!(new.tick(first + WAKE));
    }

    #[test]
    fn waiting_for_headphones_ends_by_itself() {
        let link = Link::new(|_| None::<()>, |()| true);
        let silent = link.gate_at("a", ms(100));
        let limit = ms(100) + WAKE + WAKE_GRACE;
        assert!(silent.waking(ms(100)), "just opened, no callback yet");
        assert!(silent.waking(limit - ms(1)));
        assert!(!silent.waking(limit), "a device that never calls back is not waited for");

        let started = link.gate_at("b", ms(0));
        for t in callbacks_until_awake(ms(0)) {
            started.tick(t);
            assert!(started.waking(t));
        }
        assert!(started.tick(WAKE));
        assert!(!started.waking(WAKE));
        assert!(!started.waking(WAKE + GAP + ms(1)), "a stream that played does not wait after a gap");

        let released = link.gate_at("c", ms(0));
        released.release();
        assert!(!released.waking(ms(0)) && released.tick(ms(0)), "a released stream plays at once");
    }

    /// A stand-in for the silent stream; `true` = it still plays.
    struct Silent(u32, Arc<AtomicBool>, Sender<(&'static str, u32)>);

    impl Drop for Silent {
        fn drop(&mut self) {
            let _ = self.2.send(("closed", self.0));
        }
    }

    /// A link whose silent streams report "opened" and "closed" with their number, and the flag
    /// that says they still play.
    fn fake_keeper(keep: Duration) -> (Arc<Link>, Receiver<(&'static str, u32)>, Arc<AtomicBool>) {
        let (log, events) = channel();
        let playing = Arc::new(AtomicBool::new(true));
        let alive = playing.clone();
        let mut opened = 0;
        let open = move |_: &Output| {
            opened += 1;
            let _ = log.send(("opened", opened));
            Some(Silent(opened, alive.clone(), log.clone()))
        };
        (Arc::new(Link::keeping(keep, open, |s: &Silent| s.1.load(Ordering::SeqCst))), events, playing)
    }

    const LONG: Duration = Duration::from_secs(60);
    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn the_same_silent_stream_goes_on_until_another_device_is_asked_for() {
        let (link, events, _) = fake_keeper(LONG);
        link.hold(output("a"));
        link.hold(output("a"));
        link.hold(output("b"));
        assert_eq!(events.recv_timeout(WAIT), Ok(("opened", 1)));
        assert_eq!(events.recv_timeout(WAIT), Ok(("closed", 1)), "the old device closes before the new one opens");
        assert_eq!(events.recv_timeout(WAIT), Ok(("opened", 2)), "the second request for the first device opened nothing");
        drop(link);
        assert_eq!(events.recv_timeout(WAIT), Ok(("closed", 2)));
        assert_eq!(events.recv_timeout(WAIT), Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn the_headphones_are_let_go_after_a_while() {
        let (link, events, _) = fake_keeper(ms(50));
        link.hold(output("a"));
        assert_eq!(events.recv_timeout(WAIT), Ok(("opened", 1)));
        assert_eq!(events.recv_timeout(WAIT), Ok(("closed", 1)));
        link.hold(output("a"));
        assert_eq!(events.recv_timeout(WAIT), Ok(("opened", 2)), "and are held again by the next request");
    }

    #[test]
    fn a_silent_stream_that_died_is_opened_again() {
        let (link, events, playing) = fake_keeper(LONG);
        link.hold(output("a"));
        assert_eq!(events.recv_timeout(WAIT), Ok(("opened", 1)));
        playing.store(false, Ordering::SeqCst);
        link.hold(output("a"));
        assert_eq!(events.recv_timeout(WAIT), Ok(("closed", 1)));
        assert_eq!(events.recv_timeout(WAIT), Ok(("opened", 2)));
    }

    #[test]
    fn a_stream_asks_for_its_headphones_to_stay_awake_when_it_closes() {
        let (link, events, _) = fake_keeper(LONG);
        let wired = Kept::new((), &link, None);
        let wireless = Kept::new((), &link, Some(output("a")));
        drop(wired);
        assert!(events.recv_timeout(ms(50)).is_err(), "nothing to keep awake while it is open, nor for a wired output");
        drop(wireless);
        assert_eq!(events.recv_timeout(WAIT), Ok(("opened", 1)));
    }
}
