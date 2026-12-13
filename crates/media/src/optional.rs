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
