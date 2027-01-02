//! Whether the last frame read returned the unreadable slate rather than decoded pixels.
//!
//! A slate is a successful `VideoFrame` so a monitor can show it, but the renderer must keep
//! treating it as fallback output (it is not a picture of the media). A source marks the
//! thread-local flag as it returns the slate; the renderer clears it before a read and takes the
//! outcome immediately after, together with the resulting frame.

use std::cell::Cell;

thread_local! {
    static SLATE_RETURNED: Cell<bool> = const { Cell::new(false) };
}

/// Mark the current read as having returned an unreadable slate.
pub fn mark() {
    SLATE_RETURNED.with(|s| s.set(true));
}

/// Forget the outcome of an earlier read before starting a new one.
pub fn clear() {
    SLATE_RETURNED.with(|s| s.set(false));
}

/// Take the outcome of the read just made, clearing it for the next read.
pub fn take() -> bool {
    SLATE_RETURNED.with(|s| s.replace(false))
}
