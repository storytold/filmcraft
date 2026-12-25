//! Thumbnail warm-up: speculatively decode poster frames and a sparse grid of hover
//! positions for project items in the background, so hover-scrubbing a bin card in the
//! Project panel reads cached frames instead of seeking on every mouse move.
//!
//! This is a UI-layer cache optimisation only: it lives here, not in the engine, and
//! reads as a no-op without a window (the frame server's queue is simply never pumped
//! faster). Work is enqueued after the pool syncs to a project change, pauses while
//! playback or a scrub owns the workers, and is bounded by the frame server's warm
//! queue and byte budgets ([`FrameServer::request_warm`]).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use web_time::Instant;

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
    hover_scrub: bool,
    /// Actual thumbnail side most recently requested by bin cards (`0` until painted),
    /// because `TileGrid` stretches cards to fill columns rather than using `icon_size` raw.
    observed_side: AtomicU32,
    /// Last `icon_size.to_bits()` seen so a bin zoom change resets `observed_side`.
    icon_size_bits: u32,
    warmed: HashSet<(ItemId, u64, u32, bool)>,
    /// Strips enqueued but not yet known complete, keyed like `warmed` (including whether
    /// hover-scrub grid warming was enabled), valued by `(queued_sample_keys, truncated)`.
    /// A non-truncated strip promotes to `warmed` once every queued sample has a matching
    /// cached thumbnail; a truncated strip is removed from `pending` without entering `warmed`
    /// so omitted tail samples remain eligible on later scans. Cleared on playback pause so
    /// cancelled strips re-enqueue missing samples on resume.
    pending: HashMap<(ItemId, u64, u32, bool), (Vec<FrameKey>, bool)>,
    /// Sync-frame prepass strips currently active, tracked independently so a refused full
    /// strip cannot cause duplicate sync-frame strips while the first is still running.
    sync_pending: HashSet<(ItemId, u64, u32)>,
    refused_at: Option<Instant>,
    was_busy: bool,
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
    /// Record the thumbnail side a bin card actually asked for, so warm-up targets the exact
    /// size `TileGrid` paints rather than guessing from `icon_size`.
    pub(crate) fn observe_side(&self, side: u32) {
        if (16..=512).contains(&side) {
            self.observed_side.store(side, Ordering::Relaxed);
        }
    }

    fn fresh_for(&mut self, epoch: u64) {
        if epoch != self.epoch {
            self.epoch = epoch;
            self.revision = 0;
            self.warmed.clear();
            self.pending.clear();
            self.sync_pending.clear();
            self.refused_at = None;
            self.was_busy = false;
        }
    }
}

impl FilmcraftApp {
    /// Queue the sync-frame prepass strip for `id` when not already active.
    #[allow(clippy::too_many_arguments)]
    fn enqueue_sync_warm(
        &mut self,
        proj: &std::sync::Arc<filmcraft_project::Project>,
        id: ItemId,
        rev: u64,
        side: u32,
        duration: Tick,
        rate: filmcraft_time::FrameRate,
        scale: f32,
        est_bytes: usize,
        poster_key: FrameKey,
    ) {
        if self.thumb_warm.sync_pending.contains(&(id, rev, side)) {
            return;
        }
        let Some(src) = self.session.media.source_for(proj, id, &*self.session.services) else { return };
        let syncs: Vec<Tick> = src.sync_times().into_iter().filter(|t| *t >= Tick::ZERO && *t < duration).collect();
        if syncs.len() < 2 {
            return;
        }
        let step = syncs.len().saturating_add(255) / 256;
        let ksamples: Vec<(FrameKey, Tick, f32)> = syncs
            .iter()
            .step_by(step.max(1))
            .filter_map(|t| {
                let frame = rate.frame_at(*t);
                let key = FrameKey { target: Target::Item(id), frame, size: side, revision: rev, draft: false };
                (!self.frames.has_thumb_match(key) && key != poster_key).then_some((key, rate.tick_of(frame), scale))
            })
            .collect();
        if !ksamples.is_empty() {
            let kest = est_bytes.saturating_mul(ksamples.len());
            if self.frames.request_warm_strip(ksamples, proj, kest, crate::frames::SYNC_WARM_PRIO) {
                self.thumb_warm.sync_pending.insert((id, rev, side));
            }
        }
    }

    /// Enqueue warm-up decodes for items not yet warmed at their current revision.
    /// Called once per logic pass; the scans themselves are gated on the session
    /// revision moving, so an unchanged project costs one comparison.
    pub(crate) fn warm_thumbnails(&mut self, pixels_per_point: f32) {
        let busy = self.playback.playing
            || self.source_playback.clock.playing
            || self.session.trim_play.active()
            || self.ui.monitors.iter().any(|m| m.editing_picture);
        if busy {
            if !self.thumb_warm.was_busy {
                self.frames.pause_warm();
                self.thumb_warm.pending.clear();
                self.thumb_warm.sync_pending.clear();
            }
            self.thumb_warm.was_busy = true;
            return;
        }
        let resumed = self.thumb_warm.was_busy;
        let epoch = self.session.document_epoch;
        self.thumb_warm.fresh_for(epoch);
        let revision = self.session.revision;
        let hover_scrub = self.session.prefs.project_panel.hover_scrub;
        // A bin zoom change re-asks every card at a new side, so it re-warms too, even
        // though it need not move the session revision. Prefer the actual drawn card side
        // observed from `FilmThumbs` over `icon_size`, since `TileGrid` stretches cells to
        // fit columns.
        let icon_bits = self.session.prefs.project_panel.view.icon_size.to_bits();
        if icon_bits != self.thumb_warm.icon_size_bits {
            self.thumb_warm.icon_size_bits = icon_bits;
            self.thumb_warm.observed_side.store(0, Ordering::Relaxed);
        }
        let observed = self.thumb_warm.observed_side.load(Ordering::Relaxed);
        let fallback = ThumbRequest::for_cell(self.session.prefs.project_panel.view.icon_size, pixels_per_point).side;
        let side0 = if observed > 0 { observed } else { fallback };
        let changed = revision != self.thumb_warm.revision || side0 != self.thumb_warm.side || hover_scrub != self.thumb_warm.hover_scrub || resumed;
        let retry = self.thumb_warm.refused_at.is_some_and(|t| t.elapsed() >= REFUSED_RETRY);
        if !changed && !retry {
            return;
        }
        if self.frames.thumbnail_wait().is_some() {
            return;
        }
        // Clear `was_busy` only after `thumbnail_wait()` passes so a deferred resume is not lost.
        self.thumb_warm.was_busy = false;
        let proj = self.session.project.clone();
        // Warm at the side bin cards actually ask for ([`ThumbRequest::for_cell`] of the
        // configured icon size): warming any other size leaves every hover an exact miss
        // that decodes on demand behind the nearest-cached stand-in.
        let side = side0;
        let ids: Vec<ItemId> = proj.items.keys().copied().collect();
        // Strips whose queued samples have all landed are complete: promote non-truncated ones to
        // `warmed`, and drop truncated ones from `pending` without marking them `warmed` so
        // omitted tail samples remain eligible on later scans.
        let pending_keys: Vec<((ItemId, u64, u32, bool), Vec<FrameKey>, bool)> =
            self.thumb_warm.pending.iter().map(|(k, (v, trunc))| (*k, v.clone(), *trunc)).collect();
        for (wkey, keys, truncated) in pending_keys {
            if keys.iter().all(|k| self.frames.has_thumb_match(*k)) {
                self.thumb_warm.pending.remove(&wkey);
                if !truncated {
                    self.thumb_warm.warmed.insert(wkey);
                }
            }
        }
        let mut refused = false;
        for id in ids {
            let rev = self.item_revision(id);
            let wkey = (id, rev, side, hover_scrub);
            if self.thumb_warm.warmed.contains(&wkey) || self.thumb_warm.pending.contains_key(&wkey) {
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
            let poster_frame = rate.frame_at(crate::panels::project::quantize(poster));
            let poster_key = FrameKey { target: Target::Item(id), frame: poster_frame, size: side, revision: rev, draft: false };
            let mut samples = Vec::new();
            for t in warm_times(duration, poster, is_media && hover_scrub) {
                let frame = rate.frame_at(crate::panels::project::quantize(t));
                let key = FrameKey { target: Target::Item(id), frame, size: side, revision: rev, draft: false };
                if !self.frames.has_thumb_match(key) {
                    samples.push((key, rate.tick_of(frame), scale));
                }
            }
            if samples.is_empty() {
                self.thumb_warm.warmed.insert(wkey);
                self.thumb_warm.pending.remove(&wkey);
                self.thumb_warm.sync_pending.remove(&(id, rev, side));
                continue;
            }
            // Reserve/queue the poster before the sync-frame strip so a large sync pass cannot
            // starve a non-sync poster out of the warm byte budget.
            let mut queued_keys = Vec::new();
            let mut poster_refused = false;
            if let Some(pos) = samples.iter().position(|(k, _, _)| *k == poster_key) {
                let psample = samples.remove(pos);
                if self.frames.request_warm_strip(vec![psample], &proj, est_bytes, crate::frames::SYNC_WARM_PRIO) {
                    queued_keys.push(poster_key);
                } else {
                    poster_refused = true;
                }
            }
            if poster_refused {
                refused = true;
                continue;
            }
            // First pass: sync (key) frames only. Each decodes on its own in one seek,
            // so the whole clip has stand-ins within a second or two of import, long
            // before the full strip below has walked it. MP4/MOV/MKV sources enumerate
            // theirs; others return none and skip straight to the full strip.
            if is_media && hover_scrub {
                self.enqueue_sync_warm(&proj, id, rev, side, duration, rate, scale, est_bytes, poster_key);
            }
            if samples.is_empty() {
                if !queued_keys.is_empty() {
                    self.thumb_warm.pending.insert(wkey, (queued_keys, false));
                }
                continue;
            }
            // Admit the longest ascending prefix fitting the remaining warm budget. When
            // truncated, keep `truncated = true` so omitted tail samples stay eligible on later
            // scans instead of marking the clip complete after only the prefix caches.
            let remaining = self.frames.warm_budget_remaining();
            let mut est_total = est_bytes.saturating_mul(samples.len());
            let mut truncated = false;
            if est_total > remaining && remaining >= est_bytes {
                let fit = (remaining / est_bytes).max(1).min(samples.len());
                if fit < samples.len() {
                    truncated = true;
                    samples.truncate(fit);
                    est_total = est_bytes.saturating_mul(samples.len());
                }
            }
            let grid_keys: Vec<FrameKey> = samples.iter().map(|(k, _, _)| *k).collect();
            if self.frames.request_warm_strip(samples, &proj, est_total, 60) {
                queued_keys.extend(grid_keys);
                self.thumb_warm.pending.insert(wkey, (queued_keys, truncated));
            } else {
                if !queued_keys.is_empty() {
                    // Poster was already queued; track it as truncated so the grid retries later.
                    self.thumb_warm.pending.insert(wkey, (queued_keys, true));
                }
                refused = true;
            }
        }
        // Record the scanned revision/side/epoch/hover_scrub even when refused so `refused_at`
        // throttles retries to REFUSED_RETRY instead of re-scanning every logic pass.
        self.thumb_warm.revision = revision;
        self.thumb_warm.side = side;
        self.thumb_warm.epoch = epoch;
        self.thumb_warm.hover_scrub = hover_scrub;
        self.thumb_warm.refused_at = refused.then(Instant::now);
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
        assert!(
            !app.thumb_warm.warmed.is_empty() || !app.thumb_warm.pending.is_empty(),
            "at least one demo item's poster was warmed or has a strip pending: warmed={:?} pending={:?}",
            app.thumb_warm.warmed,
            app.thumb_warm.pending.keys().collect::<Vec<_>>()
        );
        app.frames.pause_warm();
    }

    #[test]
    fn enabling_hover_scrub_after_poster_scan_triggers_grid_warming() {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let mut app = FilmcraftApp::new(s, &egui::Context::default());
        app.session.prefs.project_panel.hover_scrub = false;
        let rev_before = app.session.revision;
        app.warm_thumbnails(1.0);
        assert!(app.thumb_warm.pending.keys().all(|k| !k.3), "poster-only scan keys with hover_scrub=false");
        assert_eq!(app.session.revision, rev_before);

        app.session.prefs.project_panel.hover_scrub = true;
        app.warm_thumbnails(1.0);
        assert_eq!(app.session.revision, rev_before, "preference toggle does not bump session revision");
        assert!(app.thumb_warm.hover_scrub, "scan gate records hover_scrub=true");
        assert!(
            app.thumb_warm.pending.keys().any(|k| k.3) || app.thumb_warm.warmed.iter().any(|k| k.3),
            "enabling hover_scrub queues hover-grid warming without a revision change"
        );
        app.frames.pause_warm();
    }

    #[test]
    fn truncated_pending_strip_is_not_marked_warmed_when_prefix_caches() {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let mut app = FilmcraftApp::new(s, &egui::Context::default());
        app.warm_thumbnails(1.0);
        let (wkey, (keys, _)) =
            app.thumb_warm.pending.iter().find(|(_, (ks, _))| ks.len() >= 2).map(|(k, v)| (*k, v.clone())).expect("demo pending strip with >=2 samples");
        let prefix = vec![keys[0]];
        app.frames.seed_cached(prefix[0], std::sync::Arc::new(crate::frames::Rgba { w: 1, h: 1, px: vec![1, 2, 3, 255] }));
        // Mark the pending strip truncated with only the prefix cached: clears `pending` but must NOT mark `warmed`.
        app.thumb_warm.pending.insert(wkey, (prefix, true));
        app.thumb_warm.revision = app.session.revision.wrapping_add(1);
        app.warm_thumbnails(1.0);
        assert!(!app.thumb_warm.warmed.contains(&wkey), "truncated strip must not be marked warmed from prefix alone");
        app.frames.pause_warm();
    }

    #[test]
    fn pause_clears_pending_and_delayed_resume_skips_cached_samples() {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let mut app = FilmcraftApp::new(s, &egui::Context::default());
        app.warm_thumbnails(1.0);
        let (wkey, (keys, _)) = app.thumb_warm.pending.iter().next().map(|(k, v)| (*k, v.clone())).expect("demo pending strip");
        let cached = keys[0];
        app.frames.seed_cached(cached, std::sync::Arc::new(crate::frames::Rgba { w: 1, h: 1, px: vec![9, 9, 9, 255] }));

        // Pause clears pending & sync_pending.
        app.playback.playing = true;
        app.warm_thumbnails(1.0);
        assert!(app.thumb_warm.pending.is_empty());
        assert!(app.thumb_warm.sync_pending.is_empty());
        assert!(app.thumb_warm.was_busy);

        // Resume re-enqueues uncached samples and skips the already-cached one.
        app.playback.playing = false;
        app.warm_thumbnails(1.0);
        assert!(!app.thumb_warm.was_busy);
        if let Some((requeued, _)) = app.thumb_warm.pending.get(&wkey) {
            assert!(!requeued.contains(&cached), "cached sample is not re-enqueued on resume");
        }
        app.frames.pause_warm();
    }
}
