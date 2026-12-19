//! Reads that want the picture's rows as coded.
//!
//! A deinterlacer splits a picture into its fields by row, so it needs the rows as the file stores them: a source
//! that turns its pictures for display (a container's display matrix) must leave the turn to the caller, also where it
//! would otherwise hand over an already upright picture (a cropped one, or one it cached upright). Inside [`read`],
//! [`MediaSource::video_frame_unturned`](crate::MediaSource::video_frame_unturned) returns the picture cropped to the
//! clean aperture but not turned, with all of the source's clockwise quarter turns. The flag travels through a
//! thread-local (like [`crate::optional`]), so wrappers that forward `video_frame_unturned` pass it on unchanged.

use std::cell::Cell;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

/// Run `f` wanting coded rows; the previous state comes back afterwards, also when `f` panics.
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

/// Clears the coded flag for the calling task; the returned value restores it.
pub fn suspend() -> bool {
    ACTIVE.with(|a| a.replace(false))
}

/// Restores a flag returned by [`suspend`].
pub fn restore(previous: bool) {
    ACTIVE.with(|a| a.set(previous));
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
            assert!(is_active(), "the outer scope stays coded");
        });
        assert!(!is_active());
        let r = std::panic::catch_unwind(|| read(|| panic!("boom")));
        assert!(r.is_err());
        assert!(!is_active());
    }
}
