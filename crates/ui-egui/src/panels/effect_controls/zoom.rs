//! The zoom of Effect Controls' keyframe area (#645): the part of the clip its ruler, lanes and graphs show.

use craft::timeline::{TimeRange, TimeView};
use filmcraft_project::ClipId;
use filmcraft_time::{TICKS_PER_SECOND, Tick};

use crate::FilmcraftApp;

/// What the keyframe area hands its parts as the playhead while it is outside the clip: a time before any sequence,
/// which draws no line and scrolls nothing. The real time would scroll the keyframes out of view to show it.
const NO_PLAYHEAD: Tick = Tick(-TICKS_PER_SECOND);

/// A zoom, kept for the clip it was set on: another clip starts on its whole length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyframeZoom {
    /// The document (`Session::document_epoch`) the clip is in.
    document: u64,
    clip: ClipId,
    /// The time at the area's left edge, counted from the clip's start.
    from: Tick,
    points_per_second: f64,
}

/// The keyframe area of one clip in a pass.
#[derive(Clone, Copy, Debug)]
pub(super) struct KeyframeArea {
    clip: ClipId,
    /// Where the clip sits in the sequence.
    range: TimeRange,
    /// The width of the lanes, in points.
    width: f32,
    /// Points left empty past the clip's end, so a keyframe on the last frame clears the list's scrollbar (#5706).
    margin: f32,
}

impl KeyframeArea {
    pub(super) fn new(clip: ClipId, range: TimeRange, width: f32, margin: f32) -> Self {
        Self { clip, range, width: width.max(1.0), margin }
    }

    /// The whole clip.
    fn fit(&self) -> TimeView {
        TimeView::fit(self.range, self.width, self.margin)
    }

    /// Where the area's content ends: the clip's end plus the margin's time at the whole-clip zoom.
    pub(super) fn content_end(&self) -> Tick {
        self.shown(&self.fit()).end()
    }

    /// The time `view` shows.
    fn shown(&self, view: &TimeView) -> TimeRange {
        TimeRange::new(view.start, Tick::from_seconds_f64(f64::from(self.width) / view.points_per_second))
    }

    /// `view` kept inside the clip: never wider than it, nor past its ends.
    fn inside(&self, view: TimeView) -> TimeView {
        let fit = self.fit();
        if !(view.points_per_second.is_finite() && view.points_per_second > fit.points_per_second) {
            return fit;
        }
        let points_per_second = view.points_per_second.min(TimeView::MAX_ZOOM);
        let shown = self.shown(&TimeView::new(view.start, points_per_second)).duration;
        // panned right, the zoom bar's track ends at `content_end`; but a view narrower than the margin would then lie
        // wholly past the clip, so at least half of what shows stays on it
        let last = (self.content_end() - shown).min(self.range.end() - shown.mul_ratio(1, 2)).max(self.range.start);
        TimeView::new(view.start.clamp(self.range.start, last), points_per_second)
    }

    /// The playhead as the area's parts take it.
    pub(super) fn playhead(&self, playhead: Tick) -> Tick {
        if self.covers(playhead) { playhead } else { NO_PLAYHEAD }
    }

    fn covers(&self, time: Tick) -> bool {
        (self.range.start..=self.range.end()).contains(&time)
    }

    /// The view the area shows: the zoom kept for its clip, else the whole clip.
    pub(super) fn view(&self, app: &FilmcraftApp) -> TimeView {
        match app.ui.keyframe_zoom {
            Some(zoom) if zoom.clip == self.clip && zoom.document == app.session.document_epoch => {
                self.inside(TimeView::new(self.range.start + zoom.from, zoom.points_per_second))
            }
            _ => self.fit(),
        }
    }

    /// Keeps the view `after` that the area's parts left in place of `before`.
    pub(super) fn keep(&self, app: &mut FilmcraftApp, before: TimeView, after: TimeView) {
        if after == before {
            return;
        }
        let mut view = after;
        if !self.covers(app.session.playhead()) && after.points_per_second != before.points_per_second {
            // Zoom In and Zoom Out are about the playhead, which is not here: they are about the middle then. A wheel
            // or the bar zooms about a time in view, so what it shows lies inside what it showed, or around it.
            let (old, new) = (self.shown(&before), self.shown(&after));
            let within = |outer: TimeRange, inner: TimeRange| outer.start <= inner.start && inner.end() <= outer.end();
            if !within(old, new) && !within(new, old) {
                view.start = old.start + (old.duration - new.duration).mul_ratio(1, 2);
            }
        }
        let view = self.inside(view);
        app.ui.keyframe_zoom = (view != self.fit()).then(|| KeyframeZoom {
            document: app.session.document_epoch,
            clip: self.clip,
            from: view.start - self.range.start,
            points_per_second: view.points_per_second,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #5706: panned as far right as it goes at a high zoom, the view still shows the clip's last frames.
    #[test]
    fn panned_right_at_a_high_zoom_the_view_still_shows_the_clip() {
        let range = TimeRange::new(Tick::ZERO, Tick::from_seconds_f64(10.0));
        let area = KeyframeArea::new(ClipId(1), range, 300.0, 20.0);
        let view = area.inside(TimeView::new(Tick::from_seconds_f64(50.0), 560.0));
        assert!(view.start < range.end(), "the view starts at {:?}, past the clip", view.start);
        assert!(area.shown(&view).end() >= range.end(), "the clip's end is in view");
    }
}
