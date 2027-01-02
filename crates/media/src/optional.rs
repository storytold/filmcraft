//! Reads whose failure the caller handles itself.
//!
//! A deinterlacer asks for the frames next to the one on screen; when one can't be read it simply
//! goes without. Such a read says so with [`read`], and the monitors that watch for damaged or
//! unsupported frames (they count failures, and replace the frame with a slate) must neither count
//! nor replace it: they check [`is_active`]. The flag travels through a thread-local (like
//! [`crate::cancel`] and [`crate::pending`]), so the [`MediaSource`](crate::MediaSource) API is
//! unchanged. What such a read defers ([`crate::pending`]) is not the caller's either: the scope
//! puts back the deferral state it found.

use std::cell::Cell;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static DEFERRED: Cell<Deferred> = const { Cell::new(Deferred::INACTIVE) };
}

/// What an optional read deferred: whether it did, and the progress its reader reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Deferred {
    active: bool,
    available: Option<u64>,
    requested: Option<u64>,
    /// Deferral order, so an outer scope exiting later does not replace a newer nested progress.
    seq: u64,
}

impl Deferred {
    const INACTIVE: Deferred = Deferred { active: false, available: None, requested: None, seq: 0 };

    /// Whether the optional read deferred.
    pub fn is_active(self) -> bool {
        self.active
    }

    /// The reader's reported progress when it deferred: bytes available and the first missing
    /// chunk, each when the reader counted them.
    pub fn progress(self) -> (Option<u64>, Option<u64>) {
        (self.available, self.requested)
    }
}

/// Run `f` as an optional read on this thread: the previous state comes back afterwards, also when
/// `f` panics. That includes the deferral state ([`crate::pending`]): what `f` defers is dropped, and
/// a deferral of the caller's own from before the scope is kept.
pub fn read<R>(f: impl FnOnce() -> R) -> R {
    struct Restore {
        active: bool,
        deferral: Option<crate::pending::Saved>,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.with(|a| a.set(self.active));
            // a read the caller goes without is not the caller's to wait for: what it deferred is dropped,
            // and a deferral of the caller's own from before the scope is kept
            if let Some(s) = self.deferral.take() {
                // The scope deferred: what it drew is not the final picture, even though the wait is
                // not the caller's to retry.
                if crate::pending::is_set() {
                    let available = crate::pending::available_bytes();
                    let requested = crate::pending::requested_chunk();
                    let seq = crate::pending::deferral_seq();
                    DEFERRED.with(|d| {
                        if seq >= d.get().seq {
                            d.set(Deferred { active: true, available, requested, seq });
                        }
                    });
                }
                crate::pending::restore(s);
            }
        }
    }
    let _restore = Restore { active: ACTIVE.with(|a| a.replace(true)), deferral: Some(crate::pending::save()) };
    f()
}

/// Whether the code running now is inside [`read`].
pub fn is_active() -> bool {
    ACTIVE.with(Cell::get)
}

/// Whether an optional read since the last [`take_deferred`] wanted bytes that were still on their
/// way, and so the picture drawn with its fallback is not final.
pub fn is_deferred() -> bool {
    DEFERRED.with(Cell::get).active
}

/// Return and clear [`is_deferred`].
pub fn take_deferred() -> bool {
    take_deferred_state().is_active()
}

/// Return and clear the optional-deferral state, including the reader's last progress.
pub fn take_deferred_state() -> Deferred {
    DEFERRED.with(|d| d.replace(Deferred::INACTIVE))
}

/// This thread's optional-read and optional-deferral state, as [`save`] took it.
pub struct Saved(Deferred, bool);

/// Takes the optional-read and optional-deferral state, leaving it clear, so the code that runs
/// next tells its own reads and deferrals from earlier ones; [`restore`] puts both back.
pub fn save() -> Saved {
    Saved(DEFERRED.with(|d| d.replace(Deferred::INACTIVE)), ACTIVE.with(|a| a.replace(false)))
}

/// Puts back the state [`save`] took, replacing whatever is set now.
pub fn restore(saved: Saved) {
    DEFERRED.with(|d| d.set(saved.0));
    ACTIVE.with(|a| a.set(saved.1));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_is_set_inside_and_restored_after_also_on_panic() {
        assert!(!is_active());
        read(|| {
            assert!(is_active());
            read(|| assert!(is_active()));
            assert!(is_active(), "the outer scope stays optional");
        });
        assert!(!is_active());
        let r = std::panic::catch_unwind(|| read(|| panic!("boom")));
        assert!(r.is_err());
        assert!(!is_active());
    }

    #[test]
    fn a_deferral_inside_is_noted_though_dropped() {
        use crate::pending;
        assert!(!is_deferred());
        read(|| {
            let _ = pending::would_block();
        });
        assert!(!pending::is_set(), "the optional read's deferral is dropped");
        assert!(take_deferred(), "but the frame it helped draw is not final");
        assert!(!take_deferred());

        // a caller's own deferral stays pending; the optional read still records its own
        let _ = pending::would_block();
        read(|| {
            let _ = pending::would_block();
        });
        assert!(take_deferred(), "the optional read records its own deferral");
        assert!(pending::take(), "the caller's required deferral survives");
    }

    #[test]
    fn a_deferral_inside_is_dropped_and_one_from_before_is_kept() {
        use crate::pending;
        assert!(!pending::is_set());
        read(|| {
            let _ = pending::would_block();
        });
        assert!(!pending::take(), "the optional read's deferral is dropped");

        let _ = pending::would_block_with_request(42, 3);
        read(|| {
            let _ = pending::would_block_with(7);
        });
        assert!(pending::is_set(), "the caller's own deferral is kept");
        assert_eq!(pending::available_bytes(), Some(42));
        assert_eq!(pending::requested_chunk(), Some(3));
        assert!(pending::take());

        let r = std::panic::catch_unwind(|| {
            read(|| {
                let _ = pending::would_block();
                panic!("boom")
            })
        });
        assert!(r.is_err());
        assert!(!pending::is_set());
        assert!(!is_active());
    }
}
