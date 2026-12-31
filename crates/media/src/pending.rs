//! "Data not here yet" signalling for asynchronous byte sources (web Blob reads).
//!
//! On the web, media bytes are read from a `File`/`Blob` asynchronously. A [`ByteReader`] that
//! does not have the requested range yet starts fetching it, calls [`mark`] and fails the read
//! with [`std::io::ErrorKind::WouldBlock`]. Whoever asked for the frame (the frame server, an
//! import) checks [`take`] afterwards: when set, the result is incomplete and the request should
//! be retried once the data has arrived, instead of being cached as a decode error or offline
//! media. The flag travels through a thread-local (like [`crate::cancel`]), so the
//! [`MediaSource`](crate::MediaSource) API is unchanged. Native file reads never set it.
//!
//! [`ByteReader`]: crate::reader::ByteReader

use std::cell::Cell;

thread_local! {
    static PENDING: Cell<bool> = const { Cell::new(false) };
    static READ_FAILED: Cell<bool> = const { Cell::new(false) };
    /// Bytes the last deferral reported available, when its reader counts them.
    static AVAILABLE: Cell<Option<u64>> = const { Cell::new(None) };
    /// First unavailable chunk the last deferral requested, when its reader reports ranges.
    static REQUESTED_CHUNK: Cell<Option<u64>> = const { Cell::new(None) };
}

/// An asynchronous source exhausted its retries. This is independent of
/// pending: a renderer can discard an I/O error and return an empty picture
/// or silence, but an export must reject that result.
pub fn mark_failed() {
    READ_FAILED.with(|failed| failed.set(true));
}

/// A partial result must not become reusable state. Leave both signals
/// for the caller that decides whether to retry or report a failure.
pub fn incomplete() -> bool {
    is_set() || READ_FAILED.with(Cell::get)
}

/// Return and clear the terminal read flag on the worker that did the read.
pub fn take_failure() -> bool {
    READ_FAILED.with(Cell::take)
}

/// Did this operation itself exhaust a read? Keep the flag visible to the enclosing
/// export even when an earlier read of a different item had already set it.
pub fn observe_failure<T>(read: impl FnOnce() -> T) -> (T, bool) {
    let prior = take_failure();
    let result = read();
    let failed = READ_FAILED.with(Cell::get);
    if prior {
        mark_failed();
    }
    (result, failed)
}

/// Record that a read on this thread could not be served yet (its data is being fetched).
pub fn mark() {
    AVAILABLE.with(|a| a.set(None));
    REQUESTED_CHUNK.with(|c| c.set(None));
    PENDING.with(|p| p.set(true));
}

/// Whether a read on this thread was deferred since the last [`take`].
pub fn is_set() -> bool {
    PENDING.with(Cell::get)
}

/// Return and clear the flag.
pub fn take() -> bool {
    PENDING.with(|p| p.replace(false))
}

/// Bytes the last deferral on this thread reported available, when its reader counts them: a
/// caller retrying a deferred read can tell a source that keeps reaching new bytes (loading)
/// from one that never progresses (stalled).
pub fn available_bytes() -> Option<u64> {
    AVAILABLE.with(Cell::get)
}

/// The first unavailable chunk requested by the reader on the last deferral, if it reported one.
pub fn requested_chunk() -> Option<u64> {
    REQUESTED_CHUNK.with(Cell::get)
}

/// The error a deferring reader returns.
pub fn would_block() -> std::io::Error {
    mark();
    std::io::Error::new(std::io::ErrorKind::WouldBlock, "media data is still loading")
}

/// [`would_block`] for a reader that can say how many bytes of its source are available now.
pub fn would_block_with(available: u64) -> std::io::Error {
    mark();
    AVAILABLE.with(|a| a.set(Some(available)));
    std::io::Error::new(std::io::ErrorKind::WouldBlock, "media data is still loading")
}

/// [`would_block_with`] for a reader that knows the first unavailable chunk it requested.
pub fn would_block_with_request(available: u64, chunk: u64) -> std::io::Error {
    let error = would_block_with(available);
    REQUESTED_CHUNK.with(|c| c.set(Some(chunk)));
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_clears_the_flag() {
        assert!(!take());
        let e = would_block();
        assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock);
        assert!(is_set());
        assert!(take());
        assert!(!is_set());
    }

    #[test]
    fn available_bytes_describes_the_last_deferral() {
        assert_eq!(available_bytes(), None);
        let _ = would_block_with(42);
        assert_eq!(available_bytes(), Some(42));
        assert!(take());
        let _ = would_block();
        assert_eq!(available_bytes(), None, "a reader without a count clears the previous one");
    }
}
