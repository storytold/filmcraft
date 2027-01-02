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
    /// Bytes the last deferral reported available, when its reader counts them.
    static AVAILABLE: Cell<Option<u64>> = const { Cell::new(None) };
    /// First unavailable chunk the last deferral requested, when its reader reports ranges.
    static REQUESTED_CHUNK: Cell<Option<u64>> = const { Cell::new(None) };
    /// Order of the current deferral on this thread; a restored state keeps its earlier order.
    static SEQ: Cell<u64> = const { Cell::new(0) };
    static NEXT_SEQ: Cell<u64> = const { Cell::new(0) };
}

/// Record that a read on this thread could not be served yet (its data is being fetched).
pub fn mark() {
    AVAILABLE.with(|a| a.set(None));
    REQUESTED_CHUNK.with(|c| c.set(None));
    let seq = NEXT_SEQ.with(|n| {
        let seq = n.get().wrapping_add(1);
        n.set(seq);
        seq
    });
    SEQ.with(|s| s.set(seq));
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

/// This thread's deferral state, as [`save`] took it.
pub struct Saved {
    pending: bool,
    available: Option<u64>,
    chunk: Option<u64>,
    seq: u64,
}

/// Takes this thread's deferral state (flag, available bytes, requested chunk), leaving none: what
/// runs next tells its own deferrals from the ones before it, and [`restore`] puts them back.
pub fn save() -> Saved {
    Saved {
        pending: PENDING.with(|p| p.replace(false)),
        available: AVAILABLE.with(|a| a.replace(None)),
        chunk: REQUESTED_CHUNK.with(|c| c.replace(None)),
        seq: SEQ.with(|s| s.replace(0)),
    }
}

/// Puts back a state [`save`] took, replacing whatever is set now.
pub fn restore(s: Saved) {
    PENDING.with(|p| p.set(s.pending));
    AVAILABLE.with(|a| a.set(s.available));
    REQUESTED_CHUNK.with(|c| c.set(s.chunk));
    SEQ.with(|seq| seq.set(s.seq));
}

/// Order of the last deferral whose state is currently in place.
pub(crate) fn deferral_seq() -> u64 {
    SEQ.with(Cell::get)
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

    #[test]
    fn restore_puts_back_what_save_took() {
        let _ = take();
        let _ = would_block_with_request(5, 7);
        let saved = save();
        assert!(!is_set(), "save leaves none");
        assert_eq!((available_bytes(), requested_chunk()), (None, None));
        let _ = would_block_with(9);
        restore(saved);
        assert!(is_set());
        assert_eq!((available_bytes(), requested_chunk()), (Some(5), Some(7)));
        assert!(take());
    }
}
