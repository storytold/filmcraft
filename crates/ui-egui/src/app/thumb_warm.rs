//! Thumbnail warm-up: speculatively decode poster frames and a sparse grid of hover
//! positions for project items in the background, so hover-scrubbing a bin card in the
//! Project panel reads cached frames instead of seeking on every mouse move.
//!
//! This is a UI-layer cache optimisation only: it lives here, not in the engine, and
//! reads as a no-op without a window (the frame server's queue is simply never pumped
//! faster). Work is enqueued after the pool syncs to a project change, pauses while
//! playback or a scrub owns the workers, and is bounded by the frame server's warm
//! queue and byte budgets ([`FrameServer::request_warm`]).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use filmcraft_project::{ItemId, ItemKind};
use filmcraft_time::{TICKS_PER_SECOND, Tick};

use craft::ui::primitives::textures::ThumbRequest;

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Target};

/// At most this many hover-grid samples per clip, whatever its length. The decode walk
/// through the clip is paid once either way; each extra sample is one cheap decimation
/// and cache insert inside it (a few MB of thumbnails per clip at card size). The cap is
/// high enough that clips up to ~64s warm at the hover's own 0.25s grid spacing, so a
/// hover landing anywhere on the grid is an exact cache hit, not a stand-in.
const MAX_WARM_SAMPLES: i64 = 256;

/// How long to wait before retrying items the warm budgets refused.
const REFUSED_RETRY: Duration = Duration::from_secs(1);

/// Warm-up bookkeeping: which `(item, item revision, card side)` triples have been
/// enqueued for the current document, and the session revision they were enqueued at.
/// The side is part of the key because zooming the bin re-asks every card at a new size.
#[derive(Default)]
pub(crate) struct ThumbWarm {
    epoch: u64,
    revision: u64,
    side: u32,
    warmed: HashSet<(ItemId, u64, u32)>,
    refused_at: Option<Instant>,
}

/// The times warm-up samples for one clip: its poster time, plus (when `grid`) an
/// ascending sparse grid on the hover quantize grid, at most [`MAX_WARM_SAMPLES`]
/// grid points. The poster is always first so a resting card never waits on the grid.
fn warm_times(duration: Tick, poster: Tick, grid: bool) -> Vec<Tick> {
    let mut times = vec![poster];
    if grid && duration.0 > 0 {
        let grain = TICKS_PER_SECOND / 4;
        let ceil_div = |a: i64, b: i64| a.saturating_add(b - 1) / b;
        let step = ceil_div(ceil_div(duration.0, MAX_WARM_SAMPLES).max(grain), grain) * grain;
        let mut t = 0;
        while t < duration.0 {
            times.push(Tick(t));
            t += step;
        }
    }
    times
}

impl ThumbWarm {
    fn fresh_for(&mut self, epoch: u64) {
        if epoch != self.epoch {
            self.epoch = epoch;
            self.revision = 0;
            self.warmed.clear();
            self.refused_at = None;
        }
    }
}

impl FilmcraftApp {
    /// Enqueue warm-up decodes for items not yet warmed at their current revision.
    /// Called once per logic pass; the scans themselves are gated on the session
    /// revision moving, so an unchanged project costs one comparison.
    pub(crate) fn warm_thumbnails(&mut self, pixels_per_point: f32) {
        let busy = self.playback.playing || self.source_playback.clock.playing || self.ui.monitors.iter().any(|m| m.editing_picture);
        if busy {
            self.frames.pause_warm();
            return;
        }
        let epoch = self.session.document_epoch;
        self.thumb_warm.fresh_for(epoch);
        let revision = self.session.revision;
        // A bin zoom change re-asks every card at a new side, so it re-warms too, even
        // though it need not move the session revision.
        let side0 = ThumbRequest::for_cell(self.session.prefs.project_panel.view.icon_size, pixels_per_point).side;
        let changed = revision != self.thumb_warm.revision || side0 != self.thumb_warm.side;
        let retry = self.thumb_warm.refused_at.is_some_and(|t| t.elapsed() >= REFUSED_RETRY);
        if !changed && !retry {
            return;
        }
        if self.frames.thumbnail_wait().is_some() {
            return;
        }
        let proj = self.session.project.clone();
        let hover_scrub = self.session.prefs.project_panel.hover_scrub;
        // Warm at the side bin cards actually ask for ([`ThumbRequest::for_cell`] of the
        // configured icon size): warming any other size leaves every hover an exact miss
        // that decodes on demand behind the nearest-cached stand-in.
        let side = side0;
        let ids: Vec<ItemId> = proj.items.keys().copied().collect();
        let mut refused = false;
        for id in ids {
            let rev = self.item_revision(id);
            if self.thumb_warm.warmed.contains(&(id, rev, side)) {
                continue;
            }
            let Some(item) = proj.item(id) else { continue };
            let (src_w, src_h, is_media) = match &item.kind {
                ItemKind::Media(m) if !m.offline => match &m.info.video {
                    Some(v) => (v.width, v.height, true),
                    None => continue,
                },
                ItemKind::Sequence(s) => (s.settings.width, s.settings.height, false),
                _ => continue,
            };
            let duration = item.duration();
            if duration.0 <= 0 || src_w == 0 || src_h == 0 {
                continue;
            }
            let rate = item.frame_rate();
            let poster = filmcraft_engine::keyboard::poster_frame(item).unwrap_or(Tick(duration.0 * 3 / 10));
            let scale = side as f32 / src_w as f32;
            let est_bytes = (side as usize).saturating_mul(((side as u64 * src_h as u64) / src_w as u64).max(1) as usize).saturating_mul(4).max(1);
            let mut pending = false;
            for t in warm_times(duration, poster, is_media && hover_scrub) {
                let frame = rate.frame_at(crate::panels::project::quantize(t));
                let key = FrameKey { target: Target::Item(id), frame, size: side, revision: rev, draft: false };
                if self.frames.get(&key).is_some() {
                    continue;
                }
                if !self.frames.request_warm(key, rate.tick_of(frame), scale, &proj, est_bytes) {
                    pending = true;
                }
            }
            if pending {
                refused = true;
            } else {
                self.thumb_warm.warmed.insert((id, rev, side));
            }
        }
        if refused {
            self.thumb_warm.refused_at = Some(Instant::now());
        } else {
            self.thumb_warm.refused_at = None;
            self.thumb_warm.revision = revision;
            self.thumb_warm.side = side;
            self.thumb_warm.epoch = epoch;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_times_are_bounded_ascending_and_include_the_poster() {
        let duration = Tick(TICKS_PER_SECOND * 600);
        let poster = Tick(TICKS_PER_SECOND * 180);
        let times = warm_times(duration, poster, true);
        assert_eq!(times[0], poster);
        assert!(times.len() <= MAX_WARM_SAMPLES as usize + 1, "a long clip warms a sparse grid, not every hover step: {}", times.len());
        assert!(times[1..].windows(2).all(|w| w[0] < w[1]), "grid times ascend so one decode pass serves them in order");
        assert!(times.iter().all(|t| *t >= Tick::ZERO && *t < duration));
        assert_eq!(warm_times(duration, poster, false), vec![poster], "without hover scrub only the poster warms");
    }

    #[test]
    fn warm_thumbnails_enqueues_posters_for_the_demo_project() {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let mut app = FilmcraftApp::new(s, &egui::Context::default());
        app.warm_thumbnails(1.0);
        assert!(!app.thumb_warm.warmed.is_empty(), "at least one demo item's poster was warmed: {:?}", app.thumb_warm.warmed);
        app.frames.pause_warm();
    }
}
