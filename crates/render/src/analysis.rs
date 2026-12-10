//! Progress of the long analyses some effects run before their first frame (Warp Stabilizer).
//!
//! An analysis runs inside the render of the frame that first needs it, so whoever waits for that
//! frame (an export, a monitor) would otherwise see nothing move for as long as it takes. A host
//! that wants to show it runs its render inside [`with_progress`]; the analysis then reports to
//! that sink from whatever thread does the work, the same way [`filmcraft_media::cancel`] carries
//! the cancellation flag on a thread-local so the render API is unchanged.

use std::cell::RefCell;
use std::sync::Arc;

/// How far an analysis has got.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnalysisProgress {
    /// The id of the effect analysing (`warp_stabilizer`).
    pub effect: &'static str,
    /// 0..=1; 1 once the analysis is complete. Never goes down for one analysis.
    pub fraction: f32,
}

/// Where a render reports analysis progress. Called from any thread.
pub type ProgressSink = Arc<dyn Fn(AnalysisProgress) + Send + Sync>;

thread_local! {
    static SINK: RefCell<Option<ProgressSink>> = const { RefCell::new(None) };
}

/// Run `f` with `sink` receiving this thread's analysis progress (restoring the previous sink
/// however `f` ends).
pub fn with_progress<R>(sink: &ProgressSink, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<ProgressSink>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            SINK.with(|s| *s.borrow_mut() = prev);
        }
    }
    let _restore = Restore(SINK.with(|s| s.borrow_mut().replace(sink.clone())));
    f()
}

/// The sink of the work running on this thread, to report to from other threads.
pub fn current() -> Option<ProgressSink> {
    SINK.with(|s| s.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn the_sink_is_scoped_and_restored_after_a_panic() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let sink: ProgressSink = Arc::new(move |p| s2.lock().unwrap().push(p.fraction));
        assert!(current().is_none());
        with_progress(&sink, || {
            if let Some(s) = current() {
                s(AnalysisProgress { effect: "warp_stabilizer", fraction: 0.5 });
            }
        });
        assert!(current().is_none());
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| with_progress(&sink, || panic!("boom"))));
        assert!(r.is_err());
        assert!(current().is_none());
        assert_eq!(*seen.lock().unwrap(), vec![0.5]);
    }
}
