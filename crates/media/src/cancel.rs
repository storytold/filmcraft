//! Cooperative cancellation of frame requests.
//!
//! A frame worker runs a job inside [`with_cancel`]; sources that do long work for a request (a
//! decoder seeking back to a keyframe and decoding forward) poll [`cancelled`] and give up with
//! [`MediaError::Cancelled`](crate::MediaError::Cancelled) once the job is no longer wanted, e.g.
//! playback has moved past its frame. The flag travels through a thread-local, so the
//! [`MediaSource`](crate::MediaSource) API is unchanged.
//!
//! The same way, [`with_catch_up`] tells sources which frames before the requested one are late
//! (playback has passed them): a decoder that has to decode forward to the frame may skip
//! pictures that only produce late frames and that nothing else references.
//!
//! [`with_draft`] marks reduced-resolution playback (opt-in): decoders may take spec-safe
//! shortcuts that only change pictures nothing references (H.264: no deblocking of non-reference
//! pictures). Never set for exports, renders or a frame shown while paused.
//!
//! [`with_background`] marks work nobody waits on interactively (thumbnails of the Project panel,
//! the Media Browser and the timeline): sources should not keep expensive state, such as a
//! frame-threaded 4K decoder, for it once it is done.
//!
//! [`with_playback_previous`] tells the renderer which frame playback shows right before the
//! requested one (in the time of what is being rendered, paired with the requested time so that a
//! nested level the renderer did not map ignores it), and the renderer passes it on to each source
//! in that source's media time with [`with_previous_shown`]: pictures presented strictly
//! between the two are never shown, so a decoder may skip the work of handing them out (a
//! hardware decoder's copy to system memory) while it still decodes them as references. A 960 fps
//! recording played on a 30 fps timeline shows one picture in 32. The two hints are separate so
//! that a source reached by a path that does not map the time sees no hint at all.

use std::cell::Cell;

use craft_media_source::cancel as shared;
use filmcraft_time::Tick;

pub use shared::{cancelled, with_cancel};

thread_local! {
    static CATCH_UP: Cell<Option<Tick>> = const { Cell::new(None) };
    static DRAFT: Cell<bool> = const { Cell::new(false) };
    static BACKGROUND: Cell<bool> = const { Cell::new(false) };
    static PLAYBACK_PREVIOUS: Cell<Option<(Tick, Tick)>> = const { Cell::new(None) };
    static PREVIOUS_SHOWN: Cell<Option<Tick>> = const { Cell::new(None) };
}

/// Restores a thread-local hint however the closure ends.
struct Restore<T: Copy + 'static>(&'static std::thread::LocalKey<Cell<T>>, T);

impl<T: Copy + 'static> Drop for Restore<T> {
    fn drop(&mut self) {
        self.0.with(|c| c.set(self.1));
    }
}

/// Run `f` as the playback request for the frame at `now` whose previous shown frame is at `prev`:
/// `Some((now, prev))`, both in the time of what is being rendered (sequence time for a sequence,
/// media time for a single item); `None`: not playback, or nothing shown before. Read by the
/// renderer only, which maps it into each source's media time ([`with_previous_shown`]) where it
/// renders the frame at `now`.
pub fn with_playback_previous<R>(hint: Option<(Tick, Tick)>, f: impl FnOnce() -> R) -> R {
    let _restore = Restore(&PLAYBACK_PREVIOUS, PLAYBACK_PREVIOUS.with(|c| c.replace(hint)));
    f()
}

/// The playback request running on this thread: `(now, previous shown frame)`
/// ([`with_playback_previous`]).
pub fn playback_previous() -> Option<(Tick, Tick)> {
    PLAYBACK_PREVIOUS.with(Cell::get)
}

/// Run `f` (one source's frame request) knowing that playback shows this source's picture at media
/// time `prev` right before the requested one: the pictures presented strictly between the two are
/// not shown. Only a hint: a source may still return them, and one that does not must never let it
/// change the picture it returns for any time.
pub fn with_previous_shown<R>(prev: Option<Tick>, f: impl FnOnce() -> R) -> R {
    let _restore = Restore(&PREVIOUS_SHOWN, PREVIOUS_SHOWN.with(|c| c.replace(prev)));
    f()
}

/// The media time of the picture playback shows before the requested one ([`with_previous_shown`]).
pub fn previous_shown() -> Option<Tick> {
    PREVIOUS_SHOWN.with(Cell::get)
}

/// Run `f` as background work when `on` (restoring the previous hint after): a thumbnail, not a
/// frame a monitor or playback waits for.
pub fn with_background<R>(on: bool, f: impl FnOnce() -> R) -> R {
    /// Restores the previous hint however `f` ends (a panic caught further up must not leave the
    /// worker thread marked as background).
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            BACKGROUND.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(BACKGROUND.with(|c| c.replace(on)));
    f()
}

/// Whether the work running on this thread is background work (off unless inside
/// [`with_background`]`(true, …)`).
pub fn background() -> bool {
    BACKGROUND.with(Cell::get)
}

/// Run `f` with the draft-decoding hint `on` (restoring the previous one after). Frames decoded
/// in draft mode are only handed to requests made in draft mode.
pub fn with_draft<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let prev = DRAFT.with(|c| c.replace(on));
    let r = f();
    DRAFT.with(|c| c.set(prev));
    r
}

/// Whether the work running on this thread accepts draft-quality decoding (off unless inside
/// [`with_draft`]`(true, …)`).
pub fn draft() -> bool {
    DRAFT.with(Cell::get)
}

/// Run `f` with the catch-up hint `margin` (restoring the previous one after): frames shown more
/// than `margin` before the requested time are late (`Some(Tick::ZERO)`: everything before it).
/// The margin is measured in media time at normal speed; a wrong guess (a sped-up or reversed
/// clip) only costs a later re-seek, never a wrong frame.
pub fn with_catch_up<R>(margin: Option<Tick>, f: impl FnOnce() -> R) -> R {
    let prev = CATCH_UP.with(|c| c.replace(margin));
    let r = f();
    CATCH_UP.with(|c| c.set(prev));
    r
}

/// The catch-up margin of the work running on this thread (None: no frame is late).
pub fn catch_up() -> Option<Tick> {
    CATCH_UP.with(Cell::get)
}

/// The hints of the work running on this thread ([`with_cancel`], [`with_catch_up`],
/// [`with_draft`], [`with_background`]), to carry them to another thread doing part of that work.
#[derive(Clone, Default)]
pub struct Context {
    cancel: shared::Context,
    catch_up: Option<Tick>,
    draft: bool,
    background: bool,
    playback_previous: Option<(Tick, Tick)>,
    previous_shown: Option<Tick>,
}

impl Context {
    /// This thread's hints.
    pub fn current() -> Self {
        Context {
            cancel: shared::Context::current(),
            catch_up: catch_up(),
            draft: draft(),
            background: background(),
            playback_previous: playback_previous(),
            previous_shown: previous_shown(),
        }
    }

    /// Run `f` with these hints, restoring this thread's however `f` ends (a pool thread must
    /// not keep another job's hints after a panic).
    pub fn run<R>(self, f: impl FnOnce() -> R) -> R {
        struct Restore {
            catch_up: Option<Tick>,
            draft: bool,
            background: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                CATCH_UP.with(|c| c.set(self.catch_up));
                DRAFT.with(|c| c.set(self.draft));
                BACKGROUND.with(|c| c.set(self.background));
            }
        }
        let _restore = Restore {
            catch_up: CATCH_UP.with(|c| c.replace(self.catch_up)),
            draft: DRAFT.with(|c| c.replace(self.draft)),
            background: BACKGROUND.with(|c| c.replace(self.background)),
        };
        let _previous = Restore(&PLAYBACK_PREVIOUS, PLAYBACK_PREVIOUS.with(|c| c.replace(self.playback_previous)));
        let _shown = Restore(&PREVIOUS_SHOWN, PREVIOUS_SHOWN.with(|c| c.replace(self.previous_shown)));
        self.cancel.run(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn context_carries_the_hints_to_another_thread_and_restores_its_own() {
        let flag = Arc::new(AtomicBool::new(true));
        let ctx = with_cancel(&flag, || {
            with_draft(true, || {
                with_background(true, || {
                    with_catch_up(Some(Tick(5)), || with_playback_previous(Some((Tick(8), Tick(7))), || with_previous_shown(Some(Tick(9)), Context::current)))
                })
            })
        });
        std::thread::scope(|s| {
            s.spawn(|| {
                let seen = with_draft(false, || ctx.clone().run(|| (cancelled(), draft(), background(), catch_up(), playback_previous(), previous_shown())));
                assert_eq!(seen, (true, true, true, Some(Tick(5)), Some((Tick(8), Tick(7))), Some(Tick(9))));
                // a panic inside leaves this thread's own hints in place
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.clone().run(|| panic!("job"))));
                assert!(r.is_err());
                assert_eq!((cancelled(), draft(), background(), catch_up(), playback_previous(), previous_shown()), (false, false, false, None, None, None));
            });
        });
    }

    #[test]
    fn flag_is_scoped_to_the_closure() {
        let flag = Arc::new(AtomicBool::new(false));
        assert!(!cancelled());
        with_cancel(&flag, || {
            assert!(!cancelled());
            flag.store(true, Ordering::Relaxed);
            assert!(cancelled());
        });
        assert!(!cancelled());
    }

    #[test]
    fn cancelled_request_unwind_restores_the_outer_request() {
        let outer = Arc::new(AtomicBool::new(false));
        let inner = Arc::new(AtomicBool::new(true));
        with_cancel(&outer, || {
            let result = std::panic::catch_unwind(|| with_cancel(&inner, || panic!("request failed")));
            assert!(result.is_err());
            assert!(!cancelled());
            outer.store(true, Ordering::Relaxed);
            assert!(cancelled());
        });
        assert!(!cancelled());
    }

    #[test]
    fn shared_reader_observes_the_flag_captured_by_a_film_request() {
        let flag = Arc::new(AtomicBool::new(false));
        let context = shared::with_cancel(&flag, || {
            assert!(!cancelled());
            Context::current()
        });
        flag.store(true, Ordering::Relaxed);
        with_draft(true, || {
            context.run(|| {
                assert!(shared::cancelled());
                assert!(cancelled());
                assert!(!draft());
            });
            assert!(draft());
            assert!(!shared::cancelled());
        });
    }

    #[test]
    fn draft_is_off_by_default_and_scoped() {
        assert!(!draft());
        with_draft(true, || {
            assert!(draft());
            with_draft(false, || assert!(!draft()));
            assert!(draft());
        });
        assert!(!draft());
    }

    #[test]
    fn background_is_off_by_default_and_scoped() {
        assert!(!background());
        with_background(true, || {
            assert!(background());
            with_background(false, || assert!(!background()));
            assert!(background());
        });
        assert!(!background());
    }

    #[test]
    fn a_panic_inside_background_work_does_not_leave_the_thread_marked() {
        let r = std::panic::catch_unwind(|| with_background(true, || panic!("boom")));
        assert!(r.is_err());
        assert!(!background());
    }

    #[test]
    fn catch_up_is_scoped_to_the_closure() {
        assert_eq!(catch_up(), None);
        with_catch_up(Some(Tick(5)), || {
            assert_eq!(catch_up(), Some(Tick(5)));
            with_catch_up(None, || assert_eq!(catch_up(), None));
            assert_eq!(catch_up(), Some(Tick(5)));
        });
        assert_eq!(catch_up(), None);
    }
}
