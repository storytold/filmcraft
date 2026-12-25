//! The export lookahead: warms the decoder of every clip that starts just ahead of the render
//! cursor, on a background thread, so the seek and the pre-roll a cut would cost happens while
//! the current clip is still being rendered. The renderers later find the frame in the frame
//! cache and the decoder positioned, so the cut costs no stall.
//!
//! It only warms caches and decoder state — it never changes what a frame shows: a warm requests
//! the exact frame and scale the planner would request for the clip's first frame, through the
//! same path. An export therefore stays byte-identical with or without it.
//!
//! The window ahead of the render cursor is ~2 s ([`WINDOW_TICKS`]), the requests are bounded by
//! [`MAX_LIVE`] (queued plus being processed), and the worker thread is stopped the moment the
//! export ends or is cancelled. The warm runs on a plain thread next to the export's renderers,
//! never inside them, and a renderer never waits on it: if the renderer reaches a cut first it
//! takes the request normally, and the same frame is never decoded twice for one source.
//!
//! A clip whose source is the same as a clip being rendered now is never warmed: a lookahead seek
//! would move that decoder off the current clip (and the renderers would re-seek to it). The
//! bounds are only about how many warms are live, never about the frame cache budget — one warm
//! inserts exactly one frame, and the caches trim themselves to their own budget.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashSet, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex, MutexGuard};

#[cfg(not(target_arch = "wasm32"))]
use filmcraft_media::FrameRequest;
use filmcraft_media::SharedSource;
#[cfg(not(target_arch = "wasm32"))]
use filmcraft_media::cancel;
use filmcraft_project::{ClipId, ItemId, ItemKind, Project};
use filmcraft_render::{MAX_NEST_DEPTH, SourceProvider, motion_matrix, source_par, source_size, video_source_time};
use filmcraft_time::{TICKS_PER_SECOND, Tick};

/// The environment variable that turns the lookahead off: `FILMCRAFT_EXPORT_LOOKAHEAD=0`.
pub(crate) const ENV_VAR: &str = "FILMCRAFT_EXPORT_LOOKAHEAD";

/// `FILMCRAFT_EXPORT_LOOKAHEAD=0` turns the lookahead off; anything else (including unset) leaves
/// it on. Spaces around the value are ignored.
pub(crate) fn parse_enabled(value: Option<&str>) -> bool {
    !matches!(value.unwrap_or_default().trim(), "0")
}

/// Whether the lookahead runs for this export (the environment variable, read fresh per export).
pub(crate) fn enabled() -> bool {
    parse_enabled(std::env::var(ENV_VAR).ok().as_deref())
}

/// How far ahead of the render cursor the lookahead looks: ~2 s (the 48 frames it is at 24 fps).
pub(crate) const WINDOW_TICKS: i64 = 2 * TICKS_PER_SECOND;

/// The window of clip starts the lookahead covers: clips starting in `[first_unrendered,
/// window_end)`, where `window_end` is the cursor plus [`WINDOW_TICKS`], capped at the last
/// rendered frame of the export — so a clip that starts at or after the end of the export is
/// never warmed and nothing is decoded past the end.
pub(crate) fn window_for(first_unrendered: Tick, last_rendered: Tick) -> (Tick, Tick) {
    let window_start = first_unrendered;
    let window_end = last_rendered.saturating_add(Tick(1)).min(window_start.saturating_add(Tick(WINDOW_TICKS)));
    (window_start, window_end)
}

/// At most this many warm requests are live (queued plus being processed) at once. One request
/// is never more than the frame cache budget allows: it inserts a single frame.
pub(crate) const MAX_LIVE: usize = 2;

/// One cut's first needed source frame, to be warmed on a background thread.
#[derive(Clone)]
pub(crate) struct Warm {
    /// The clip whose start is warmed (deduped per export).
    pub clip: ClipId,
    /// The source to request on (the same source the renderers use).
    pub src: SharedSource,
    /// Media time of the frame the clip shows first.
    pub time: Tick,
    /// The scale the planner would request for that frame.
    pub scale: f32,
}

impl Warm {
    #[cfg(not(target_arch = "wasm32"))]
    fn request(&self) -> FrameRequest {
        FrameRequest { time: self.time, scale: self.scale }
    }
}

/// What the clips overlapping `[from, to)` on `seq`'s enabled video tracks read: the exclusion for
/// the warms a step plans. A warm for one of these would move a decoder off the current batch and
/// make the foreground wait and seek back.
#[derive(Default)]
pub(crate) struct BatchReads {
    /// The sources of the direct clips in the batch (the renderers read them for this batch, so
    /// asking the provider for them opens nothing the export would not open anyway).
    pub sources: Vec<SharedSource>,
    /// The media items read through nested sequences and multi-camera clips in the batch, found
    /// from the project alone: the provider is never asked for them, so no file is opened and no
    /// lookup is recorded (an export's offline report lists only media the render read).
    pub media: Vec<ItemId>,
}

impl BatchReads {
    fn add_media(&mut self, id: ItemId) {
        if !self.media.contains(&id) {
            self.media.push(id);
        }
    }
}

/// The exclusion for the warms a step plans (see [`BatchReads`]).
///
/// A direct clip contributes its own source. A nested clip — a nested sequence or a multi-camera
/// clip — resolves no source of its own, so its decoders are on the media its own tracks read:
/// every enabled clip in the nested sequence's tracks contributes its media item (through
/// [`Project::resolve_media`], so a subclip counts as its media), followed recursively through
/// nested sequences to [`MAX_NEST_DEPTH`] (the depth the renderer itself draws at). The walk never
/// asks the provider for a nested clip's media: an unused multi-camera angle would otherwise be
/// opened on the export thread, and a missing one would be reported offline although the render
/// never reads it. A nested clip overlapping the batch is taken to read everything its tracks
/// read, every angle of a multi-camera clip included: exact overlap through the clip's time
/// mapping would be more precise, but it is not worth the complexity for a conservative bound —
/// a warm that is skipped costs nothing, a warm that moves a decoder under the foreground does.
/// Graphics, adjustment layers and scripts read no media and contribute nothing (a colour matte
/// is a media clip and resolves like one).
pub(crate) fn current_batch_reads(project: &Project, seq_id: ItemId, from: Tick, to: Tick, sources: &dyn SourceProvider) -> BatchReads {
    let mut reads = BatchReads::default();
    let Some(seq) = project.sequence(seq_id) else { return reads };
    for track in &seq.video_tracks {
        if !track.enabled {
            continue;
        }
        for item in &track.items {
            if !item.enabled || item.end() <= from || item.start >= to {
                continue;
            }
            if matches!(project.item(item.item).map(|p| &p.kind), Some(ItemKind::Sequence(_))) {
                collect_nested_media(project, item, 1, &mut reads);
                continue;
            }
            if let Some(src) = sources.source(item.item)
                && !reads.sources.iter().any(|s| Arc::ptr_eq(s, &src))
            {
                reads.sources.push(src);
            }
        }
    }
    reads
}

/// The media items the clips in `seq_item`'s own tracks read, added to `reads.media` (deduped),
/// without asking any provider. `depth` is the nesting depth of `seq_item` below the outer
/// sequence (1 = the outer sequence's own nest); a nest past [`MAX_NEST_DEPTH`] reads nothing
/// (the renderer draws nothing either), so it contributes nothing. Disabled tracks and clips are
/// skipped, and a multi-camera clip's angles are not separated: the whole sequence's tracks are
/// walked, which is conservative — a warm skipped because of an angle the clip does not show is
/// harmless, and nothing is opened for it.
fn collect_nested_media(project: &Project, seq_item: &filmcraft_project::TrackItem, depth: u32, reads: &mut BatchReads) {
    if depth > MAX_NEST_DEPTH {
        return;
    }
    let Some(seq) = project.item(seq_item.item).and_then(|p| p.as_sequence()) else { return };
    for track in &seq.video_tracks {
        if !track.enabled {
            continue;
        }
        for item in &track.items {
            if !item.enabled {
                continue;
            }
            if matches!(project.item(item.item).map(|p| &p.kind), Some(ItemKind::Sequence(_))) {
                collect_nested_media(project, item, depth + 1, reads);
            } else if let Some((media, _, _)) = project.resolve_media(item.item) {
                reads.add_media(media);
            }
        }
    }
}

/// The warms for every clip whose `start` is inside `[window_start, window_end)`, in track order,
/// one warm per clip. A clip is skipped when it is disabled, on a disabled track, empty, its source
/// does not resolve (graphics, nested sequences — a nested clip is skipped because each warm
/// requests the clip's own source, which a nested clip does not have; its inner clips are excluded
/// from the warms through the caller's `rendered`, see [`current_batch_reads`]), or its
/// source (or, for media read through a nested clip, its media item) is shared with a clip being rendered right now — a lookahead seek would move that
/// decoder off the current clip and the renderers would re-seek to it. Only the earliest cut of each source is warmed: a warm of a
/// later cut would seek that decoder past the earlier one, which the next batch renders first, so
/// the renderer would wait on a speculative decode and seek back (the later cut is warmed by a
/// later step, once the earlier clip is being rendered and the window has moved on). The warms
/// are in start order. `window_end` is the cap the caller puts on the window (nothing is requested
/// past the end), so clips starting at or past it are never warmed.
pub(crate) fn planned_warms(
    project: &Project,
    seq_id: ItemId,
    window_start: Tick,
    window_end: Tick,
    render_scale: f32,
    rendered: &BatchReads,
    sources: &dyn SourceProvider,
) -> Vec<Warm> {
    if window_end <= window_start {
        return Vec::new();
    }
    let Some(seq) = project.sequence(seq_id) else { return Vec::new() };
    let mut warms: Vec<(Tick, Warm)> = Vec::new();
    for track in &seq.video_tracks {
        if !track.enabled {
            continue;
        }
        for item in &track.items {
            if !item.enabled || item.duration.0 <= 0 {
                continue;
            }
            if item.start < window_start || item.start >= window_end {
                continue;
            }
            // media a nested clip in the batch reads: skipped before the provider is asked
            if project.resolve_media(item.item).is_some_and(|(media, _, _)| rendered.media.contains(&media)) {
                continue;
            }
            let Some(src) = sources.source(item.item) else { continue };
            if rendered.sources.iter().any(|s| Arc::ptr_eq(s, &src)) {
                continue;
            }
            let Some(size) = source_size(project, item.item) else { continue };
            // the planner's own request: the same time, the same scale
            let motion = motion_matrix(seq, item, size, source_par(project, item.item), item.effect_time_at(item.start));
            let lin = ((motion.a * motion.a + motion.b * motion.b).sqrt()).max((motion.c * motion.c + motion.d * motion.d).sqrt());
            let scale = (lin * render_scale as f64).clamp(1.0 / 64.0, 1.0) as f32;
            let time = video_source_time(item, item.start, src.info().frame_rate());
            let warm = Warm { clip: item.id, src, time, scale };
            match warms.iter_mut().find(|(_, w)| Arc::ptr_eq(&w.src, &warm.src)) {
                Some(slot) if item.start < slot.0 => *slot = (item.start, warm),
                Some(_) => {}
                None => warms.push((item.start, warm)),
            }
        }
    }
    warms.sort_by_key(|(start, _)| *start);
    warms.into_iter().map(|(_, w)| w).collect()
}

/// The queue and flags of one lookahead, used by the worker thread (which only exists off the web
/// app). `None` on the web app: the lookahead is a no-op there (the web export never overlaps, so
/// there is no render cursor ahead of it to warm).
#[cfg(not(target_arch = "wasm32"))]
struct State {
    pending: Mutex<VecDeque<Warm>>,
    /// Clips already warmed or queued this export (per-export dedup).
    requested: Mutex<HashSet<ClipId>>,
    /// Warms ever enqueued (diagnostic/test).
    enqueued: AtomicUsize,
    /// Live warms (queued plus being processed), bounded by [`MAX_LIVE`].
    live: AtomicUsize,
    /// Set on export end: the worker drains the queue and exits. Shared with the request itself,
    /// so an in-flight decode aborts immediately.
    cancel: Arc<AtomicBool>,
    notify: Condvar,
}

#[cfg(not(target_arch = "wasm32"))]
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A background warm for the export: a bounded queue of cut-ahead requests, processed by one
/// worker thread (spawned lazily, on the first warm). Dropped with the export: the queue is
/// drained and the worker is joined, so a cancelled or finished export leaves nothing behind.
pub(crate) struct Lookahead {
    #[cfg(not(target_arch = "wasm32"))]
    state: Arc<State>,
    #[cfg(not(target_arch = "wasm32"))]
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    enabled: AtomicBool,
}

impl Lookahead {
    /// A lookahead whose warms run on a background thread. `enabled` gates the queue (the
    /// environment variable and `Exporter::set_lookahead`); the worker thread is spawned lazily.
    pub(crate) fn new(enabled: bool) -> Self {
        // the web app has no threads for the warm: the lookahead is a no-op there
        let enabled = enabled && !cfg!(target_arch = "wasm32");
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            state: Arc::new(State {
                pending: Mutex::new(VecDeque::new()),
                requested: Mutex::new(HashSet::new()),
                enqueued: AtomicUsize::new(0),
                live: AtomicUsize::new(0),
                cancel: Arc::new(AtomicBool::new(false)),
                notify: Condvar::new(),
            }),
            #[cfg(not(target_arch = "wasm32"))]
            worker: Mutex::new(None),
            enabled: AtomicBool::new(enabled),
        }
    }

    /// Turn the lookahead on or off. Off means the queue never receives a warm.
    #[cfg(test)]
    pub(crate) fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    /// Whether the lookahead is on: the environment variable is not off, the test knob has not
    /// switched it off, and [`Lookahead::stop`] has not run.
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Stop the worker at once: the queue is drained and any in-flight decode gives up, so a
    /// cancelled or finished export leaves nothing behind.
    pub(crate) fn stop(&self) {
        self.enabled.store(false, Ordering::Relaxed);
        #[cfg(not(target_arch = "wasm32"))]
        {
            // set under the queue's lock: the worker checks the flag and starts waiting under the
            // same lock, so it either sees the flag or is already waiting for this notification
            {
                let _pending = lock(&self.state.pending);
                self.state.cancel.store(true, Ordering::Relaxed);
            }
            self.state.notify.notify_all();
        }
    }

    /// Whether [`Lookahead::stop`] ran (or the lookahead was switched off). Tests.
    #[cfg(test)]
    pub(crate) fn stopped(&self) -> bool {
        !self.enabled.load(Ordering::Relaxed)
    }

    /// Queue warms (deduped per clip, bounded by [`MAX_LIVE`]). Synchronous and non-blocking;
    /// the decode happens on the worker thread. A renderer reaching the frame first takes the
    /// request normally — the warm never blocks it.
    pub(crate) fn enqueue(&self, warms: Vec<Warm>) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.enqueue_on_worker_thread(warms);
        #[cfg(target_arch = "wasm32")]
        let _ = warms;
    }

    /// The queue and the worker thread: off the web app only.
    #[cfg(not(target_arch = "wasm32"))]
    fn enqueue_on_worker_thread(&self, warms: Vec<Warm>) {
        let mut added = 0usize;
        {
            let mut pending = lock(&self.state.pending);
            let mut requested = lock(&self.state.requested);
            for w in warms {
                if requested.contains(&w.clip) {
                    continue;
                }
                if self.state.live.load(Ordering::Relaxed) >= MAX_LIVE {
                    // not yet warmed: leave it for a later step to retry
                    continue;
                }
                requested.insert(w.clip);
                pending.push_back(w);
                self.state.live.fetch_add(1, Ordering::Relaxed);
                added += 1;
            }
        }
        if added == 0 {
            return;
        }
        self.state.enqueued.fetch_add(added, Ordering::Relaxed);
        let mut worker = lock(&self.worker);
        if worker.is_none() {
            let state = Arc::clone(&self.state);
            match std::thread::Builder::new().name("filmcraft-export-lookahead".into()).spawn(move || {
                crate::registry::background_thread_start();
                Self::worker(&state);
            }) {
                Ok(handle) => *worker = Some(handle),
                Err(e) => log::warn!("filmcraft export lookahead: could not spawn the worker thread: {e}"),
            }
        }
        self.state.notify.notify_all();
    }

    /// Warms ever enqueued (tests and diagnostics).
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn enqueued(&self) -> usize {
        self.state.enqueued.load(Ordering::Relaxed)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn worker(state: &State) {
        loop {
            let warm = {
                let mut pending = lock(&state.pending);
                loop {
                    if state.cancel.load(Ordering::Relaxed) {
                        pending.clear();
                        return;
                    }
                    if let Some(w) = pending.pop_front() {
                        break w;
                    }
                    pending = state.notify.wait(pending).unwrap_or_else(|e| e.into_inner());
                }
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                cancel::with_cancel(&state.cancel, || {
                    // Exports decode with exact decoders only (#6446); warming under `with_exact`
                    // populates the cache with the exact decoder the renderer will use, instead of
                    // a tolerance decoder whose cache and state the export would have to discard.
                    cancel::with_exact(true, || {
                        let _ = warm.src.video_frame(warm.request());
                    });
                });
            }));
            if result.is_err() {
                log::warn!("filmcraft export lookahead: warm failed for clip {:?}", warm.clip);
            }
            state.live.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Lookahead {
    fn drop(&mut self) {
        self.stop();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(worker) = lock(&self.worker).take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::reel_project;
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{Generator, MediaSource};
    use filmcraft_project::{Camera, Label, MediaClip, MediaRef, MulticamAudio, MulticamSource, SequenceSettings, TrackKind};
    use filmcraft_render::SourceMap;
    use filmcraft_time::{FrameRate, TimeRange};

    /// Collect the clip ids of the reel's first track in track order.
    fn reel_clips(p: &Project, seq: ItemId) -> Vec<ClipId> {
        p.sequence(seq).unwrap().video_tracks[0].items.iter().map(|i| i.id).collect()
    }

    fn reel_items(p: &Project, seq: ItemId) -> Vec<ItemId> {
        p.sequence(seq).unwrap().video_tracks[0].items.iter().map(|i| i.item).collect()
    }

    /// A media clip item of a generator of `color`, as `(item id, source)`.
    fn media_item(p: &mut Project, color: [f32; 4]) -> (ItemId, GeneratorSource) {
        let g = GeneratorSource::new(Generator::ColorMatte { color }, 320, 180, FrameRate::FPS_24, FrameRate::FPS_24.tick_of(24));
        let info = g.info().clone();
        let id = p.add_item(
            &info.name.clone(),
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: None,
                last_read: None,
            })),
            None,
        );
        (id, g)
    }

    /// An outer timeline `[nested clip 0..24f] [cut on M 48..72f] [cut on unrelated media 72..96f]`:
    /// the nested clip reads media M through its own inner track (the clip is a plain nest, or a
    /// multi-camera clip reading the same media). Returns the project, the outer sequence, the
    /// outer cuts, the media item ids and the map of sources.
    fn nested_batch_project(multicam: bool) -> (Arc<Project>, ItemId, ClipId, ClipId, ItemId, ItemId, SourceMap) {
        let r = FrameRate::FPS_24;
        let mut p = Project::new("nested");
        let (m_id, g_m) = media_item(&mut p, [1.0, 0.0, 0.0, 1.0]);
        let (u_id, g_u) = media_item(&mut p, [0.0, 0.0, 1.0, 1.0]);
        // the nested sequence: two video tracks (the second empty, a camera slot for a test)
        let inner = p.new_sequence("inner", SequenceSettings { width: 320, height: 180, frame_rate: r, ..Default::default() }, 2, 1, None);
        let inner_clip = p.make_track_item(m_id, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
        let q = p.sequence_mut(inner).unwrap();
        q.video_tracks[0].items.push(inner_clip);
        if multicam {
            // a multi-camera source sequence: one camera on its one track, so the clip edits in as
            // a multi-camera clip showing angle 0
            let vtrack = q.video_tracks[0].id;
            q.multicam = Some(MulticamSource {
                cameras: vec![Camera { name: "Cam 1".into(), video_track: Some(vtrack), audio_tracks: vec![], enabled: true, source: None }],
                audio: MulticamAudio::Camera1,
                sync: "sync".into(),
            });
        }
        // the outer sequence: the nested clip, then the two outer cuts
        let cut_m = p.make_track_item(m_id, TrackKind::Video, r.tick_of(48), TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
        let outer = p.new_sequence("outer", SequenceSettings { width: 320, height: 180, frame_rate: r, ..Default::default() }, 1, 1, None);
        let nested_clip = p.make_track_item(inner, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
        let cut_u = p.make_track_item(u_id, TrackKind::Video, r.tick_of(72), TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
        let (cut_m_id, cut_u_id) = (cut_m.id, cut_u.id);
        let q = p.sequence_mut(outer).unwrap();
        q.video_tracks[0].items.push(nested_clip);
        q.video_tracks[0].items.push(cut_m);
        q.video_tracks[0].items.push(cut_u);
        let mut map = SourceMap::default();
        map.0.insert(m_id, Arc::new(g_m));
        map.0.insert(u_id, Arc::new(g_u));
        (Arc::new(p), outer, cut_m_id, cut_u_id, m_id, u_id, map)
    }

    /// The exclusion of a step with a nested sequence clip in the current batch: the nested clip
    /// resolves no source of its own, but it reads media M through its own inner track (whose
    /// clip is in the batch), so an upcoming outer cut on M must not be warmed — a lookahead seek
    /// would move the nested clip's decoder off the batch and the foreground would re-seek. An
    /// outer cut on unrelated media is still warmed.
    #[test]
    fn a_nested_clip_in_the_batch_excludes_the_sources_it_reads() {
        let r = FrameRate::FPS_24;
        let (p, outer, cut_m, cut_u, m_id, _u_id, map) = nested_batch_project(false);
        // the current batch is the nested clip ([0, 24)): the only overlapping clip
        let rendered = current_batch_reads(&p, outer, Tick::ZERO, r.tick_of(24), &map);
        assert_eq!(rendered.media, vec![m_id], "the nested clip's media is in the exclusion");
        assert!(rendered.sources.is_empty(), "nothing was opened for the nested clip");
        // a window starting after the batch covers both outer cuts
        let warms = planned_warms(&p, outer, r.tick_of(24), r.tick_of(96), 1.0, &rendered, &map);
        let ids: Vec<ClipId> = warms.iter().map(|w| w.clip).collect();
        assert!(!ids.contains(&cut_m), "an outer cut on the media the nested clip reads must not be warmed: {ids:?}");
        assert!(ids.contains(&cut_u), "an outer cut on unrelated media is still warmed: {ids:?}");
    }

    /// A multi-camera clip in the current batch reads media M through its own tracks: the same
    /// exclusion, because the planner cannot resolve the clip's media through its own source.
    #[test]
    fn a_multi_camera_clip_in_the_batch_excludes_the_sources_it_reads() {
        let r = FrameRate::FPS_24;
        let (p, outer, cut_m, cut_u, m_id, _u_id, map) = nested_batch_project(true);
        let rendered = current_batch_reads(&p, outer, Tick::ZERO, r.tick_of(24), &map);
        assert_eq!(rendered.media, vec![m_id], "the multi-camera clip's media is in the exclusion");
        assert!(rendered.sources.is_empty(), "nothing was opened for the multi-camera clip");
        let warms = planned_warms(&p, outer, r.tick_of(24), r.tick_of(96), 1.0, &rendered, &map);
        let ids: Vec<ClipId> = warms.iter().map(|w| w.clip).collect();
        assert!(!ids.contains(&cut_m), "an outer cut on the media the multi-camera clip reads must not be warmed: {ids:?}");
        assert!(ids.contains(&cut_u), "an outer cut on unrelated media is still warmed: {ids:?}");
    }

    /// A provider that records every item it is asked for (as the export's recording provider
    /// does for its offline report) and answers from `map`.
    struct Asked<'a> {
        map: &'a SourceMap,
        asked: Mutex<Vec<ItemId>>,
    }

    impl SourceProvider for Asked<'_> {
        fn source(&self, item: ItemId) -> Option<SharedSource> {
            lock(&self.asked).push(item);
            self.map.source(item)
        }
    }

    /// A multi-camera clip in the batch whose second camera is missing (not in the map, as an
    /// offline file) and not the angle the clip shows: building the exclusion never asks the
    /// provider for either camera's media, so the missing angle is neither opened nor recorded,
    /// and planning the warms asks only for the outer cuts starting in the window.
    #[test]
    fn the_exclusion_never_asks_for_the_media_of_a_multi_camera_clip() {
        let r = FrameRate::FPS_24;
        let (p, outer, cut_m, cut_u, m_id, u_id, map) = nested_batch_project(true);
        let mut p = Arc::unwrap_or_clone(p);
        // camera 2: a second track in the multi-camera source, on media that is offline
        let (cam2_id, _) = media_item(&mut p, [0.0, 1.0, 0.0, 1.0]);
        let inner = p.sequence(outer).unwrap().video_tracks[0].items[0].item;
        let cam2_clip = p.make_track_item(cam2_id, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
        let q = p.sequence_mut(inner).unwrap();
        let vtrack = q.video_tracks[1].id;
        q.video_tracks[1].items.push(cam2_clip);
        q.multicam.as_mut().unwrap().cameras.push(Camera {
            name: "Cam 2".into(),
            video_track: Some(vtrack),
            audio_tracks: vec![],
            enabled: true,
            source: None,
        });
        let asked = Asked { map: &map, asked: Mutex::new(Vec::new()) };
        let rendered = current_batch_reads(&p, outer, Tick::ZERO, r.tick_of(24), &asked);
        assert!(lock(&asked.asked).is_empty(), "the exclusion asked the provider for {:?}", lock(&asked.asked));
        assert_eq!(rendered.media, vec![m_id, cam2_id], "both angles count, unopened");
        let warms = planned_warms(&p, outer, r.tick_of(24), r.tick_of(96), 1.0, &rendered, &asked);
        assert_eq!(warms.iter().map(|w| w.clip).collect::<Vec<_>>(), vec![cut_u], "the cut on M is excluded: {cut_m:?}");
        assert_eq!(*lock(&asked.asked), vec![u_id], "only the warmed cut's media was asked for");
    }

    #[test]
    fn warms_the_clips_starting_in_the_window() {
        let (p, seq, m) = reel_project();
        let r = FrameRate::FPS_24;
        // a 2 s window starting after the first clip: it covers clips 2 and 3
        let warms = planned_warms(&p, seq, r.tick_of(24), r.tick_of(72), 1.0, &BatchReads::default(), &m);
        let ids: Vec<ClipId> = warms.iter().map(|w| w.clip).collect();
        let clips = reel_clips(&p, seq);
        assert_eq!(ids, vec![clips[1], clips[2]], "clips 2 and 3 start in the window");
    }

    #[test]
    fn an_empty_window_warms_nothing() {
        let (p, seq, m) = reel_project();
        let r = FrameRate::FPS_24;
        let warms = planned_warms(&p, seq, r.tick_of(24), r.tick_of(24), 1.0, &BatchReads::default(), &m);
        assert!(warms.is_empty());
        let warms = planned_warms(&p, seq, r.tick_of(96), r.tick_of(96), 1.0, &BatchReads::default(), &m);
        assert!(warms.is_empty());
    }

    #[test]
    fn a_cut_sharing_a_running_source_is_not_warmed() {
        let (p, seq, m) = reel_project();
        let r = FrameRate::FPS_24;
        let clips = reel_clips(&p, seq);
        let items = reel_items(&p, seq);
        let running = m.0.get(&items[0]).cloned().expect("clip 1 has a source");
        // clip 2 shares clip 1's source (a cut inside one file): the same source must not be warmed
        let mut shared = m.clone();
        shared.0.insert(items[1], Arc::clone(&running));
        let warms = planned_warms(&p, seq, r.tick_of(24), r.tick_of(96), 1.0, &BatchReads { sources: vec![running], media: vec![] }, &shared);
        assert!(warms.iter().all(|w| w.clip != clips[1]), "clip 2 shares the running source, so it is skipped");
        assert!(warms.iter().any(|w| w.clip == clips[2]), "clips on other sources are warmed");
    }

    #[test]
    fn only_the_earliest_cut_of_a_source_is_warmed() {
        let (p, seq, m) = reel_project();
        let r = FrameRate::FPS_24;
        let clips = reel_clips(&p, seq);
        let items = reel_items(&p, seq);
        // clips 2 and 4 cut into one file; clip 2 (rendered first) is warmed, clip 4 is left for a
        // later step so its seek never moves the decoder past clip 2's frames
        let mut shared = m.clone();
        let src = m.0.get(&items[1]).cloned().expect("clip 2 has a source");
        shared.0.insert(items[3], src);
        let warms = planned_warms(&p, seq, r.tick_of(24), r.tick_of(96), 1.0, &BatchReads::default(), &shared);
        let ids: Vec<ClipId> = warms.iter().map(|w| w.clip).collect();
        assert_eq!(ids, vec![clips[1], clips[2]], "clip 4 shares clip 2's source and starts later");
        // once clip 2 is being rendered, the window has moved on and clip 4 is no longer blocked by it
        let warms = planned_warms(&p, seq, r.tick_of(72), r.tick_of(96), 1.0, &BatchReads::default(), &shared);
        assert_eq!(warms.iter().map(|w| w.clip).collect::<Vec<_>>(), vec![clips[3]]);
    }

    #[test]
    fn disabled_tracks_and_clips_are_skipped() {
        let (p, seq, m) = reel_project();
        let r = FrameRate::FPS_24;
        // a disabled track warms nothing
        let mut q = Arc::unwrap_or_clone(Arc::clone(&p));
        q.sequence_mut(seq).unwrap().video_tracks[0].enabled = false;
        assert!(planned_warms(&q, seq, r.tick_of(24), r.tick_of(96), 1.0, &BatchReads::default(), &m).is_empty());
        // a disabled clip is skipped, the others are warmed
        let mut p2 = Arc::unwrap_or_clone(Arc::clone(&p));
        let target = reel_clips(&p2, seq)[1];
        p2.sequence_mut(seq).unwrap().video_tracks[0].items.iter_mut().find(|i| i.id == target).unwrap().enabled = false;
        let warms = planned_warms(&p2, seq, r.tick_of(24), r.tick_of(96), 1.0, &BatchReads::default(), &m);
        assert!(warms.iter().all(|w| w.clip != target));
        assert_eq!(warms.len(), 2, "clips 3 and 4 are warmed");
    }

    #[test]
    fn nothing_is_requested_past_the_end_of_the_export() {
        let (p, seq, m) = reel_project();
        let r = FrameRate::FPS_24;
        // a fifth clip, starting at the end of the (96-frame) export: the export must never warm it
        let mut p5 = Arc::unwrap_or_clone(Arc::clone(&p));
        let g = GeneratorSource::new(Generator::BlackVideo, 320, 180, r, r.tick_of(24));
        let info = g.info().clone();
        let item = p5.add_item(
            &info.name.clone(),
            filmcraft_project::Label::Iris,
            filmcraft_project::ItemKind::Media(Box::new(filmcraft_project::MediaClip {
                media: filmcraft_project::MediaRef::Generator(g.generator.clone()),
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: None,
                last_read: None,
            })),
            None,
        );
        let v =
            p5.make_track_item(item, filmcraft_project::TrackKind::Video, r.tick_of(96), filmcraft_time::TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
        p5.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
        let mut m5 = m.clone();
        m5.0.insert(item, Arc::new(g));
        let last = r.tick_of(95);
        // the window capped at the end of the export: the fifth clip is never warmed
        let (start, end) = window_for(r.tick_of(60), last);
        assert!(end <= r.tick_of(96), "the window never runs past the end of the export");
        assert!(end > start, "the window is not empty in the middle of the export");
        let warms = planned_warms(&p5, seq, start, end, 1.0, &BatchReads::default(), &m5);
        let clips = reel_clips(&p5, seq);
        assert!(warms.iter().all(|w| w.clip != clips[4]), "the clip past the end is never warmed");
        assert!(warms.iter().any(|w| w.clip == clips[3]), "the clip in the window is warmed");
        // a window starting at the end covers nothing
        let (start, end) = window_for(r.tick_of(96), last);
        assert!(end <= start, "the window is empty at the end of the export");
        assert!(planned_warms(&p5, seq, start, end, 1.0, &BatchReads::default(), &m5).is_empty());
    }

    #[test]
    fn the_window_runs_ahead_of_the_cursor_by_the_window_ticks() {
        let r = FrameRate::FPS_24;
        let first_unrendered = r.tick_of(10);
        let last = r.tick_of(95);
        let (start, end) = window_for(first_unrendered, last);
        assert_eq!(start, first_unrendered);
        assert_eq!(end, first_unrendered + Tick(WINDOW_TICKS));
    }

    #[test]
    fn the_env_var_turns_the_lookahead_off() {
        assert!(parse_enabled(None), "default is on");
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some("true")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some(" 0 ")));
    }

    #[test]
    fn warms_are_queued_at_most_two_at_a_time() {
        let la = Lookahead::new(true);
        let src: SharedSource =
            Arc::new(GeneratorSource::new(Generator::ColorMatte { color: [0.5, 0.5, 0.5, 1.0] }, 16, 16, FrameRate::FPS_24, Tick(TICKS_PER_SECOND)));
        let warm = |id: u64| Warm { clip: ClipId(id), src: Arc::clone(&src), time: Tick::ZERO, scale: 1.0 };
        la.enqueue(vec![warm(1), warm(2), warm(3), warm(4)]);
        assert_eq!(la.enqueued(), 2, "at most two warms are live at once");
    }

    #[test]
    fn a_clip_is_warmed_once_per_export() {
        let la = Lookahead::new(true);
        let src: SharedSource =
            Arc::new(GeneratorSource::new(Generator::ColorMatte { color: [0.5, 0.5, 0.5, 1.0] }, 16, 16, FrameRate::FPS_24, Tick(TICKS_PER_SECOND)));
        la.enqueue(vec![Warm { clip: ClipId(7), src: Arc::clone(&src), time: Tick::ZERO, scale: 1.0 }]);
        la.enqueue(vec![Warm { clip: ClipId(7), src: Arc::clone(&src), time: Tick::ZERO, scale: 1.0 }]);
        assert_eq!(la.enqueued(), 1, "the clip is queued once");
    }

    /// `stop` on a worker that is idle (or about to wait) wakes it: the drop that joins it returns.
    /// Run many times, so a stop landing between the worker's flag check and its wait is covered.
    #[test]
    fn stopping_an_idle_worker_lets_the_drop_return() {
        let src: SharedSource =
            Arc::new(GeneratorSource::new(Generator::ColorMatte { color: [0.5, 0.5, 0.5, 1.0] }, 16, 16, FrameRate::FPS_24, Tick(TICKS_PER_SECOND)));
        let (tx, rx) = std::sync::mpsc::channel();
        let src2 = Arc::clone(&src);
        std::thread::spawn(move || {
            for _ in 0..500 {
                let la = Lookahead::new(true);
                la.enqueue(vec![Warm { clip: ClipId(1), src: Arc::clone(&src2), time: Tick::ZERO, scale: 1.0 }]);
                la.stop();
                drop(la);
            }
            let _ = tx.send(());
        });
        assert!(rx.recv_timeout(std::time::Duration::from_secs(30)).is_ok(), "a stopped worker was never woken; the drop hung in join");
    }

    #[test]
    fn the_off_knob_queues_nothing() {
        let la = Lookahead::new(false);
        let src: SharedSource =
            Arc::new(GeneratorSource::new(Generator::ColorMatte { color: [0.5, 0.5, 0.5, 1.0] }, 16, 16, FrameRate::FPS_24, Tick(TICKS_PER_SECOND)));
        la.enqueue(vec![Warm { clip: ClipId(1), src, time: Tick::ZERO, scale: 1.0 }]);
        assert_eq!(la.enqueued(), 0, "the disabled lookahead queues nothing");
    }

    #[test]
    fn the_warm_asks_for_exactly_what_the_planner_asks_for() {
        let (p, seq, m) = reel_project();
        let r = FrameRate::FPS_24;
        let start = r.tick_of(48);
        let warms = planned_warms(&p, seq, start, r.tick_of(96), 1.0, &BatchReads::default(), &m);
        assert!(!warms.is_empty());
        let seq_ref = p.sequence(seq).unwrap();
        let clip = seq_ref.video_tracks[0].items.iter().find(|i| i.id == warms[0].clip).unwrap();
        let src = m.0.get(&clip.item).cloned().unwrap();
        let expected_time = video_source_time(clip, clip.start, src.info().frame_rate());
        let size = source_size(&p, clip.item).unwrap();
        let motion = motion_matrix(seq_ref, clip, size, source_par(&p, clip.item), clip.effect_time_at(clip.start));
        let lin = ((motion.a * motion.a + motion.b * motion.b).sqrt()).max((motion.c * motion.c + motion.d * motion.d).sqrt());
        let expected_scale = (lin * 1.0_f64).clamp(1.0 / 64.0, 1.0) as f32;
        assert_eq!(warms[0].time, expected_time);
        assert!((warms[0].scale - expected_scale).abs() <= f32::EPSILON);
    }

    /// Lookahead warms run with the exact-picture hint set (#6446), so a source with a tolerance
    /// playback decoder warms the exact decoder the export will read from instead of an inexact
    /// one that the export would have to discard.
    #[test]
    fn warms_request_exact_pictures() {
        struct ExactProbe {
            inner: GeneratorSource,
            seen: Mutex<Option<std::sync::mpsc::Sender<bool>>>,
        }
        impl MediaSource for ExactProbe {
            fn info(&self) -> &filmcraft_media::MediaInfo {
                self.inner.info()
            }
            fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
                if let Some(tx) = lock(&self.seen).take() {
                    let _ = tx.send(cancel::exact());
                }
                self.inner.video_frame(req)
            }
            fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
                self.inner.audio(start, frames, sample_rate)
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let src: SharedSource = Arc::new(ExactProbe {
            inner: GeneratorSource::new(Generator::ColorMatte { color: [0.5, 0.5, 0.5, 1.0] }, 16, 16, FrameRate::FPS_24, Tick(TICKS_PER_SECOND)),
            seen: Mutex::new(Some(tx)),
        });
        let la = Lookahead::new(true);
        la.enqueue(vec![Warm { clip: ClipId(1), src, time: Tick::ZERO, scale: 1.0 }]);
        let exact = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the worker should decode the warm");
        assert!(exact, "lookahead warms must run inside cancel::with_exact(true, ...)");
        drop(la);
    }
}
