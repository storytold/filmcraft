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

impl Preview {
    /// Folds this frame's edits into the preview.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    fn update(&mut self, app: &FilmcraftApp, edits: &[TimelineEdit]) {
        let _ = (app, edits);
        todo!("tl.A3")
    }

    /// The tip text of the running gesture.
    #[allow(dead_code)] // P3(timeline-w12): tl.A3
    fn tip(&self) -> Option<String> {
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
