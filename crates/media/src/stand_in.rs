//! Notes that a source gave a stand-in for what it could not decode.
//!
//! Some sources answer for damaged data themselves, so playback goes on: silence for a sound packet
//! that does not decode, a slate for a picture of an unsupported kind. The answer is `Ok`, and a job
//! that copies the media would take it for the file's own. Such a source calls [`note`]; a caller
//! that has to know runs the request inside [`watch`]. The note travels through a thread-local (like
//! [`crate::pending`]), so the [`MediaSource`](crate::MediaSource) API is unchanged, and outside
//! [`watch`] it costs nothing and is dropped.

use std::cell::RefCell;

thread_local! {
    /// `None` outside [`watch`]; inside, the first note of the request, if any.
    static NOTED: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
}

/// Say that the request running on this thread is answered with a stand-in, and why. Call it on
/// the thread the request came on.
pub fn note(why: impl FnOnce() -> String) {
    NOTED.with_borrow_mut(|noted| {
        if let Some(first) = noted {
            first.get_or_insert_with(why);
        }
    });
}

/// Run `request`, and give the first [`note`] made during it on this thread.
pub fn watch<R>(request: impl FnOnce() -> R) -> (R, Option<String>) {
    /// Puts the outer request's note back however `request` ends.
    struct Restore(Option<Option<String>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            NOTED.with_borrow_mut(|noted| *noted = self.0.take());
        }
    }
    let _restore = Restore(NOTED.replace(Some(None)));
    let answer = request();
    (answer, NOTED.with_borrow_mut(|noted| noted.as_mut().and_then(Option::take)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_hears_its_own_notes_only() {
        note(|| panic!("nobody watches"));
        let ((), heard) = watch(|| {
            let ((), inner) = watch(|| note(|| "inner".into()));
            assert_eq!(inner.as_deref(), Some("inner"));
            note(|| "first".into());
            note(|| "second".into());
        });
        assert_eq!(heard.as_deref(), Some("first"));
        assert_eq!(watch(|| ()).1, None);
    }
}
