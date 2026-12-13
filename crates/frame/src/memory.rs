//! One memory budget for the whole process.
//!
//! A render or an export holds several kinds of big buffer at once: decoded pictures, the
//! hardware and software decoders that make them, the frames being drawn on several threads, and
//! the pictures a GPU renderer keeps uploaded. Each used to be bounded on its own (or not at all),
//! so their sum was whatever the cut and the core count made it: a ProRes cut of several camera
//! files kept a decoder (and a hardware session) per source per worker, and that alone reached
//! tens of gigabytes.
//!
//! This module is the sum. [`limit`] is the most the process may hold (its `phys_footprint`):
//! [`DEFAULT_LIMIT_BYTES`] unless `FILMCRAFT_MEMORY_LIMIT` or [`set_limit`] says otherwise. Part
//! of it is kept back for what is not accounted (the binary, the engine's own tables, driver
//! state), and [`pool`] is the rest, split between the [`Class`]es of accounted memory:
//!
//! * a buffer or decoder is made under a [`Grant`] ([`acquire`]); a grant that does not fit WAITS
//!   (after asking every registered reclaimer to give something back) and gives up with
//!   [`Refused`], it never over-commits;
//! * a cache that is sized from a share (the decoded-frame pool, the uploads of a renderer) reads
//!   its size from [`class_budget`] / [`cache_budget`], so lowering the limit lowers them all;
//! * a guard thread ([`start_guard`]) reads the process's real footprint and ends the process
//!   when it passes the limit anyway: the accounting is an estimate, the guard is not.
//!
//! One request always passes when its class is empty ("at least one frame"): a budget below one
//! picture degrades to one at a time, and the guard decides whether that is too much.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// The most memory a process may hold unless told otherwise: 6 GiB.
pub const DEFAULT_LIMIT_BYTES: u64 = 6 << 30;

/// The smallest limit accepted: below it the engine could not hold one 4K picture and its decoder.
pub const MIN_LIMIT_BYTES: u64 = 256 << 20;

/// The environment variable that sets the limit: bytes, or a number with `k`, `m` or `g`
/// (powers of 1024), e.g. `6g`, `1536m`.
pub const LIMIT_ENV: &str = "FILMCRAFT_MEMORY_LIMIT";

/// Seconds a grant waits for room before it is refused (`FILMCRAFT_MEMORY_WAIT_SECS`).
const DEFAULT_WAIT: Duration = Duration::from_secs(300);

/// Exit status of a process the guard ended.
pub const EXIT_OVER_LIMIT: i32 = 87;

/// What a process prints (once, to stderr) when the guard ends it; Ren's launcher looks for it.
pub const OVER_LIMIT_MARKER: &str = "filmcraft: memory limit exceeded";

/// The kinds of accounted memory, each with a share of the [`pool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// A frame being drawn (its decoded sources, intermediates and read-back), per worker.
    Frames,
    /// A live decoder: a software decoder's reference pictures or a hardware session's buffers.
    Decoders,
    /// Pictures a GPU renderer keeps uploaded.
    Uploads,
}

const CLASSES: [Class; 3] = [Class::Frames, Class::Decoders, Class::Uploads];

impl Class {
    fn index(self) -> usize {
        self as usize
    }

    /// Percent of the [`pool`] this class may hold. With the decoded-frame cache's
    /// [`CACHE_PERCENT`] and the in-flight batches' [`BATCH_PERCENT`] they sum to under 100.
    pub fn percent(self) -> u64 {
        match self {
            Class::Frames => 35,
            Class::Decoders => 25,
            Class::Uploads => 10,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Class::Frames => "frames",
            Class::Decoders => "decoders",
            Class::Uploads => "uploads",
        }
    }
}

/// Percent of the [`pool`] the decoded-frame cache of the GOP decoders may hold.
pub const CACHE_PERCENT: u64 = 20;

/// Percent of the [`pool`] the rendered frames of an export's batches may hold.
pub const BATCH_PERCENT: u64 = 8;

static LIMIT: AtomicU64 = AtomicU64::new(0);

/// Parse a size: bytes, or a number with a `k`, `m` or `g` suffix (powers of 1024).
pub fn parse_size(text: &str) -> Option<u64> {
    let t = text.trim().to_ascii_lowercase();
    let t = t.strip_suffix('b').unwrap_or(&t);
    let (digits, shift) = match t.chars().last()? {
        'k' => (&t[..t.len() - 1], 10),
        'm' => (&t[..t.len() - 1], 20),
        'g' => (&t[..t.len() - 1], 30),
        _ => (t, 0),
    };
    let n: f64 = digits.trim().parse().ok()?;
    (n.is_finite() && n > 0.0).then(|| (n * (1u64 << shift) as f64) as u64)
}

/// The process's memory limit in bytes (what its `phys_footprint` must stay under).
pub fn limit() -> u64 {
    let set = LIMIT.load(Ordering::Relaxed);
    if set != 0 {
        return set;
    }
    let from_env = std::env::var(LIMIT_ENV).ok().and_then(|v| parse_size(&v)).unwrap_or(DEFAULT_LIMIT_BYTES).max(MIN_LIMIT_BYTES);
    // the first reader wins, so the limit never changes under a running export
    match LIMIT.compare_exchange(0, from_env, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => from_env,
        Err(now) => now,
    }
}

/// Set the limit (before any work starts; a later call replaces it for the grants made after).
pub fn set_limit(bytes: u64) -> u64 {
    let bytes = bytes.max(MIN_LIMIT_BYTES);
    LIMIT.store(bytes, Ordering::Relaxed);
    bytes
}

/// Bytes kept back from the limit for what no grant accounts: the binary, tables, driver state.
pub fn reserve() -> u64 {
    (512u64 << 20).min(limit() / 4)
}

/// The accounted part of the limit, shared between the classes, the frame cache and the batches.
pub fn pool() -> u64 {
    limit() - reserve()
}

/// What `class` may hold together.
pub fn class_budget(class: Class) -> u64 {
    pool() / 100 * class.percent()
}

/// What the decoded-frame cache of the GOP decoders may hold together.
pub fn cache_budget() -> u64 {
    pool() / 100 * CACHE_PERCENT
}

/// What the rendered frames of an export's batches may hold together.
pub fn batch_budget() -> u64 {
    pool() / 100 * BATCH_PERCENT
}

/// Why a grant was not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub what: String,
    pub class: Class,
    pub bytes: u64,
    pub waited: Duration,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: no room for {} MiB of {} within the {} MiB memory limit after waiting {:.0}s ({OVER_LIMIT_MARKER} is what ends a process that goes past it)",
            self.what,
            self.bytes >> 20,
            self.class.label(),
            limit() >> 20,
            self.waited.as_secs_f64()
        )
    }
}

impl std::error::Error for Refused {}

#[derive(Default)]
struct Books {
    used: [u64; 3],
    peak: [u64; 3],
    waits: u64,
    refused: u64,
}

struct Ledger {
    books: Mutex<Books>,
    room: Condvar,
}

fn ledger() -> &'static Ledger {
    static L: OnceLock<Ledger> = OnceLock::new();
    L.get_or_init(|| Ledger { books: Mutex::new(Books::default()), room: Condvar::new() })
}

fn lock_books() -> std::sync::MutexGuard<'static, Books> {
    ledger().books.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Room held in the ledger; it is given back when this is dropped.
#[derive(Debug)]
pub struct Grant {
    class: Class,
    bytes: u64,
}

impl Grant {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        let l = ledger();
        let mut b = l.books.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = &mut b.used[self.class.index()];
        *slot = slot.saturating_sub(self.bytes);
        drop(b);
        l.room.notify_all();
    }
}

type Reclaimer = fn(Class, u64);

static RECLAIMERS: Mutex<Vec<Reclaimer>> = Mutex::new(Vec::new());

/// Register a function that gives memory of a class back when a grant cannot fit (drop idle
/// decoders, evict cached pictures). It is called with no ledger lock held and must not wait for
/// a grant. Registering the same function twice has no effect.
pub fn register_reclaimer(f: Reclaimer) {
    let mut g = RECLAIMERS.lock().unwrap_or_else(PoisonError::into_inner);
    if !g.iter().any(|r| std::ptr::fn_addr_eq(*r, f)) {
        g.push(f);
    }
}

fn reclaim(class: Class, bytes: u64) {
    let list: Vec<Reclaimer> = RECLAIMERS.lock().unwrap_or_else(PoisonError::into_inner).clone();
    for r in list {
        r(class, bytes);
    }
}

fn wait_limit() -> Duration {
    static W: OnceLock<Duration> = OnceLock::new();
    *W.get_or_init(|| std::env::var("FILMCRAFT_MEMORY_WAIT_SECS").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|s| *s >= 0.0).map_or(DEFAULT_WAIT, Duration::from_secs_f64))
}

fn fits(b: &Books, class: Class, bytes: u64) -> bool {
    let used = b.used[class.index()];
    used == 0 || used.saturating_add(bytes) <= class_budget(class)
}

fn take(b: &mut Books, class: Class, bytes: u64) -> Grant {
    let slot = &mut b.used[class.index()];
    *slot += bytes;
    let now = *slot;
    let peak = &mut b.peak[class.index()];
    *peak = (*peak).max(now);
    Grant { class, bytes }
}

/// Room for `bytes` of `class` if there is some now.
pub fn try_acquire(class: Class, bytes: u64) -> Option<Grant> {
    let mut b = lock_books();
    fits(&b, class, bytes).then(|| take(&mut b, class, bytes))
}

/// Room for `bytes` of `class`: waits (asking the reclaimers to give memory back) until there is
/// some, and is refused when that takes longer than the wait limit. `what` names the buffer for
/// the refusal.
pub fn acquire(class: Class, what: &str, bytes: u64) -> Result<Grant, Refused> {
    acquire_within(class, what, bytes, wait_limit())
}

/// [`acquire`] with the wait limit chosen by the caller (at most the process's own limit).
pub fn acquire_within(class: Class, what: &str, bytes: u64, max_wait: Duration) -> Result<Grant, Refused> {
    if let Some(g) = try_acquire(class, bytes) {
        return Ok(g);
    }
    let started = Instant::now();
    let deadline = started + max_wait.min(wait_limit());
    lock_books().waits += 1;
    loop {
        reclaim(class, bytes);
        let l = ledger();
        let mut b = l.books.lock().unwrap_or_else(PoisonError::into_inner);
        if fits(&b, class, bytes) {
            return Ok(take(&mut b, class, bytes));
        }
        let now = Instant::now();
        if now >= deadline {
            b.refused += 1;
            return Err(Refused { what: what.to_string(), class, bytes, waited: now - started });
        }
        let step = (deadline - now).min(Duration::from_millis(50));
        let (mut b, _) = l.room.wait_timeout(b, step).unwrap_or_else(PoisonError::into_inner);
        if fits(&b, class, bytes) {
            return Ok(take(&mut b, class, bytes));
        }
    }
}

/// What the ledger holds now and the most it held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub used: [u64; 3],
    pub peak: [u64; 3],
    pub waits: u64,
    pub refused: u64,
}

impl Stats {
    pub fn used_total(&self) -> u64 {
        self.used.iter().sum()
    }
    pub fn peak_of(&self, class: Class) -> u64 {
        self.peak[class.index()]
    }
}

pub fn stats() -> Stats {
    let b = lock_books();
    Stats { used: b.used, peak: b.peak, waits: b.waits, refused: b.refused }
}

// ── the guard ──────────────────────────────────────────────────────────────────────────────────

/// Reads the process's own footprint in bytes (`phys_footprint` on macOS, the resident set
/// elsewhere); `None` when the system does not say.
pub type FootprintReader = fn() -> Option<u64>;

static READER: OnceLock<FootprintReader> = OnceLock::new();
static PEAK_FOOTPRINT: AtomicU64 = AtomicU64::new(0);
static GUARDED: AtomicBool = AtomicBool::new(false);

/// Install the platform's footprint reader (the first one stays).
pub fn set_footprint_reader(f: FootprintReader) {
    let _ = READER.set(f);
}

/// The process's footprint now, and the highest the guard has read.
pub fn footprint() -> Option<u64> {
    let f = READER.get().copied().unwrap_or(resident_set);
    let now = f()?;
    PEAK_FOOTPRINT.fetch_max(now, Ordering::Relaxed);
    Some(now)
}

/// The highest footprint the guard has read (0 before it ran).
pub fn peak_footprint() -> u64 {
    PEAK_FOOTPRINT.load(Ordering::Relaxed)
}

fn resident_set() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb: u64 = status.lines().find_map(|l| l.strip_prefix("VmRSS:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kb << 10)
}

/// What the guard does at `footprint` against `limit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Fine,
    /// Past 85 % of the limit: ask every reclaimer to give memory back.
    Reclaim,
    /// Past the limit: end the process.
    Exceeded,
}

pub fn verdict(footprint: u64, limit: u64) -> Verdict {
    if footprint > limit {
        Verdict::Exceeded
    } else if footprint > limit / 100 * 85 {
        Verdict::Reclaim
    } else {
        Verdict::Fine
    }
}

/// Start the guard thread: every `poll` it reads the footprint, asks the reclaimers to give back
/// when it passes 85 % of the limit and ends the process (status [`EXIT_OVER_LIMIT`], after
/// printing [`OVER_LIMIT_MARKER`]) when it passes the limit. Returns false when it was already
/// running.
pub fn start_guard(poll: Duration) -> bool {
    start_guard_with(poll, || {
        eprintln!("{OVER_LIMIT_MARKER}: footprint {} MiB, limit {} MiB", peak_footprint() >> 20, limit() >> 20);
        std::process::exit(EXIT_OVER_LIMIT);
    })
}

/// [`start_guard`] with what happens on exceeding the limit chosen by the caller (tests).
pub fn start_guard_with(poll: Duration, on_exceeded: impl Fn() + Send + 'static) -> bool {
    if GUARDED.swap(true, Ordering::SeqCst) {
        return false;
    }
    let spawned = std::thread::Builder::new().name("filmcraft-memory-guard".into()).spawn(move || {
        loop {
            if let Some(now) = footprint() {
                match verdict(now, limit()) {
                    Verdict::Fine => {}
                    Verdict::Reclaim => {
                        for c in CLASSES {
                            reclaim(c, u64::MAX);
                        }
                    }
                    Verdict::Exceeded => on_exceeded(),
                }
            }
            std::thread::sleep(poll);
        }
    });
    spawned.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests share the process-wide limit and ledger: one at a time.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn alone() -> std::sync::MutexGuard<'static, ()> {
        ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[test]
    fn sizes_parse_with_suffixes() {
        assert_eq!(parse_size("6g"), Some(6 << 30));
        assert_eq!(parse_size("1536M"), Some(1536 << 20));
        assert_eq!(parse_size("2048"), Some(2048));
        assert_eq!(parse_size("1.5gb"), Some(3 << 29));
        assert_eq!(parse_size("0"), None);
        assert_eq!(parse_size("lots"), None);
    }

    #[test]
    fn the_guard_reclaims_before_it_ends_the_process() {
        let limit = 1000 << 20;
        assert_eq!(verdict(500 << 20, limit), Verdict::Fine);
        assert_eq!(verdict(900 << 20, limit), Verdict::Reclaim);
        assert_eq!(verdict(1001 << 20, limit), Verdict::Exceeded);
    }

    #[test]
    fn a_grant_that_does_not_fit_waits_for_room_and_is_then_given_it() {
        let _alone = alone();
        set_limit(MIN_LIMIT_BYTES);
        let budget = class_budget(Class::Decoders);
        let held = acquire(Class::Decoders, "first", budget).expect("room");
        let waiter = std::thread::spawn(move || acquire(Class::Decoders, "second", budget / 2).map(|g| g.bytes()));
        std::thread::sleep(Duration::from_millis(150));
        assert!(!waiter.is_finished(), "it must wait while the class is full");
        drop(held);
        assert_eq!(waiter.join().expect("joined"), Ok(budget / 2));
    }

    #[test]
    fn a_grant_that_never_fits_is_refused_after_the_wait_not_granted() {
        let _alone = alone();
        set_limit(MIN_LIMIT_BYTES);
        let budget = class_budget(Class::Uploads);
        let held = acquire(Class::Uploads, "first", budget).expect("room");
        let refused = acquire_within(Class::Uploads, "second", 1, Duration::from_millis(120)).expect_err("refused");
        assert_eq!((refused.class, refused.bytes), (Class::Uploads, 1));
        assert!(refused.waited >= Duration::from_millis(100));
        assert!(stats().refused >= 1);
        drop(held);
    }

    #[test]
    fn a_waiting_grant_asks_the_reclaimers_to_give_back() {
        let _alone = alone();
        use std::sync::atomic::AtomicUsize;
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        fn give_back(class: Class, _bytes: u64) {
            if class == Class::Frames {
                ASKED.fetch_add(1, Ordering::SeqCst);
            }
        }
        set_limit(MIN_LIMIT_BYTES);
        register_reclaimer(give_back);
        let budget = class_budget(Class::Frames);
        let held = acquire(Class::Frames, "first", budget).expect("room");
        let _ = acquire_within(Class::Frames, "second", 1, Duration::from_millis(80));
        assert!(ASKED.load(Ordering::SeqCst) >= 1);
        drop(held);
    }

    #[test]
    fn a_class_never_holds_more_than_its_share_except_one_request_alone() {
        let _alone = alone();
        set_limit(MIN_LIMIT_BYTES);
        let budget = class_budget(Class::Uploads);
        assert!(budget > 0 && budget < MIN_LIMIT_BYTES);
        let first = try_acquire(Class::Uploads, budget * 2).expect("an empty class takes one request");
        assert!(try_acquire(Class::Uploads, 1).is_none(), "an over-full class takes nothing more");
        drop(first);
        let a = try_acquire(Class::Uploads, budget / 2).expect("fits");
        let b = try_acquire(Class::Uploads, budget / 2).expect("fits");
        assert!(try_acquire(Class::Uploads, budget / 2).is_none());
        drop((a, b));
        assert_eq!(stats().used[Class::Uploads.index()], 0);
    }
}
