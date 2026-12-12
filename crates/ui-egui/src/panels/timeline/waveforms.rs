use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};
use craft::timeline::ui::ClipFace;
use craft::ui::primitives::ContentPainterCx;
use egui::{Align2, Color32, FontId, Rect, Shape, pos2, vec2};

use filmcraft_project::{FileRecord, MediaRef, TrackItem};
use filmcraft_time::Tick;

use super::{FilmcraftApp, ItemId, PeakKey};

/// A job queue on the context host's job runner, built by the pump (`ready`) because the painter, which only submits
/// through `&self`, has no `&mut` to build it with. A job repaints through its own [`Repaint`], so no context is kept.
pub(super) struct Lane<K, R> {
    queue: OnceLock<JobQueue<K, R>>,
}

impl<K, R> Default for Lane<K, R> {
    fn default() -> Self {
        Lane { queue: OnceLock::new() }
    }
}

/// Repaints its context when a job drops it, which the job does as it ends.
pub(super) struct Repaint(egui::Context);

impl Repaint {
    /// A guard that repaints `ctx`.
    pub(super) fn of(ctx: &egui::Context) -> Self {
        Repaint(ctx.clone())
    }
}

impl Drop for Repaint {
    fn drop(&mut self) {
        self.0.request_repaint();
    }
}

impl<K: Clone + Eq + std::hash::Hash + Send + 'static, R: Send + 'static> Lane<K, R> {
    /// The queue, built now from the host of `ctx` if it was not; `None` while the context has no host.
    pub(super) fn ready(&self, ctx: &egui::Context) -> Option<&JobQueue<K, R>> {
        if let Some(queue) = self.queue.get() {
            return Some(queue);
        }
        let host = Host::try_of_ctx(ctx)?;
        Some(self.queue.get_or_init(|| JobQueue::new(host.jobs_shared().clone(), Wake::new(|| {}), QueueOptions::default())))
    }

    /// The queue, once a pump has built it.
    pub(super) fn existing(&self) -> Option<&JobQueue<K, R>> {
        self.queue.get()
    }

    /// Whether nothing waits, runs or has finished unread.
    #[cfg(test)]
    pub(super) fn idle(&self) -> bool {
        self.existing().is_none_or(|q| {
            let c = q.counts();
            c.queued + c.running + c.finished == 0
        })
    }
}

/// One cached peak list with the largest peak in it, found once when the list arrives: scanning the whole list per clip
/// per frame cost more than drawing.
pub(super) struct Peaks {
    list: Arc<Vec<(f32, f32)>>,
    max: f32,
}

/// What a peak job made. `from` is the content key of a nested sequence's sound the list was mixed from.
struct Made {
    list: Vec<(f32, f32)>,
    from: Option<u64>,
}

/// What a peak job came back with. A pending outcome (reads still loading) caches nothing and is
/// retried on a later pass; a retryable real failure caches nothing and is tried again, but is
/// not permanently negative-cached. A failed outcome is negative-cached under its key — for a nested
/// sequence under its content key, carried here — so a permanently broken source is not re-read
/// to its failure point on every pass; `PeakCache::forget` (Generate Audio Waveform) clears it.
enum Outcome {
    Made(Made),
    Pending,
    /// A real failure that may clear on its own (cancellation, or media not available right
    /// now): caches nothing, retried on a later pass, not permanently negative-cached.
    Retryable,
    Failed(Option<u64>),
}

/// The cached waveform peaks of the Timeline's clips.
#[derive(Default)]
pub struct PeakCache {
    shown: HashMap<PeakKey, Peaks>,
    /// The content key each nested sequence's shown peaks were mixed from.
    made_from: HashMap<ItemId, u64>,
    /// The content key of each nested sequence's sound, with the session revision it was worked out for: working it
    /// out walks the whole sequence, so it is kept until the revision changes.
    seen: Mutex<HashMap<ItemId, (u64, u64)>>,
    /// Media stream keys whose read failed (not pending): not submitted again until `forget`
    /// clears them, so a broken file is not re-read on every pass.
    failed: HashSet<PeakKey>,
    /// Nested sequence items whose mix failed for this content key: not mixed again for the same
    /// sound (a changed sound gets a new content key and retries).
    failed_from: HashMap<ItemId, u64>,
    /// Where a scan whose read was deferred got to, so the next pass resumes instead of
    /// re-reading the whole source. Dropped when the scan finishes and by `forget` / `clear`.
    scans: Arc<Mutex<Scans>>,
    lane: Lane<PeakKey, Outcome>,
}

/// Saved scan progress plus the epoch that discards it: `forget` (or `clear`) bumps the epoch,
/// so a job finishing after it cannot put stale progress back.
#[derive(Default)]
struct Scans {
    progress: HashMap<PeakKey, ScanProgress>,
    /// Nested sequences' grid progress by item, with the content key and effective-source
    /// identity it was mixed for: a deferred read resumes at its chunk, a changed sound (new
    /// content key) or a changed effective source (identity) restarts.
    nested: HashMap<ItemId, (u64, u64, GridProgress)>,
    epoch: u64,
}

impl PeakCache {
    /// The cached peak list of `key`.
    pub fn get(&self, key: PeakKey) -> Option<Arc<Vec<(f32, f32)>>> {
        self.shown.get(&key).map(|p| p.list.clone())
    }

    /// Whether `key` is negative-cached: a media key (`from` None) whose read failed, or a nested
    /// sequence key whose mix failed for content `from`. Pending reads are never negative-cached.
    fn known_failed(&self, key: PeakKey, from: Option<u64>) -> bool {
        match from {
            Some(content) => self.failed_from.get(&key.0) == Some(&content),
            None => self.failed.contains(&key),
        }
    }

    /// Drops one item's peaks, and the jobs still making them: those waiting or running, and those that finished but
    /// were not taken yet, which the next pump would otherwise put back on show.
    pub fn forget(&mut self, item: ItemId) {
        let PeakCache { shown, made_from, failed, failed_from, seen, scans, lane } = self;
        {
            let mut scans = scans.lock().unwrap_or_else(|e| e.into_inner());
            scans.progress.retain(|key, _| key.0 != item);
            scans.nested.remove(&item);
            scans.epoch += 1;
        }
        if let Some(queue) = lane.existing() {
            queue.reprioritize(|key, priority| (key.0 != item).then_some(priority));
            while let Some(done) = queue.try_recv() {
                if done.key.0 != item {
                    take(shown, made_from, failed, failed_from, done.key, done.result);
                }
            }
        }
        shown.retain(|key, _| key.0 != item);
        made_from.remove(&item);
        // a forgotten item's failures are forgotten too: its peaks are made (and may fail) afresh
        failed.retain(|key| key.0 != item);
        failed_from.remove(&item);
        seen.get_mut().unwrap_or_else(|e| e.into_inner()).remove(&item);
    }

    /// Drops every cached peak list. Jobs still running finish into the dropped queue and are discarded.
    pub fn clear(&mut self) {
        *self = PeakCache::default();
    }

    /// The peaks of audio stream `stream` of `item`, submitting the job that makes them when none shows or runs. `ctx`
    /// is what a finished job wakes.
    pub(super) fn request(&self, app: &FilmcraftApp, ctx: Option<&egui::Context>, item: ItemId, stream: usize) -> Option<Arc<Vec<(f32, f32)>>> {
        self.peaks_for(app, ctx, item, stream).map(|p| p.list.clone())
    }

    /// [`request`](Self::request) with the list's largest peak, for the painter.
    pub(super) fn peaks_for(&self, app: &FilmcraftApp, ctx: Option<&egui::Context>, item: ItemId, stream: usize) -> Option<&Peaks> {
        if app.session.project.sequence(item).is_some() {
            return self.request_sequence(app, ctx, item);
        }
        let key = (item, stream);
        if let Some(p) = self.shown.get(&key) {
            return Some(p);
        }
        let queue = self.lane.existing()?;
        if queue.contains(&key) {
            return None;
        }
        // A known-broken source stays unsubmitted (and unshown) until `forget` clears the
        // failure, instead of being re-read to its failure point on every pass. A pending read
        // is not known-failed and does resubmit below.
        if self.known_failed(key, None) {
            return None;
        }
        // No source: try again on a later pass instead of leaving the item pending forever.
        // Source and identity come from one resolution: a second lookup could retry a proxy
        // open the first attempt fell back from, tagging original audio with the proxy path.
        let (src, resolved) = app.session.media.source_and_audio_path(&app.session.project, item, &*app.session.services)?;
        let dur = src.info().duration;
        let wake = ctx.map(Repaint::of);
        let scans = self.scans.clone();
        // The identity the resumed scan must match: the item's record of its original file (path,
        // stamp and content fingerprint), what its proxy was made from, the proxy reference
        // itself (attaching a different proxy changes the effective source), and the resolved
        // audio source's path: toggling proxies changes it only when the proxy actually opens
        // (the pool falls back to the original while it cannot, and retries it on later
        // passes, so "would use a proxy" is not the source the scan read). A relinked file
        // changes it even at the same duration and byte size.
        let identity = app
            .session
            .project
            .resolve_media(item)
            .map(|(_, m, _)| (m.original().map(|r| r.into_owned()), m.proxy_made_from.clone(), m.proxy.clone(), resolved.clone()));
        queue.submit(key, Priority::VISIBLE, move |_| {
            let _wake = wake;
            // The lock is held only to take and put back the progress: never across the reads,
            // which can decode for seconds while `forget` waits on the UI thread.
            let (mut scan, epoch) = {
                let mut scans = scans.lock().unwrap_or_else(|e| e.into_inner());
                (scans.progress.remove(&key).unwrap_or_default(), scans.epoch)
            };
            let r = scan_source(&*src, stream, dur, &identity, &mut scan);
            // a deferred or retryable read resumes from here next pass; a finished scan is done
            if !matches!(r, SourcePeaks::Ready(_) | SourcePeaks::Failed) {
                let mut scans = scans.lock().unwrap_or_else(|e| e.into_inner());
                // a `forget` during the scan bumped the epoch: its progress is stale
                if scans.epoch == epoch {
                    scans.progress.insert(key, scan);
                }
            }
            r.into_outcome(None)
        });
        None
    }

    /// Peaks of a nested sequence's mix, in the same form as a media item's. They are mixed in the background, and again
    /// whenever the sequence's sound changes; until the new ones are ready the old ones stay on show.
    fn request_sequence(&self, app: &FilmcraftApp, ctx: Option<&egui::Context>, item: ItemId) -> Option<&Peaks> {
        let revision = app.session.revision;
        let content = {
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            match seen.get(&item) {
                Some(&(rev, key)) if rev == revision => key,
                _ => {
                    let key = sequence_audio_key(&app.session.project, item);
                    seen.insert(item, (revision, key));
                    key
                }
            }
        };
        let key = (item, 0);
        let have = self.shown.get(&key);
        if have.is_some() && self.made_from.get(&item) == Some(&content) {
            return have;
        }
        // This sound already failed to mix: keep the old peaks on show without re-mixing it on
        // every pass. A changed sound (new content key) or `forget` retries below.
        if self.known_failed(key, Some(content)) {
            return have;
        }
        let Some(queue) = self.lane.existing() else { return have };
        if queue.contains(&key) {
            return have;
        }
        let project = app.session.project.clone();
        // freeze the proxy selection with the job: the identity below is captured against the
        // sources this provider resolves, so the live setting must not change them mid-job
        let provider = app.session.media.provider(project.clone(), app.session.services.clone()).freeze_proxy_selection();
        let wake = ctx.map(Repaint::of);
        let scans = self.scans.clone();
        queue.submit(key, Priority::VISIBLE, move |_| {
            let _wake = wake;
            // the source identity is captured here, in the worker: resolving it on the paint
            // thread would open every uncached eligible proxy before the job even starts
            let frozen = provider.proxy_selection().unwrap_or_else(|| provider.pool.use_proxies());
            let identity = nested_source_identity(&project, item, &provider.pool, &*provider.services, frozen);
            let Some(seq) = project.sequence(item) else { return Outcome::Failed(Some(content)) };
            let sr = seq.settings.sample_rate.max(1);
            let samples = seq.duration().to_units_floor(i64::from(sr)).max(0);
            // Resume this content's grid where a deferred read stopped it (the lock is held
            // only to take/put back the progress, never across the mixes).
            let (mut grid, epoch) = {
                let mut scans = scans.lock().unwrap_or_else(|e| e.into_inner());
                let grid = match scans.nested.remove(&item) {
                    Some((saved_content, saved_identity, g)) if saved_content == content && saved_identity == identity => g,
                    _ => GridProgress::default(),
                };
                (grid, scans.epoch)
            };
            // a failed read fails the grid, so nothing is cached from it and the old peaks stay
            // on show; which kind of failure it was decides the retry: pending retries next
            // pass (resuming the grid), a retryable real failure retries without
            // negative-caching, a permanently broken read is negative-cached for this content.
            // (The checked mix marks this thread pending itself when a read was deferred, and
            // a permanently broken read wins over pending there too, so the flags here never
            // both describe a failure the grid would act differently on.)
            let (mut pending_seen, mut retryable_failed, mut decode_failed) = (false, false, false);
            let list =
                match scan_grid(sr, samples, &mut grid, |start, n| match filmcraft_render::audio::mix_sequence_checked(&project, seq, start, n, &provider) {
                    Ok(buf) => {
                        if filmcraft_media::pending::take() {
                            pending_seen = true;
                            None
                        } else {
                            buf.channels.into_iter().next()
                        }
                    }
                    Err(e) => {
                        if err_is_retryable(&e) {
                            retryable_failed = true;
                        } else {
                            decode_failed = true;
                        }
                        None
                    }
                }) {
                    GridOutcome::Ready(list) => Some(list),
                    GridOutcome::Aborted => None,
                };
            // a resolved source changed under the mixes (a proxy opened mid-grid): the grid
            // may splice two sources, so a finished one is not published and a partial one
            // is not resumed — the grid progress is dropped, and the retry resubmits under
            // the new identity. The recheck runs under the provider's frozen selection, the
            // same one the mixes read through, never the live setting.
            if nested_source_identity(&project, item, &provider.pool, &*provider.services, frozen) != identity {
                grid = GridProgress::default();
                if list.is_some() {
                    pending_seen = true;
                }
            }
            let outcome = match list.filter(|_| !pending_seen) {
                Some(list) => Outcome::Made(Made { list, from: Some(content) }),
                None if decode_failed => Outcome::Failed(Some(content)),
                None if retryable_failed => Outcome::Retryable,
                None if pending_seen => Outcome::Pending,
                None => Outcome::Failed(Some(content)),
            };
            if matches!(outcome, Outcome::Pending | Outcome::Retryable) {
                let mut scans = scans.lock().unwrap_or_else(|e| e.into_inner());
                // a `forget` during the mixes bumped the epoch: its progress is stale
                if scans.epoch == epoch {
                    scans.nested.insert(item, (content, identity, grid));
                }
            }
            outcome
        });
        have
    }
}

/// Takes the finished peak jobs into the cache; once per pass before the Timeline is shown (`clips::pump`).
pub(super) fn pump_peaks(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let PeakCache { shown, made_from, failed, failed_from, lane, .. } = &mut app.tl.peaks;
    let Some(queue) = lane.ready(ctx) else { return };
    // without threads (wasm32) the queue runs nothing by itself: one job a pass
    #[cfg(target_arch = "wasm32")]
    queue.run_inline(1);
    while let Some(done) = queue.try_recv() {
        take(shown, made_from, failed, failed_from, done.key, done.result);
    }
}

/// Takes a finished peak job's outcome into the cache. A made list goes on show (clearing any
/// recorded failure for its key/content). A pending or retryable-failure outcome leaves the
/// cache untouched, so the next pass submits the job again. A permanently failed outcome
/// negative-caches its key (and, for a nested sequence, its content) without touching the peaks
/// on show, so the source is not re-read on every pass until `PeakCache::forget` clears the
/// failure.
fn take(
    shown: &mut HashMap<PeakKey, Peaks>,
    made_from: &mut HashMap<ItemId, u64>,
    failed: &mut HashSet<PeakKey>,
    failed_from: &mut HashMap<ItemId, u64>,
    key: PeakKey,
    outcome: Outcome,
) {
    match outcome {
        Outcome::Made(made) => {
            failed.remove(&key);
            let max = made.list.iter().fold(0f32, |m, (a, b)| m.max(a.abs()).max(b.abs()));
            shown.insert(key, Peaks { list: Arc::new(made.list), max });
            if let Some(from) = made.from {
                made_from.insert(key.0, from);
                failed_from.remove(&key.0);
            }
        }
        Outcome::Pending => {}
        Outcome::Retryable => {}
        Outcome::Failed(from) => match from {
            Some(content) => {
                failed_from.insert(key.0, content);
            }
            None => {
                failed.insert(key);
            }
        },
    }
}

/// Paints the waveform of `it` in the picture of `face`, inside `visible`: the lower part of the clip under the name
/// band, rectified, one column a point. As in Premiere it shows the clip's Volume. `dynamic` is View ▸ Dynamic Audio
/// Waveforms: a logarithmic scale (−48 dB to 0, 0 dB full) instead of the linear one.
pub(super) fn paint(cx: &ContentPainterCx<'_>, face: &ClipFace, visible: Rect, it: &TrackItem, peaks: &Peaks, dynamic: bool) {
    const SAMPLES_PER_PEAK: f64 = 256.0;
    const SAMPLE_RATE: f64 = 48_000.0;
    let body = face.picture;
    let area = Rect::from_min_max(pos2(body.min.x + 1.0, body.min.y), pos2(body.max.x - 1.0, body.max.y - 1.0));
    let shown = visible.intersect(area);
    if shown.width() <= 0.0 || shown.height() <= 0.0 {
        return;
    }
    let fill = face.fill.0;
    let col = Color32::from_rgb(fill.r() / 2, fill.g() / 2, fill.b() / 2);
    let gain = waveform_display_gain(peaks.max, it.gain_db);
    let mut mesh = egui::Mesh::default();
    let dur_px = body.width().max(1.0);
    for x in (shown.min.x.floor() as i32)..(shown.max.x.ceil() as i32) {
        let f0 = (x as f32 - body.min.x) / dur_px;
        let f1 = (x as f32 + 1.0 - body.min.x) / dur_px;
        let t0 = it.start + Tick((it.duration.0 as f64 * f0 as f64) as i64);
        let t1 = it.start + Tick((it.duration.0 as f64 * f1 as f64) as i64);
        let s0 = (it.source_time_at(t0).seconds() * SAMPLE_RATE / SAMPLES_PER_PEAK) as usize;
        let s1 = ((it.source_time_at(t1).seconds() * SAMPLE_RATE / SAMPLES_PER_PEAK) as usize).max(s0 + 1);
        let mut m = 0f32;
        for (a, b) in peaks.list.iter().skip(s0).take(s1 - s0) {
            m = m.max(a.abs()).max(b.abs());
        }
        m *= crate::panels::timeline_volume::gain_at(it, t0);
        let h = if dynamic {
            let db = 20.0 * (m * gain).max(1e-5).log10();
            ((db + 48.0) / 48.0).clamp(0.0, 1.0) * area.height()
        } else {
            (m * gain).clamp(0.0, 1.0) * area.height()
        };
        if h > 0.3 {
            mesh.add_colored_rect(Rect::from_min_max(pos2(x as f32, area.max.y - h), pos2(x as f32 + 1.0, area.max.y)), col);
        }
    }
    cx.data_shapes([Shape::from(mesh)]);
    // channel label box
    let cb = Rect::from_min_size(pos2(body.min.x + 3.0, body.max.y - 11.0), vec2(8.0, 9.0));
    if body.width() > 30.0 {
        cx.data_shapes([Shape::rect_filled(cb, 1.0, Color32::from_black_alpha(160))]);
        cx.painter.text(cb.center(), Align2::CENTER_CENTER, "1", FontId::proportional(7.5), cx.ink());
    }
}

/// Display gain for a clip's waveform: clip gain, plus normalisation of the source to full scale
/// so quiet recordings stay readable, but by at most +12 dB, so a near-silent track (room tone at
/// −50 dBFS, a silent film's empty audio stream) does not look like a loud one.
pub(super) fn waveform_display_gain(source_peak: f32, clip_gain_db: f64) -> f32 {
    const MAX_BOOST: f32 = 3.981_072; // +12 dB
    let boost = (1.0 / source_peak.max(1e-9)).min(MAX_BOOST);
    filmcraft_render::audio::db_to_gain(clip_gain_db) * boost
}

/// A key that changes when the sound of sequence `item` does: its audio segments (clips,
/// transitions, mixer state; see `filmcraft_render::preview::audio_segments`) and its length.
/// Identity of the audio sources a nested sequence's mix reads: every media clip's original
/// FileRecord, what its proxy was made from and the proxy reference itself. A proxy change
/// leaves the sequence's content key unchanged (it excludes proxies), so resumed grid progress
/// is matched on this instead: a different effective source restarts the grid.
fn nested_source_identity(
    project: &filmcraft_project::Project,
    item: ItemId,
    media: &filmcraft_engine::MediaPool,
    services: &dyn filmcraft_engine::Services,
    proxies: bool,
) -> u64 {
    use std::hash::Hasher;
    fn walk(
        project: &filmcraft_project::Project,
        seq_id: ItemId,
        depth: usize,
        resolved: &dyn Fn(&filmcraft_project::Project, ItemId) -> Option<String>,
        seen: &mut HashMap<ItemId, usize>,
        h: &mut std::collections::hash_map::DefaultHasher,
    ) {
        use std::hash::Hash;
        if depth > 16 {
            return;
        }
        // Revisit a sequence reached again at a shallower depth: the deeper visit may have
        // pruned descendants this path can still reach within the depth limit.
        if seen.get(&seq_id).is_some_and(|&d| d <= depth) {
            return;
        }
        seen.insert(seq_id, depth);
        let Some(seq) = project.sequence(seq_id) else { return };
        for track in &seq.audio_tracks {
            for it in &track.items {
                if project.sequence(it.item).is_some() {
                    walk(project, it.item, depth + 1, resolved, seen, h);
                } else if let Some((_, clip, _)) = project.resolve_media(it.item) {
                    // the resolved audio path under the job's (frozen) proxy selection, not
                    // merely "a proxy would be effective": a proxy that cannot open yet leaves
                    // the original serving, and when it later opens the identity must change
                    // so the grid restarts
                    let resolved = resolved(project, it.item);
                    format!("{:?}", (clip.original().map(|r| r.into_owned()), clip.proxy_made_from.clone(), clip.proxy.clone(), resolved)).hash(h);
                }
            }
        }
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let resolved = |project: &filmcraft_project::Project, clip: ItemId| media.audio_source_path_with(project, clip, services, proxies);
    walk(project, item, 0, &resolved, &mut HashMap::new(), &mut h);
    h.finish()
}

fn sequence_audio_key(project: &filmcraft_project::Project, item: ItemId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for seg in filmcraft_render::preview::audio_segments(project, item) {
        (seg.first_sample, seg.samples, seg.hash).hash(&mut h);
    }
    project.sequence(item).map(|q| (q.duration().0, q.settings.sample_rate)).hash(&mut h);
    h.finish()
}

/// Most peaks one waveform keeps (16 Mi pairs, 128 MiB: over 24 hours of audio), and how many it
/// reserves up front. The length comes from the project or the file's header, so it must not
/// size an allocation.
const MAX_PEAKS: usize = 1 << 24;
const INITIAL_PEAKS: usize = 1 << 16;

/// Min/max peaks of `samples` samples at `sr`, `read(start, n)` giving `n` of them from `start`, on the grid media peaks
/// use: one per 256 samples at 48 kHz, whatever the rate. Peak `k` holds the samples from `k·256·sr/48000` to the next
/// peak's, so a painter that reads 256/48000 s a peak finds a sound where it is at 44.1 kHz too, not later and later.
/// `None` when a read fails.
#[cfg(test)]
fn grid_peaks(sr: u32, samples: i64, read: impl FnMut(i64, usize) -> Option<Vec<f32>>) -> Option<Vec<(f32, f32)>> {
    let mut scan = GridProgress::default();
    match scan_grid(sr, samples, &mut scan, read) {
        GridOutcome::Ready(list) => Some(list),
        GridOutcome::Aborted => None,
    }
}

/// Where a nested grid got to, kept across a deferred read so the retry resumes at the failed
/// chunk instead of re-mixing from the start (a range larger than the web reader's cache could
/// otherwise never finish).
#[derive(Default)]
struct GridProgress {
    sr: u32,
    total: u64,
    at: u64,
    peak: (f32, f32),
    next: u64,
    out: Vec<(f32, f32)>,
}

enum GridOutcome {
    Ready(Vec<(f32, f32)>),
    /// A read returned `None` (pending or failed): `scan` keeps its cursor, current bucket and
    /// completed peaks, so the next call resumes at the failed chunk.
    Aborted,
}

/// Continue the grid in `scan` from its cursor: `Ready` with the finished peaks, or `Aborted`
/// when a read fails (the caller tells pending from broken by its own flags).
fn scan_grid(sr: u32, samples: i64, scan: &mut GridProgress, mut read: impl FnMut(i64, usize) -> Option<Vec<f32>>) -> GridOutcome {
    let sr = u64::from(sr.max(1));
    let edge = |k: u64| k.saturating_mul(256).saturating_mul(sr) / 48_000;
    let total = u64::try_from(samples).unwrap_or(0).min(edge(MAX_PEAKS as u64));
    if scan.sr as u64 != sr || scan.total != total {
        *scan = GridProgress {
            sr: sr as u32,
            total,
            at: 0,
            peak: (0.0, 0.0),
            next: edge(1).max(1),
            out: Vec::with_capacity(usize::try_from(total / edge(1).max(1) + 1).unwrap_or(0).min(INITIAL_PEAKS)),
        };
    }
    let chunk = edge(750).max(1);
    while scan.at < scan.total {
        let n = match usize::try_from(chunk.min(scan.total - scan.at)) {
            Ok(n) => n,
            Err(_) => return GridOutcome::Aborted,
        };
        let Ok(start) = i64::try_from(scan.at) else { return GridOutcome::Aborted };
        // a short read is silence where it falls short
        let Some(block) = read(start, n) else { return GridOutcome::Aborted };
        for v in block.into_iter().chain(std::iter::repeat(0.0)).take(n) {
            while scan.at >= scan.next {
                scan.out.push(scan.peak);
                scan.peak = (0.0, 0.0);
                scan.next = edge(scan.out.len() as u64 + 1).max(scan.next + 1);
            }
            scan.peak = (scan.peak.0.min(v), scan.peak.1.max(v));
            scan.at += 1;
        }
    }
    let mut out = std::mem::take(&mut scan.out);
    if scan.total > 0 {
        out.push(scan.peak);
    }
    GridOutcome::Ready(out)
}

/// What reading a whole source for peaks came back with: the peaks, a still-loading read
/// (retry next pass), or a failure (negative-cached by the caller). A failure part-way through
/// never returns the peaks read so far as the clip's whole waveform.
pub(super) enum SourcePeaks {
    Ready(Vec<(f32, f32)>),
    Pending,
    /// A real failure that may clear on its own (cancellation, or media not available right
    /// now): retried next pass, not cached.
    Retryable,
    Failed,
}

impl SourcePeaks {
    /// This read as a peak job's [`Outcome`] for content key `from` (`None` for a media item).
    fn into_outcome(self, from: Option<u64>) -> Outcome {
        match self {
            SourcePeaks::Ready(list) => Outcome::Made(Made { list, from }),
            SourcePeaks::Pending => Outcome::Pending,
            SourcePeaks::Retryable => Outcome::Retryable,
            SourcePeaks::Failed => Outcome::Failed(from),
        }
    }
}

/// Whether `e` reports a read deferred because its bytes are still loading rather than a real
/// failure. The pending message travels inside whatever the container wraps it in.
fn err_is_pending_caused(e: &filmcraft_media::MediaError) -> bool {
    e.to_string().contains(filmcraft_media::pending::WOULD_BLOCK_MESSAGE)
}

/// Whether `e` is a real failure that may clear on its own, rather than a permanently broken
/// source: cancellation or media not available right now. Only permanently broken sources are
/// negative-cached; a retryable failure is simply retried. `MediaError::Io` alone cannot say
/// whether a read failed retryably or permanently, so it is not reclassified here.
fn err_is_retryable(e: &filmcraft_media::MediaError) -> bool {
    matches!(e, filmcraft_media::MediaError::Cancelled | filmcraft_media::MediaError::Offline(_))
}

/// Min/max peaks (one per 256 samples at 48 kHz) of audio stream `stream` of `src`, `dur` long.
#[cfg(test)]
pub(super) fn source_peaks(src: &dyn filmcraft_media::MediaSource, stream: usize, dur: Tick) -> SourcePeaks {
    scan_source(src, stream, dur, &None, &mut ScanProgress::default())
}

/// Identity of the source a scan belongs to: the item's record of its original file (path, stamp
/// and content fingerprint), what its proxy was made from, and the proxy reference itself.
type ScanIdentity = (Option<FileRecord>, Option<FileRecord>, Option<MediaRef>, Option<String>);

/// Peaks scanned so far and the sample the next read starts at: kept across a deferred read so a
/// retry resumes instead of re-reading the whole source.
#[derive(Default)]
struct ScanProgress {
    cursor: usize,
    peaks: Vec<(f32, f32)>,
    /// The scanned range, source size and source identity the progress belongs to: a replaced
    /// source (relink, proxy, reconnect) restarts instead of splicing its peaks onto the old
    /// ones, even when the replacement has the same duration and byte size.
    total: usize,
    file_size: Option<u64>,
    identity: Option<ScanIdentity>,
}

/// Continue the scan in `scan` from its cursor, appending peaks: a deferred (or retryable) read
/// keeps them and the cursor, so the next pass resumes at the failed chunk.
fn scan_source(src: &dyn filmcraft_media::MediaSource, stream: usize, dur: Tick, identity: &Option<ScanIdentity>, scan: &mut ScanProgress) -> SourcePeaks {
    let sr = 48_000u32;
    // clamp in i64 before narrowing, and saturate so the limit itself fits a 32-bit usize
    let total = dur.to_units_floor(sr as i64).max(0).min(MAX_PEAKS.saturating_mul(256) as i64) as usize;
    let file_size = src.info().file_size;
    // the source changed under the saved scan: start over instead of splicing two sources
    if scan.total != total || scan.file_size != file_size || &scan.identity != identity {
        *scan = ScanProgress { total, file_size, identity: identity.clone(), ..Default::default() };
    }
    let mut out = std::mem::take(&mut scan.peaks);
    out.reserve(((total / 256 + 1).min(INITIAL_PEAKS)).saturating_sub(out.len()));
    let chunk = 48_000 * 4;
    let mut s = scan.cursor;
    while s < total {
        let n = chunk.min(total - s);
        // attribute pending per read, as the render leaf reads do: clear any flag an earlier
        // read/job left on this thread first; then this read's own mark (on `Ok`, or on `Err`
        // before checking `err_is_pending_caused`) is consumed, so a real failure is never
        // misread as pending (and a pending failure is never cached as one)
        let _ = filmcraft_media::pending::take();
        match src.audio_stream(stream, s as i64, n, sr) {
            Ok(buf) => {
                if filmcraft_media::pending::take() {
                    scan.cursor = s;
                    scan.peaks = out;
                    return SourcePeaks::Pending;
                }
                let ch = buf.channels.first().cloned().unwrap_or_default();
                for c in ch.chunks(256) {
                    let (lo, hi) = c.iter().fold((0f32, 0f32), |(l, h), v| (l.min(*v), h.max(*v)));
                    out.push((lo, hi));
                }
            }
            Err(e) => {
                let _ = filmcraft_media::pending::take();
                // the failed chunk appended nothing: a retry resumes at this same chunk
                let r = if err_is_pending_caused(&e) {
                    SourcePeaks::Pending
                } else if err_is_retryable(&e) {
                    SourcePeaks::Retryable
                } else {
                    SourcePeaks::Failed
                };
                if !matches!(r, SourcePeaks::Failed) {
                    scan.cursor = s;
                    scan.peaks = out;
                }
                return r;
            }
        }
        s += n;
    }
    SourcePeaks::Ready(out)
}

/// Waveform peaks of audio stream `stream` of `item` (a clip's `audio_stream`), submitting the job that makes them when
/// none shows or runs, for a panel other than the Timeline (the monitors' waveforms). It pumps the peak queue first, as
/// the Timeline does before it draws: with the Timeline hidden nothing else builds the queue or takes its results.
pub(crate) fn request_peaks(app: &mut FilmcraftApp, ctx: &egui::Context, item: ItemId, stream: usize) -> Option<Arc<Vec<(f32, f32)>>> {
    pump_peaks(app, ctx);
    app.tl.peaks.request(app, Some(ctx), item, stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_media::Generator;
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND};

    fn ready_peaks(p: SourcePeaks) -> Vec<(f32, f32)> {
        match p {
            SourcePeaks::Ready(v) => v,
            SourcePeaks::Pending => panic!("expected ready peaks, got pending"),
            SourcePeaks::Retryable => panic!("expected ready peaks, got retryable failure"),
            SourcePeaks::Failed => panic!("expected ready peaks, got failure"),
        }
    }

    #[test]
    fn a_source_claiming_an_absurd_duration_does_not_size_the_peak_buffer() {
        // a color matte has no audio, so the read stops at once; the duration is what must not allocate
        let src = GeneratorSource::new(Generator::ColorMatte { color: [0.0; 4] }, 16, 16, FrameRate::FPS_24, Tick(i64::MAX / 8));
        if let SourcePeaks::Ready(list) = source_peaks(&src, 0, Tick(i64::MAX / 8)) {
            assert!(list.len() <= MAX_PEAKS, "peaks {} <= {MAX_PEAKS}", list.len());
        } // read stopped; nothing to size - and still no oversized buffer
    }

    /// A source whose audio streams are different constants (0.1 for stream 0, 0.5 for stream 1).
    struct TwoStreams(filmcraft_media::MediaInfo);

    impl filmcraft_media::MediaSource for TwoStreams {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.0
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.1; frames]] })
        }
        fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            match stream {
                0 => self.audio(start, frames, sample_rate),
                1 => Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.5; frames]] }),
                _ => Err(filmcraft_media::MediaError::NoStream("audio")),
            }
        }
    }

    #[test]
    fn each_audio_stream_gets_its_own_waveform_peaks() {
        let info = filmcraft_media::MediaInfo {
            name: "two.mkv".into(),
            kind: filmcraft_media::MediaKind::Movie,
            duration: Tick(TICKS_PER_SECOND),
            video: None,
            audio_streams: Vec::new(),
            container: "mkv".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        let src = TwoStreams(info);
        let first = ready_peaks(source_peaks(&src, 0, Tick(TICKS_PER_SECOND)));
        let second = ready_peaks(source_peaks(&src, 1, Tick(TICKS_PER_SECOND)));
        assert!(!first.is_empty() && first.len() == second.len());
        assert!(first.iter().all(|&(_, hi)| (hi - 0.1).abs() < 1e-6), "stream 0 is the quiet one");
        assert!(second.iter().all(|&(_, hi)| (hi - 0.5).abs() < 1e-6), "stream 1 is its own audio, not stream 0 again");
        assert!(matches!(source_peaks(&src, 2, Tick(TICKS_PER_SECOND)), SourcePeaks::Failed), "a missing stream has no peaks");
    }

    fn one_stream_info() -> filmcraft_media::MediaInfo {
        filmcraft_media::MediaInfo {
            name: "broken.mkv".into(),
            kind: filmcraft_media::MediaKind::Movie,
            duration: Tick(10 * TICKS_PER_SECOND),
            video: None,
            audio_streams: Vec::new(),
            container: "mkv".into(),
            start_timecode: None,
            file_size: None,
        }
    }

    /// Reads fine for the first chunk, then a packet fails to decode.
    struct BreaksAfterFirstChunk(filmcraft_media::MediaInfo);

    impl filmcraft_media::MediaSource for BreaksAfterFirstChunk {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.0
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.audio_stream(0, start, frames, sample_rate)
        }
        fn audio_stream(&self, _stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            if start == 0 {
                Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.25; frames]] })
            } else {
                Err(filmcraft_media::MediaError::Decode("bad packet".into()))
            }
        }
    }

    /// A retryable real failure on the first read, then success: retried, not permanently
    /// negative-cached. `Cancelled` is not a permanently broken source.
    struct RetryableOnce(filmcraft_media::MediaInfo, std::sync::atomic::AtomicBool);

    impl filmcraft_media::MediaSource for RetryableOnce {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.0
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.audio_stream(0, start, frames, sample_rate)
        }
        fn audio_stream(&self, _stream: usize, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            if !self.1.swap(true, std::sync::atomic::Ordering::Relaxed) {
                Err(filmcraft_media::MediaError::Cancelled)
            } else {
                Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.1; frames]] })
            }
        }
    }

    #[test]
    fn raw_io_reads_are_not_reclassified_as_retryable_without_discrimination() {
        struct BrokenIo(filmcraft_media::MediaInfo);
        impl filmcraft_media::MediaSource for BrokenIo {
            fn info(&self) -> &filmcraft_media::MediaInfo {
                &self.0
            }
            fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
                Err(filmcraft_media::MediaError::NoStream("video"))
            }
            fn audio(&self, _start: i64, _frames: usize, _sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
                Err(filmcraft_media::MediaError::Io("read failed".into()))
            }
            fn audio_stream(&self, _stream: usize, _start: i64, _frames: usize, _sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
                Err(filmcraft_media::MediaError::Io("read failed".into()))
            }
        }
        let src = BrokenIo(one_stream_info());
        assert!(matches!(source_peaks(&src, 0, Tick(TICKS_PER_SECOND)), SourcePeaks::Failed), "raw Io cannot be split retryable vs permanently broken");
    }

    #[test]
    fn a_retryable_real_failure_retries_without_negative_caching() {
        let src = RetryableOnce(one_stream_info(), std::sync::atomic::AtomicBool::new(false));
        assert!(matches!(source_peaks(&src, 0, Tick(10 * TICKS_PER_SECOND)), SourcePeaks::Retryable), "a retryable real failure retries");
        assert!(matches!(source_peaks(&src, 0, Tick(10 * TICKS_PER_SECOND)), SourcePeaks::Ready(_)), "not permanently negative-cached");
    }

    /// `MediaError::Offline` (media not available right now) is retryable, not permanently
    /// negative-cached.
    struct RetryableOfflineOnce(filmcraft_media::MediaInfo, std::sync::atomic::AtomicBool);

    impl filmcraft_media::MediaSource for RetryableOfflineOnce {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.0
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.audio_stream(0, start, frames, sample_rate)
        }
        fn audio_stream(&self, _stream: usize, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            if !self.1.swap(true, std::sync::atomic::Ordering::Relaxed) {
                Err(filmcraft_media::MediaError::Offline("media not available right now".into()))
            } else {
                Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.1; frames]] })
            }
        }
    }

    #[test]
    fn a_retryable_offline_failure_retries_without_negative_caching() {
        let src = RetryableOfflineOnce(one_stream_info(), std::sync::atomic::AtomicBool::new(false));
        assert!(matches!(source_peaks(&src, 0, Tick(10 * TICKS_PER_SECOND)), SourcePeaks::Retryable), "an offline read retries");
        assert!(matches!(source_peaks(&src, 0, Tick(10 * TICKS_PER_SECOND)), SourcePeaks::Ready(_)), "not permanently negative-cached");
    }

    /// A decode failure part-way through leaves nothing to cache as peaks: the read is a
    /// failure (negative-cached by `take`), never the first chunk's peaks shown as the whole
    /// clip's waveform.
    #[test]
    fn a_decode_failure_part_way_makes_no_peaks_to_cache() {
        let src = BreaksAfterFirstChunk(one_stream_info());
        assert!(
            matches!(source_peaks(&src, 0, Tick(10 * TICKS_PER_SECOND)), SourcePeaks::Failed),
            "the peaks read before the failure must not be returned as the clip's peaks"
        );
    }

    /// Every read is still loading (pending-marked).
    struct StillLoading(filmcraft_media::MediaInfo);

    impl filmcraft_media::MediaSource for StillLoading {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.0
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, _start: i64, _frames: usize, _sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            filmcraft_media::pending::mark();
            Err(filmcraft_media::MediaError::Io("media data is still loading".into()))
        }
    }

    /// A still-loading source: also no peaks, but as pending (retried next pass, never
    /// negative-cached), and the job consumes the pending flag instead of leaving it set on
    /// the pool thread.
    /// A source whose second chunk is deferred once (a web read still loading), then serves.
    struct DefersSecondChunk {
        info: filmcraft_media::MediaInfo,
        starts: std::sync::Mutex<Vec<i64>>,
        deferred: std::sync::atomic::AtomicBool,
    }

    impl filmcraft_media::MediaSource for DefersSecondChunk {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.audio_stream(0, start, frames, sample_rate)
        }
        fn audio_stream(&self, _stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.starts.lock().unwrap_or_else(|e| e.into_inner()).push(start);
            if start > 0 && !self.deferred.swap(true, std::sync::atomic::Ordering::SeqCst) {
                filmcraft_media::pending::mark();
                return Err(filmcraft_media::MediaError::Decode("media data is still loading".into()));
            }
            Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.1; frames]] })
        }
    }

    /// A deferred scan resumes at the chunk it failed on, not from the source's start.
    #[test]
    fn a_deferred_scan_resumes_at_the_deferred_chunk() {
        let src = DefersSecondChunk { info: one_stream_info(), starts: std::sync::Mutex::new(vec![]), deferred: std::sync::atomic::AtomicBool::new(false) };
        let dur = Tick(10 * TICKS_PER_SECOND);
        let mut scan = ScanProgress::default();
        assert!(matches!(scan_source(&src, 0, dur, &None, &mut scan), SourcePeaks::Pending), "the second chunk defers");
        let first: Vec<i64> = src.starts.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let deferred_start = *first.last().expect("the deferred chunk was read");
        assert!(matches!(scan_source(&src, 0, dur, &None, &mut scan), SourcePeaks::Ready(_)), "the retry completes");
        let all: Vec<i64> = src.starts.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(all[first.len()], deferred_start, "the retry resumed at the deferred chunk instead of re-reading from the start");
    }

    /// A nested grid whose read defers mid-way resumes at the deferred chunk: the completed
    /// buckets are kept, the retry does not re-mix from the sequence start.
    #[test]
    fn a_deferred_nested_grid_resumes_at_the_deferred_chunk() {
        let starts = std::sync::Mutex::new(Vec::new());
        let deferred = std::sync::atomic::AtomicBool::new(false);
        let mut read = |start: i64, n: usize| {
            starts.lock().unwrap_or_else(|e| e.into_inner()).push(start);
            if start > 0 && !deferred.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return None;
            }
            Some(vec![0.1; n])
        };
        let mut grid = GridProgress::default();
        assert!(matches!(scan_grid(48_000, 480_000, &mut grid, &mut read), GridOutcome::Aborted), "the second chunk defers");
        let first: Vec<i64> = starts.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(matches!(scan_grid(48_000, 480_000, &mut grid, &mut read), GridOutcome::Ready(_)), "the retry completes");
        let all: Vec<i64> = starts.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(all[first.len()], first[first.len() - 1], "the retry resumed at the deferred chunk instead of re-mixing from the start: {all:?}");
    }

    /// Progress saved for another source is discarded: a replaced source is scanned from its
    /// start instead of splicing its peaks onto the old source's, even when the replacement has
    /// the same range and byte size but a different file identity.
    #[test]
    fn a_replaced_source_restarts_instead_of_splicing_scans() {
        let record = |file: &str| FileRecord { file: file.into(), stamp: None, identity: None };
        let old_identity: Option<ScanIdentity> = Some((Some(record("old.wav")), None, None, Some("old.wav".into())));
        let new_identity: Option<ScanIdentity> = Some((Some(record("new.wav")), None, None, Some("new.wav".into())));
        let src = DefersSecondChunk { info: one_stream_info(), starts: std::sync::Mutex::new(vec![]), deferred: std::sync::atomic::AtomicBool::new(true) };
        // same scanned range and (absent) file size as the retry below: only the identity differs
        let mut scan = ScanProgress { cursor: 192_000, peaks: vec![(0.5, 0.5)], total: 480_000, file_size: None, identity: old_identity };
        assert!(matches!(scan_source(&src, 0, Tick(10 * TICKS_PER_SECOND), &new_identity, &mut scan), SourcePeaks::Ready(_)));
        assert_eq!(src.starts.lock().unwrap_or_else(|e| e.into_inner())[0], 0, "the scan restarted at the source's start, not the old cursor");

        // attaching a different proxy is a different effective source too, even when the
        // original record and its provenance are unchanged
        let proxy_a: Option<ScanIdentity> =
            Some((Some(record("old.wav")), None, Some(MediaRef::File { path: "proxy-a.mp4".into() }), Some("proxy-a.mp4".into())));
        let proxy_b: Option<ScanIdentity> =
            Some((Some(record("old.wav")), None, Some(MediaRef::File { path: "proxy-b.mp4".into() }), Some("proxy-b.mp4".into())));
        let src = DefersSecondChunk { info: one_stream_info(), starts: std::sync::Mutex::new(vec![]), deferred: std::sync::atomic::AtomicBool::new(true) };
        let mut scan = ScanProgress { cursor: 192_000, peaks: vec![(0.5, 0.5)], total: 480_000, file_size: None, identity: proxy_a };
        assert!(matches!(scan_source(&src, 0, Tick(10 * TICKS_PER_SECOND), &proxy_b, &mut scan), SourcePeaks::Ready(_)));
        assert_eq!(src.starts.lock().unwrap_or_else(|e| e.into_inner())[0], 0, "the scan restarted when the effective proxy changed");
    }

    /// `forget` drops the saved scan progress too (and bumps the epoch, so a job finishing after
    /// it does not put it back).
    #[test]
    fn forget_drops_saved_scan_progress() {
        let mut cache = PeakCache::default();
        let key = (ItemId(9), 0);
        {
            let mut scans = cache.scans.lock().unwrap_or_else(|e| e.into_inner());
            scans.progress.insert(key, ScanProgress::default());
            scans.nested.insert(key.0, (42, 7, GridProgress::default()));
        }
        cache.forget(key.0);
        let scans = cache.scans.lock().unwrap_or_else(|e| e.into_inner());
        assert!(scans.progress.is_empty() && scans.nested.is_empty(), "forget drops media and nested scan progress");
    }

    /// A read can complete while an inner read inside it was deferred (e.g. pre-roll priming):
    /// pending-marked `Ok` is a pending read too, retried, never cached as silence.
    #[test]
    fn a_pending_mark_on_ok_read_is_pending() {
        struct PendingMarkedOk(filmcraft_media::MediaInfo);
        impl filmcraft_media::MediaSource for PendingMarkedOk {
            fn info(&self) -> &filmcraft_media::MediaInfo {
                &self.0
            }
            fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
                Err(filmcraft_media::MediaError::NoStream("video"))
            }
            fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
                self.audio_stream(0, start, frames, sample_rate)
            }
            fn audio_stream(&self, _stream: usize, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
                filmcraft_media::pending::mark();
                Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.1; frames]] })
            }
        }
        let _ = filmcraft_media::pending::take();
        let src = PendingMarkedOk(one_stream_info());
        assert!(matches!(source_peaks(&src, 0, Tick(TICKS_PER_SECOND)), SourcePeaks::Pending), "a pending mark on a completed read retries");
        assert!(!filmcraft_media::pending::is_set(), "the deferral was consumed");
    }

    #[test]
    fn a_pending_read_makes_no_peaks_and_clears_the_flag() {
        let _ = filmcraft_media::pending::take();
        let src = StillLoading(one_stream_info());
        assert!(matches!(source_peaks(&src, 0, Tick(TICKS_PER_SECOND)), SourcePeaks::Pending), "a pending read has no peaks yet");
        assert!(!filmcraft_media::pending::is_set(), "the deferral was consumed by leaving the peaks uncached");
    }

    /// Forgetting an item's peaks (Generate Audio Waveform) also drops a result that finished but was not taken yet,
    /// so the next pump does not put the old peaks back; other items' results still arrive.
    #[test]
    fn forget_drops_a_finished_result_not_yet_taken() {
        let ctx = egui::Context::default();
        // jobs run as they are submitted, so both have finished before the forget
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(Arc::new(craft::host::InlineJobs))
            .install(&ctx);
        let mut cache = PeakCache::default();
        let (old, other) = ((ItemId(7), 0), (ItemId(8), 0));
        {
            let queue = cache.lane.ready(&ctx).expect("a queue on the context's host");
            for key in [old, other] {
                queue.submit(key, Priority::VISIBLE, |_| Outcome::Made(Made { list: vec![(-0.5, 0.5)], from: None }));
            }
        }
        cache.forget(old.0);
        let PeakCache { shown, made_from, failed, failed_from, lane, .. } = &mut cache;
        if let Some(queue) = lane.existing() {
            while let Some(done) = queue.try_recv() {
                take(shown, made_from, failed, failed_from, done.key, done.result);
            }
        }
        assert!(cache.get(old).is_none(), "the forgotten item's finished result is gone");
        assert!(cache.get(other).is_some(), "another item's result is kept");
    }

    /// A failed source is negative-cached so later passes do not resubmit it; a pending source
    /// is not, so it does resubmit; `forget` clears the failure so the source is tried again.
    /// Jobs run as they are submitted (InlineJobs), so a resubmission shows as a finished job.
    #[test]
    fn a_failed_source_is_not_resubmitted_until_forgotten_but_a_pending_one_is() {
        let ctx = egui::Context::default();
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(Arc::new(craft::host::InlineJobs))
            .install(&ctx);
        let _ = filmcraft_media::pending::take();
        let mut project = filmcraft_project::Project::new("waveform retries");
        let (failed_item, pending_item) = {
            let mut add = |name: &str| {
                project.add_item(
                    name,
                    filmcraft_project::Label::Iris,
                    filmcraft_project::ItemKind::Media(Box::new(filmcraft_project::MediaClip {
                        media: filmcraft_project::MediaRef::File { path: name.into() },
                        info: one_stream_info(),
                        interpret: Default::default(),
                        mark_in: None,
                        mark_out: None,
                        markers: vec![],
                        offline: false,
                        last_read: None,
                        proxy: None,
                        proxy_made_from: None,
                        identity: None,
                    })),
                    None,
                )
            };
            (add("broken.mkv"), add("loading.mkv"))
        };
        let mut session = filmcraft_engine::Session::default();
        session.project = Arc::new(project);
        session.media.insert(failed_item, Arc::new(BreaksAfterFirstChunk(one_stream_info())));
        session.media.insert(pending_item, Arc::new(StillLoading(one_stream_info())));
        let app = FilmcraftApp::new(session, &ctx);
        let mut cache = PeakCache::default();
        cache.lane.ready(&ctx).expect("a queue on the context's host");
        let pump = |cache: &mut PeakCache| {
            let PeakCache { shown, made_from, failed, failed_from, lane, .. } = cache;
            if let Some(queue) = lane.existing() {
                while let Some(done) = queue.try_recv() {
                    take(shown, made_from, failed, failed_from, done.key, done.result);
                }
            }
        };

        assert!(cache.peaks_for(&app, None, failed_item, 0).is_none());
        assert_eq!(cache.lane.existing().map(|q| q.counts().finished), Some(1), "the first request submitted the failing source");
        pump(&mut cache);
        let failed_key = (failed_item, 0);
        assert!(cache.known_failed(failed_key, None));
        assert!(cache.peaks_for(&app, None, failed_item, 0).is_none());
        assert_eq!(cache.lane.existing().map(|q| q.counts().finished), Some(0), "the second request did not resubmit a known failure");

        assert!(cache.peaks_for(&app, None, pending_item, 0).is_none());
        assert_eq!(cache.lane.existing().map(|q| q.counts().finished), Some(1), "the first pending request submitted");
        pump(&mut cache);
        assert!(!cache.known_failed((pending_item, 0), None), "pending is not a permanent failure");
        assert!(cache.peaks_for(&app, None, pending_item, 0).is_none());
        assert_eq!(cache.lane.existing().map(|q| q.counts().finished), Some(1), "the next pending request resubmitted");
        pump(&mut cache);

        cache.forget(failed_item);
        assert!(cache.peaks_for(&app, None, failed_item, 0).is_none());
        assert_eq!(cache.lane.existing().map(|q| q.counts().finished), Some(1), "forget re-enabled the failed source");
    }

    /// A retryable real failure caches nothing. Only permanently broken sources are
    /// negative-cached.
    #[test]
    fn retryable_real_failures_are_not_negative_cached() {
        let mut cache = PeakCache::default();
        let key = (ItemId(9), 0);
        take(&mut cache.shown, &mut cache.made_from, &mut cache.failed, &mut cache.failed_from, key, Outcome::Retryable);
        assert!(!cache.known_failed(key, None), "a retryable real failure is not negative-cached");
        take(&mut cache.shown, &mut cache.made_from, &mut cache.failed, &mut cache.failed_from, key, Outcome::Retryable);
        assert!(!cache.known_failed(key, None), "a retryable real failure is not negative-cached");
    }

    /// A nested sequence's failed mix is negative-cached for that content only: the same sound
    /// is not re-mixed, a changed sound (new content key) retries, shown peaks are untouched,
    /// and `forget` clears it.
    #[test]
    fn a_failed_nested_mix_is_negative_cached_for_its_content_only() {
        let mut cache = PeakCache::default();
        let key = (ItemId(9), 0);
        take(&mut cache.shown, &mut cache.made_from, &mut cache.failed, &mut cache.failed_from, key, Outcome::Failed(Some(42)));
        assert!(cache.known_failed(key, Some(42)), "the failed content is negative-cached");
        assert!(!cache.known_failed(key, Some(43)), "a changed sound retries");
        assert!(cache.get(key).is_none(), "no peaks were shown or stored for the failure");
        cache.forget(key.0);
        assert!(!cache.known_failed(key, Some(42)), "forget clears the nested failure");
    }

    /// A nested sequence's peaks sit on the 48 kHz grid the painter reads at any rate: a click a minute in lands in
    /// the peak a minute in at 44.1 kHz as at 48 kHz.
    #[test]
    fn nested_peaks_keep_a_sound_in_place_at_44_1_khz() {
        for sr in [44_100u32, 48_000] {
            let click = i64::from(sr) * 60;
            let peaks =
                grid_peaks(sr, i64::from(sr) * 61, |start, n| Some((start..start + n as i64).map(|i| if i == click { 1.0 } else { 0.0 }).collect())).unwrap();
            let at = peaks.iter().position(|(_, hi)| *hi > 0.5).expect("the click has a peak");
            assert_eq!(at, 60 * 48_000 / 256, "at {sr} Hz the click is a minute in");
            assert_eq!(peaks.len(), (61 * 48_000_usize).div_ceil(256), "61 s of peaks at {sr} Hz");
        }
    }

    #[test]
    fn a_nested_sequences_peak_key_changes_with_its_sound_and_not_without() {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let seq_id = s.state.active_sequence.expect("the demo has an active sequence");
        let before = sequence_audio_key(&s.project, seq_id);
        assert_eq!(sequence_audio_key(&s.project, seq_id), before, "the same sequence keeps its key");
        let mut project = (*s.project).clone();
        let clip = project.sequence_mut(seq_id).and_then(|q| q.audio_tracks.iter_mut().flat_map(|t| &mut t.items).next()).expect("the demo has an audio clip");
        clip.start += Tick(TICKS_PER_SECOND);
        assert_ne!(sequence_audio_key(&project, seq_id), before, "moving a sound is a new sound");
    }
}
