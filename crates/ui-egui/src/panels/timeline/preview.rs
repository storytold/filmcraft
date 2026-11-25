//! The live gesture preview the model reads (tl.A3).

use std::sync::Arc;

use craft::timeline::ui::TimelineEdit;
use filmcraft_project::{ClipId, TrackId, TrackItem, TransitionId};
use filmcraft_time::Tick;
use serde_json::Value;

use crate::FilmcraftApp;

/// The previewed clips, transitions and lines of the gesture that runs.
#[derive(Default)]
pub struct Preview {}

/// The track `delta` rows from `tid` in `seq`, if there is one: the one copy read by the Move
/// preview and the Move commit.
#[allow(dead_code)] // P3(timeline-w12): tl.A3
pub(super) fn shift_track(seq: &filmcraft_project::Sequence, tid: TrackId, delta: i32) -> Option<TrackId> {
    let _ = (seq, tid, delta);
    todo!("tl.A3")
}

impl Preview {
    /// The preview after folding this frame's `edits` into it. The caller assigns
    /// `app.tl.preview = app.tl.preview.next(app, &edits)`.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    pub(crate) fn next(&self, app: &FilmcraftApp, edits: &[TimelineEdit]) -> Preview {
        let _ = (app, edits);
        todo!("tl.A3")
    }

    /// The text `next` stored as the tip of the running gesture.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    pub(crate) fn tip(&self) -> Option<String> {
        todo!("tl.A3")
    }

    /// The dB tip and previewed level of the running value-line edit of `clip` (type chosen in the
    /// app stub stage; timeline-w12 confirms).
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    pub(crate) fn lines(&self, clip: ClipId) -> Option<(String, f64)> {
        let _ = clip;
        todo!("tl.A3")
    }

    /// The previewed clip `clip`.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    pub(crate) fn item(&self, clip: ClipId) -> Option<&TrackItem> {
        let _ = clip;
        todo!("tl.A3")
    }

    /// The previewed start, end and track of `clip`.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    pub(crate) fn span(&self, clip: ClipId) -> Option<(Tick, Tick, Option<TrackId>)> {
        let _ = clip;
        todo!("tl.A3")
    }

    /// The previewed start, end and track of a transition.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    pub(crate) fn transition(&self, id: TransitionId) -> Option<(Tick, Tick, TrackId)> {
        let _ = id;
        todo!("tl.A3")
    }

    /// The engine slip preview of the running Slip gesture, `None` when none runs.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    pub fn slip(&self) -> Option<&Arc<Value>> {
        todo!("tl.A3")
    }

    /// The running Trim, Stretch, Roll, Remix, Slip or Slide delta of `clip`.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    pub fn delta(&self, clip: ClipId) -> Option<Tick> {
        let _ = clip;
        todo!("tl.A3")
    }

    /// Whether a gesture runs.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    pub fn is_running(&self) -> bool {
        todo!("tl.A3")
    }
}
