//! Reads whose failure the caller handles itself.
//!
//! A deinterlacer asks for the frames next to the one on screen; when one can't be read it simply
//! goes without. Such a read says so with [`read`], and the monitors that watch for damaged or
//! unsupported frames (they count failures, and replace the frame with a slate) must neither count
//! nor replace it: they check [`is_active`]. The flag travels through a thread-local (like
//! [`crate::cancel`] and [`crate::pending`]), so the [`MediaSource`](crate::MediaSource) API is
//! unchanged.

use std::cell::Cell;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

/// Run `f` as an optional read on this thread: the previous state comes back afterwards, also when
/// `f` panics.
pub fn read<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.with(|a| a.set(self.0));
        }
    }
    let _restore = Restore(ACTIVE.with(|a| a.replace(true)));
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
}
