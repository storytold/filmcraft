//! Background frame rendering for monitors, thumbnails and playback prefetch.
//!
//! A small pool of worker threads pulls prioritised jobs (the frame on screen first, then the
//! frames playback will need next, then thumbnails). Results land in a byte-budgeted cache keyed
//! by (target, frame, scale, revision); the UI shows the exact frame when ready and otherwise holds
//! the nearest frame it already has, so scrubbing never flashes black and never blocks the UI.
//! Sequence frames inside a rendered segment come from its render preview instead of the live
//! render (see `filmcraft_engine::previews`).
//!
//! Monitor frames don't wait for Warp Stabilizer analyses: a clip that isn't analysed yet is shown
//! unstabilised (the frame is *provisional*), and one analysis thread of the server runs the
//! analyses, one at a time: first those the frame on screen went without and those of the clips
//! under the playhead, then (once the app shows the server its project, [`FrameServer::set_view`])
//! every other enabled Warp Stabilizer of the project, the sequence on screen first, in timeline
//! order, then the other sequences by name, clips nothing of can be seen last. None runs during
//! playback. A background analysis stops (keeping what it read) as soon as the view needs another
//! one, the monitors decode (scrubbing) or a render waits for an analysis (an export). When one finishes, the provisional frames it settles are
//! dropped from the caches and the UI repaints, so the monitors render them again, stabilised.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use web_time::Instant;

use filmcraft_engine::previews::PreviewStore;
use filmcraft_engine::{MediaPool, Services};
use filmcraft_project::{ItemId, Project};
use filmcraft_time::Tick;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// Composite of a sequence at a timeline time.
    Sequence(ItemId),
    /// A single project item at a media time (Source monitor, thumbnails).
    Item(ItemId),
    /// A GPU frame plan of a sequence (decoded layers + transforms), planned for and composited on
    /// a device that runs these caps. A plan made for other caps is another frame: it may hold
    /// steps this device would have to composite on the CPU, on the UI thread.
    SequencePlan(ItemId, filmcraft_render::plan::DeviceCaps),
    /// The Multi-Camera view's angle grid of a multi-camera source at its time: one page (grid
    /// side, 0 = automatic; page) of the shown angles, each at the job's scale.
    MulticamGrid(ItemId, u8, u16),
    /// One angle of a multi-camera source (Edit Cameras thumbnails).
    MulticamAngle(ItemId, u32),
    /// Composite of a sequence rendered live, never from a render preview: previews are
    /// flattened over black, and the monitors' Transparency Grid and Alpha display mode need the
    /// frame's alpha.
    SequenceLive(ItemId),
}

/// Item jobs at this priority or a larger number are background work: thumbnails of the Project
/// panel and the timeline (50) and the Media Browser (40). Monitors and playback use 0..=3. Their
/// decoders are small and are not kept (`filmcraft_media::cancel::with_background`).
pub const BACKGROUND_PRIO: u32 = 40;

/// Whether a job is a thumbnail: a single item at a background priority. Sequence frames are never
/// background, whatever their priority (the scopes ask for the program frame at 40 while playing,
/// and must not turn the program's decoders into small ones).
fn is_background(job: &Job) -> bool {
    background_work(job.prio, job.key.target)
}

fn background_work(prio: u32, target: Target) -> bool {
    prio >= BACKGROUND_PRIO && matches!(target, Target::Item(_))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameKey {
    pub target: Target,
    pub frame: i64,
    /// Output width in pixels (thumbnails) or scale ×1000 (monitors).
    pub size: u32,
    pub revision: u64,
    /// Draft decoding (reduced-resolution playback with Settings ▸ Playback ▸ Draft decoding):
    /// sources may decode approximate non-reference pictures
    /// ([`filmcraft_media::cancel::with_draft`]). Draft frames have their own keys, so a paused
    /// monitor, an export or a render never shows one.
    pub draft: bool,
}

/// Whether a monitor frame is requested with draft decoding ([`FrameKey::draft`]): only while
/// playing, at 1/2 resolution or lower, with the preference on.
pub fn draft_playback(playing: bool, scale: f32, enabled: bool) -> bool {
    enabled && playing && scale <= 0.5
}

/// A rendered frame as sRGB RGBA8: the color is the picture over black and the fourth byte is
/// its alpha ([`filmcraft_render::Image::over_black_with_alpha_rgba8`]).
pub struct Rgba {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Rgba {
    /// The frame as a texture image: opaque (the picture over black), or with its alpha, so what
    /// is painted under it shows through its transparent areas.
    pub fn color_image(&self, alpha: bool) -> egui::ColorImage {
        let pixels = if alpha {
            self.px.as_chunks::<4>().0.iter().map(|p| gamma_premultiplied(*p)).collect()
        } else {
            self.px.as_chunks::<4>().0.iter().map(|p| egui::Color32::from_rgb(p[0], p[1], p[2])).collect()
        };
        egui::ColorImage::new([self.w, self.h], pixels)
    }
}

/// A frame pixel (sRGB of the linear color premultiplied by alpha) as egui's color, which is the
/// sRGB of the straight color multiplied by alpha.
fn gamma_premultiplied([r, g, b, a]: [u8; 4]) -> egui::Color32 {
    match a {
        255 => egui::Color32::from_rgb(r, g, b),
        0 => egui::Color32::TRANSPARENT,
        _ => {
            let straight = |v: u8| straight_srgb(a, v);
            egui::Color32::from_rgba_unmultiplied(straight(r), straight(g), straight(b), a)
        }
    }
}

/// The sRGB of the straight color whose premultiplied value is sRGB `v` at alpha `a`, from a table
/// made on first use: a frame with partial alpha would otherwise take two `powf` per channel per
/// pixel on every upload.
fn straight_srgb(a: u8, v: u8) -> u8 {
    static TABLE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        use egui::ecolor::{gamma_u8_from_linear_f32, linear_f32_from_gamma_u8};
        let mut t = vec![0u8; 256 * 256];
        for a in 1..=255u8 {
            let k = f32::from(a) / 255.0;
            for v in 0..=255u8 {
                if let Some(x) = t.get_mut(usize::from(a) * 256 + usize::from(v)) {
                    *x = gamma_u8_from_linear_f32((linear_f32_from_gamma_u8(v) / k).min(1.0));
                }
            }
        }
        t
    });
    table.get(usize::from(a) * 256 + usize::from(v)).copied().unwrap_or(v)
}

struct Job {
    key: FrameKey,
    queued: Instant,
    /// Set when the job is no longer wanted; sources poll it (`filmcraft_media::cancel`).
    cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Queued by playback prefetch (dropped when playback stops).
    prefetch: bool,
    /// While playing: how far before this frame the frames are late (the playhead's distance;
    /// zero for the frame due now), so a decoder catching up may skip pictures only late frames
    /// need (`filmcraft_media::cancel::with_catch_up`).
    catch_up: Option<Tick>,
    time: Tick,
    /// Output scale relative to the target's frame size.
    scale: f32,
    project: Arc<Project>,
    prio: u32,
    /// The picture slot it is for ([`FrameServer::request_in_view`]).
    view: u32,
}

struct Shared {
    queue: Mutex<VecDeque<Job>>,
    cv: Condvar,
    done: Mutex<Cache>,
    plans: Mutex<PlanCache>,
    /// Running jobs: key, cancel flag, prefetch, view.
    in_flight: Mutex<Vec<(FrameKey, Arc<std::sync::atomic::AtomicBool>, bool, u32)>>,
    /// Per-job timings, collected while profiling is on (benchmarks, `ui.inspect`).
    profiling: AtomicBool,
    records: Mutex<Vec<JobRecord>>,
    /// Running estimate (s) of the per-frame work of playback jobs that is not fetching source
    /// frames: compositing, CPU effects. Frames cannot be ready sooner than this after they are
    /// started, and the workers can finish at most `workers / cost` of them per second.
    render_cost: Mutex<f64>,
    workers: usize,
    /// Always-on counters for `perf.stats`.
    stats: Mutex<FrameStats>,
    /// The GPU compositor uploads 16-bit planes as they are: plans leave them unconverted
    /// ([`filmcraft_gpu::prepare_with`]).
    raw16: AtomicBool,
    /// Set (under the queue lock) when the [`FrameServer`] is dropped: the workers return.
    stop: AtomicBool,
    /// Jobs a worker has taken from the queue (counted under the queue lock) and not yet finished
    /// recording ([`FrameServer::pending_jobs`]).
    taken: AtomicUsize,
    /// Whether an analysis thread runs: without one (wasm32) frames wait for their analyses.
    live_analysis: bool,
    /// Cached frames rendered without Warp Stabilizer analyses they need, and those analyses.
    provisional: Mutex<HashMap<FrameKey, Vec<u64>>>,
    /// What the analysis thread works through ([`analysis_worker`]).
    analyses: Mutex<Analyses>,
    analyses_cv: Condvar,
    /// Names this server's analysis queue ([`filmcraft_render::vfx::set_analysis_queue`]).
    owner: u64,
    /// Provisional frames dropped once their analyses were settled, numbered: the app shows a
    /// frame again only when its key changes, so it must hear that these will look different
    /// ([`FrameServer::settled_frames`]).
    settled_frames: Mutex<SettledFrames>,
}

/// Provisional frames dropped once their analyses were settled ([`FrameServer::settled_frames`]).
#[derive(Default)]
struct SettledFrames {
    /// Bumped with every batch.
    number: u64,
    keys: Vec<FrameKey>,
    /// Keys were let go of unread (more than [`MAX_SETTLED`] waited).
    overflowed: bool,
    /// A frame was announced while still in a cache (tests: the order of [`drop_provisional`]).
    #[cfg(test)]
    announced_cached: bool,
}

/// Most settled frames kept for the app to read.
const MAX_SETTLED: usize = 4096;

/// How long the monitors must have asked for no new frame before background analyses run: the
/// analysis shares a source's decoder with them.
const QUIET: Duration = Duration::from_millis(1000);

/// What the analysis thread works through.
#[derive(Default)]
struct Analyses {
    /// The newest project the server was shown, with the sequence on screen and its playhead.
    view: Option<View>,
    /// The enabled Warp Stabilizers of the view's project, in background order, for its revision
    /// and sequence.
    clips: Vec<filmcraft_render::vfx::StabilizerClip>,
    clips_for: Option<(u64, Option<ItemId>)>,
    /// The analyses of `clips` every clip using them is hidden for ([`Analyses::hidden`]), indexed
    /// when the list is set: the scheduler asks per clip, under the lock the UI thread takes.
    hidden_keys: HashSet<u64>,
    /// Analyses the frames on screen went without, most wanted first.
    current: Vec<u64>,
    /// Clips looked for among the analyses kept from before (memory or disk) without analysing.
    probed: HashSet<u64>,
    /// Analyses that failed this session (the clip went, the analysis panicked): settled for good,
    /// a frame that goes without one doesn't ask for it again, and its frame is final as it is.
    failed: HashSet<u64>,
    /// Analyses run to their end this session (analysed, or no frame to read). The thread keeps
    /// its own record: the render crate keeps only so many finished paths in memory, and would
    /// have it analyse forever on a project with more stabilised clips than that.
    settled: HashSet<u64>,
    /// The analysis running: its key, whether it is a background one, and the flag that stops it.
    running: Option<(u64, bool, Arc<AtomicBool>)>,
    /// Background analysis is on: the app shows the server its project ([`FrameServer::set_view`]).
    background: bool,
    /// The monitors asked for a frame lately: background analyses wait until then.
    quiet_after: Option<Instant>,
    /// Analyses started, in order (tests).
    #[cfg(test)]
    started: Vec<u64>,
}

#[derive(Clone)]
struct View {
    revision: u64,
    project: Arc<Project>,
    sequence: Option<ItemId>,
    playhead: Tick,
    playing: bool,
}

impl Analyses {
    /// Bring the clip list up to date with the view.
    fn refresh(&mut self) {
        let Some(v) = &self.view else { return };
        if self.clips_for == Some((v.revision, v.sequence)) {
            return;
        }
        let clips = filmcraft_render::vfx::stabilizer_clips(&v.project, v.sequence);
        self.clips_for = Some((v.revision, v.sequence));
        self.set_clips(clips);
        let keys: HashSet<u64> = self.clips.iter().map(|c| c.key).collect();
        self.settled.retain(|k| keys.contains(k));
        self.probed.retain(|k| keys.contains(k));
        self.failed.retain(|k| keys.contains(k));
        self.current.retain(|k| keys.contains(k));
    }

    /// Take `clips` as the clip list, and index which of their analyses are hidden.
    fn set_clips(&mut self, clips: Vec<filmcraft_render::vfx::StabilizerClip>) {
        // two clips of the same frames of a source share an analysis: it is needed as soon as
        // one of them can be seen
        let visible: HashSet<u64> = clips.iter().filter(|c| !c.hidden).map(|c| c.key).collect();
        self.hidden_keys = clips.iter().filter(|c| c.hidden && !visible.contains(&c.key)).map(|c| c.key).collect();
        self.clips = clips;
    }

    /// Whether nothing of the clip `key` can be seen ([`filmcraft_render::vfx::StabilizerClip::hidden`]).
    fn hidden(&self, key: u64) -> bool {
        self.hidden_keys.contains(&key)
    }

    /// The analyses the view needs now: those the frame on screen went without, then those of
    /// the clips under the playhead (not hidden ones: the picture doesn't show them).
    fn foreground(&self) -> Vec<u64> {
        let mut keys: Vec<u64> = Vec::new();
        let mut seen = HashSet::new();
        for &k in &self.current {
            if !self.settled.contains(&k) && !self.hidden(k) && seen.insert(k) {
                keys.push(k);
            }
        }
        if let Some(v) = &self.view {
            for c in self.clips.iter().filter(|c| Some(c.sequence) == v.sequence && c.start <= v.playhead && v.playhead < c.end) {
                if !self.settled.contains(&c.key) && !self.hidden(c.key) && seen.insert(c.key) {
                    keys.push(c.key);
                }
            }
        }
        keys
    }

    /// Every analysis still to run, in the order they run: hidden clips last.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    fn order(&self) -> Vec<u64> {
        let mut keys = self.foreground();
        if self.background {
            let mut seen: HashSet<u64> = keys.iter().copied().collect();
            for hidden in [false, true] {
                for c in self.clips.iter().filter(|c| self.hidden(c.key) == hidden) {
                    if !self.settled.contains(&c.key) && seen.insert(c.key) {
                        keys.push(c.key);
                    }
                }
            }
        }
        keys
    }

    /// Whether background analyses may run now.
    fn background_allowed(&self) -> bool {
        self.background
            && !self.view.as_ref().is_some_and(|v| v.playing)
            && self.quiet_after.is_none_or(|t| Instant::now() >= t)
            && !filmcraft_render::vfx::analysis_wanted_elsewhere()
    }

    /// The next analysis to run, and whether it is a background one. None runs during playback.
    #[cfg(not(target_arch = "wasm32"))]
    fn next(&mut self) -> Option<(filmcraft_render::vfx::StabilizerClip, bool)> {
        self.refresh();
        if self.view.as_ref().is_some_and(|v| v.playing) {
            return None;
        }
        let clip = |k: u64| self.clips.iter().find(|c| c.key == k).cloned();
        if let Some(c) = self.foreground().into_iter().find_map(clip) {
            return Some((c, false));
        }
        if !self.background_allowed() {
            return None;
        }
        let left = |hidden: bool| self.clips.iter().find(|c| self.hidden(c.key) == hidden && !self.settled.contains(&c.key)).cloned();
        left(false).or_else(|| left(true)).map(|c| (c, true))
    }

    /// Stop the running analysis when the view no longer needs it first.
    fn preempt(&self) {
        let Some((key, background, cancel)) = &self.running else { return };
        let wanted = self.foreground();
        let gone = self.clips_for.is_some() && !self.clips.iter().any(|c| c.key == *key);
        let playing = self.view.as_ref().is_some_and(|v| v.playing);
        // A foreground run the view no longer wants stops (it goes on later as a background one,
        // which gives way to renders); a background one stops when the view wants another.
        let unwanted = !wanted.contains(key) && (!*background || !wanted.is_empty());
        if gone || playing || unwanted || (*background && !self.background_allowed()) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Take `view` when it is no older than the one held.
    fn take_view(&mut self, view: View) {
        if self.view.as_ref().is_some_and(|v| v.revision > view.revision) {
            return;
        }
        if view.playing {
            self.quiet_after = Some(Instant::now() + QUIET);
        }
        self.view = Some(view);
        self.refresh();
    }
}

/// Cumulative frame-job statistics (`perf.stats`): cheap enough to keep on all the time.
#[derive(Clone, Debug, Default)]
pub struct FrameStats {
    /// Jobs finished (including cancelled ones).
    pub jobs: u64,
    /// Jobs whose decode/render panicked (the worker survives; the frame is not cached).
    pub failed: u64,
    pub cancelled: u64,
    /// Waiting jobs dropped before they started because a newer frame was asked for in their
    /// view ([`FrameServer::request_in_view`]); running ones count as `cancelled`.
    pub replaced: u64,
    /// Jobs served from a render preview.
    pub preview: u64,
    /// Playback prefetch jobs.
    pub prefetch: u64,
    /// Requests answered by a cached frame or one already queued / running.
    pub request_hits: u64,
    /// Requests that queued a new job.
    pub request_misses: u64,
    /// Totals over all jobs (ms): getting source frames (decode), the rest (render), whole job.
    pub source_ms: f64,
    pub render_ms: f64,
    pub job_ms: f64,
    /// The most recent jobs: (source ms, render ms).
    pub recent: VecDeque<(f32, f32)>,
    /// The same jobs' targets and slowest source items, for an estimate of the source being
    /// played ([`FrameServer::plan_lookback`]).
    pub recent_origins: VecDeque<SampleOrigin>,
}

/// Where a frame job's timing sample comes from: its target, and the source item whose fetch took
/// longest (the one that set the job's pace; None when it fetched none, a render preview).
/// Different clips of a sequence share its target, so the target alone does not say which source
/// a sample measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleOrigin {
    pub target: Target,
    pub source: Option<ItemId>,
}

/// The samples of `recent` (one `origins` entry each) that measure `target`'s current source: its
/// samples whose slowest source is that of its newest sample. When playback moves from a fast clip
/// to a slow one, the first sample of the slow clip replaces the whole estimate instead of being
/// outvoted by the fast clip's samples until they age out of the window.
pub fn current_source_samples(recent: &[(f32, f32)], origins: &[SampleOrigin], target: Target) -> Vec<(f32, f32)> {
    let Some(source) = origins.iter().rev().find(|o| o.target == target).map(|o| o.source) else { return Vec::new() };
    recent.iter().zip(origins).filter(|(_, o)| o.target == target && o.source == source).map(|(r, _)| *r).collect()
}

impl FrameStats {
    const RECENT: usize = 256;

    /// JSON for `perf.stats`.
    pub fn to_json(&self) -> serde_json::Value {
        let pct = |f: &dyn Fn(&(f32, f32)) -> f32, p: f64| -> f64 {
            let mut v: Vec<f32> = self.recent.iter().map(f).collect();
            if v.is_empty() {
                return 0.0;
            }
            v.sort_by(|a, b| a.total_cmp(b));
            v[((v.len() - 1) as f64 * p).round() as usize] as f64
        };
        let n = self.jobs.max(1) as f64;
        let req = self.request_hits + self.request_misses;
        serde_json::json!({
            "jobs": self.jobs, "cancelled": self.cancelled, "replaced": self.replaced, "failedJobs": self.failed, "previewJobs": self.preview, "prefetchJobs": self.prefetch,
            "requestHitRate": if req == 0 { 0.0 } else { self.request_hits as f64 / req as f64 },
            "decodeMs": {"mean": self.source_ms / n, "p50": pct(&|r| r.0, 0.5), "p95": pct(&|r| r.0, 0.95)},
            "renderMs": {"mean": self.render_ms / n, "p50": pct(&|r| r.1, 0.5), "p95": pct(&|r| r.1, 0.95)},
            "jobMsMean": self.job_ms / n,
        })
    }
}

/// Timing of one finished frame job (collected while [`FrameServer::set_profiling`] is on).
#[derive(Clone, Copy, Debug)]
pub struct JobRecord {
    pub key: FrameKey,
    pub prio: u32,
    pub queued: Instant,
    pub started: Instant,
    pub finished: Instant,
    /// Thread-CPU time of the whole job (robust to machine load; zero where unsupported).
    pub cpu: Duration,
    /// Wall and thread-CPU time spent getting source frames (decode, including waits on a
    /// source's decoder lock; the decoder's own worker threads are not included in `source_cpu`).
    pub source_wall: Duration,
    pub source_cpu: Duration,
    /// The frame came from a render preview.
    pub preview: bool,
    /// The job was cancelled while running (its result was discarded).
    pub cancelled: bool,
}

/// CPU time consumed by the calling thread (None where the platform has no thread clock).
pub fn thread_cpu_time() -> Option<Duration> {
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        Some(Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
    }
    #[cfg(windows)]
    {
        cpu_time::ThreadTime::try_now().ok().map(|t| t.as_duration())
    }
    #[cfg(not(any(windows, all(unix, not(target_arch = "wasm32")))))]
    {
        None
    }
}

/// CPU time consumed by the whole process, all threads (None where unsupported).
pub fn process_cpu_time() -> Option<Duration> {
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
        Some(Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
    }
    #[cfg(windows)]
    {
        cpu_time::ProcessTime::try_now().ok().map(|t| t.as_duration())
    }
    #[cfg(not(any(windows, all(unix, not(target_arch = "wasm32")))))]
    {
        None
    }
}

thread_local! {
    /// (wall, cpu) spent in source `video_frame` calls by this worker during the current job.
    static SOURCE_TIME: Cell<(Duration, Duration)> = const { Cell::new((Duration::ZERO, Duration::ZERO)) };
    /// The source item whose single fetch took longest during the current job, and that time.
    static SLOWEST_SOURCE: Cell<Option<(ItemId, Duration)>> = const { Cell::new(None) };
    /// This worker is profiling the current job (thread CPU of source calls is measured).
    static PROFILING: Cell<bool> = const { Cell::new(false) };
}

/// Run `f`, adding its wall/CPU time to this thread's source-time accumulator.
fn timed_source<R>(f: impl FnOnce() -> R) -> R {
    timed_source_of(None, f)
}

/// [`timed_source`] for a fetch from `item`, which becomes the job's slowest source if no fetch
/// took longer (see [`SampleOrigin`]).
fn timed_source_of<R>(item: Option<ItemId>, f: impl FnOnce() -> R) -> R {
    let cpu = || if PROFILING.with(Cell::get) { thread_cpu_time().unwrap_or_default() } else { Duration::ZERO };
    let (w0, c0) = (Instant::now(), cpu());
    let r = f();
    let (dw, dc) = (w0.elapsed(), cpu().saturating_sub(c0));
    SOURCE_TIME.with(|s| {
        let (w, c) = s.get();
        s.set((w + dw, c + dc));
    });
    if let Some(item) = item {
        SLOWEST_SOURCE.with(|s| {
            if s.get().is_none_or(|(_, t)| dw > t) {
                s.set(Some((item, dw)));
            }
        });
    }
    r
}

/// A media source of `item` that times its `video_frame` calls (see [`JobRecord::source_wall`]).
struct TimedSource(filmcraft_media::SharedSource, ItemId);

impl filmcraft_media::MediaSource for TimedSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.0.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        timed_source_of(Some(self.1), || self.0.video_frame(req))
    }
    /// The inner source's unturned frame, timed like [`Self::video_frame`].
    fn video_frame_unturned(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<(Arc<filmcraft_frame::VideoFrame>, u8)> {
        timed_source(|| self.0.video_frame_unturned(req))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.0.audio(start, frames, sample_rate)
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.0.audio_stream(stream, start, frames, sample_rate)
    }
}

/// The job's source provider: the pool, with source fetches timed (the time feeds
/// [`FrameServer::render_cost`] and, while profiling, [`JobRecord`]).
struct JobProvider {
    inner: filmcraft_engine::media_pool::PoolProvider,
}

impl filmcraft_render::SourceProvider for JobProvider {
    fn source(&self, item: ItemId) -> Option<filmcraft_media::SharedSource> {
        let s = self.inner.pool.monitor_source(item, self.inner.source(item)?);
        Some(Arc::new(TimedSource(s, item)))
    }
}

/// A GPU frame plan with its layers' texel conversions already done (off the UI thread).
pub struct GpuPlan {
    pub plan: filmcraft_render::plan::FramePlan,
    pub prepared: filmcraft_gpu::PreparedPlan,
}

impl GpuPlan {
    /// Bytes this plan keeps alive (layer frames + converted texels).
    fn bytes(&self) -> usize {
        let frames = self.plan.source_bytes();
        frames + self.prepared.bytes()
    }
}

/// Finished plans, bounded by count and bytes (oldest use evicted first).
#[derive(Default)]
struct PlanCache {
    map: HashMap<FrameKey, (Arc<GpuPlan>, u64, usize)>,
    clock: u64,
    bytes: usize,
}

impl PlanCache {
    const MAX: usize = 96;
    const BUDGET: usize = 1 << 30;

    fn get(&mut self, k: &FrameKey) -> Option<Arc<GpuPlan>> {
        self.clock += 1;
        let clock = self.clock;
        self.map.get_mut(k).map(|(p, used, _)| {
            *used = clock;
            p.clone()
        })
    }

    fn insert(&mut self, k: FrameKey, p: GpuPlan) {
        self.clock += 1;
        let b = p.bytes();
        self.bytes += b;
        if let Some((_, _, old)) = self.map.insert(k, (Arc::new(p), self.clock, b)) {
            self.bytes -= old;
        }
        if self.map.len() > Self::MAX || self.bytes > Self::BUDGET {
            let mut v: Vec<(u64, FrameKey, usize)> = self.map.iter().map(|(k, v)| (v.1, *k, v.2)).collect();
            v.sort_unstable_by_key(|x| x.0);
            for (_, k, b) in v {
                if self.map.len() <= Self::MAX && self.bytes <= Self::BUDGET {
                    break;
                }
                self.map.remove(&k);
                self.bytes -= b;
            }
        }
    }
}

/// How many of the frames last asked for on screen the cache keeps outside its budget: the Program
/// and Source monitors, the Program Monitor's comparison reference, the Reference monitor, and the
/// Trim Monitor's two pictures.
const ON_SCREEN_KEPT: usize = 6;

/// How many of the frames playback has rendered around the playhead the cache keeps outside its
/// budget, per playing monitor: the newest one at or behind the playhead (the picture on screen)
/// and the nearest ones ahead of it. When frames cost more than the frame interval, playback asks
/// for nothing but frames ahead ([`playback_plan`]), and a frame larger than the budget would be
/// evicted as it is cached, before the playhead reaches it.
const PLAYING_KEPT: usize = 4;

/// Monitors playing at once whose frames [`Cache::playing`] keeps: the Program and Source monitors
/// and the Multi-Camera grid.
const PLAYING_MONITORS: usize = 3;

/// A playing monitor asks for its frames on every refresh; one that hasn't for this long has
/// stopped (paused, or closed), and the frames kept for it go back under the budget.
const PLAYING_STALE: Duration = Duration::from_secs(1);

/// A playing monitor's frames that the cache keeps. Once its clock runs, [`PLAYING_KEPT`] of those
/// around `at` (the frame due now), at most `ahead` frames past it in the play direction `dir`;
/// while playback waits to start, the frames it waits for (`preroll`).
#[derive(Clone, Copy, Debug)]
struct Playing {
    at: FrameKey,
    dir: i64,
    ahead: i64,
    /// Waiting to start: the frame step to the next of the [`preroll_frames`] playback waits for.
    preroll: Option<i64>,
    when: Instant,
}

impl Playing {
    /// How many revisions before `at`'s the frame `k` of this monitor is, up to the
    /// [`PLAYING_REVISION_LAG`] the monitor shows; `None` for any other frame.
    fn lag(&self, k: &FrameKey) -> Option<u64> {
        let same = k.target == self.at.target && k.size == self.at.size && k.draft == self.at.draft;
        self.at.revision.checked_sub(k.revision).filter(|lag| same && *lag <= PLAYING_REVISION_LAG)
    }

    /// The frames of `keys` this monitor keeps.
    ///
    /// While playing: the newest at or behind the playhead and the nearest [`PLAYING_KEPT`] − 1 ahead of it. A value
    /// dragged during playback makes every frame's revision an older one by the time it is
    /// rendered, and the monitor shows those ([`FrameServer::recent`]): they take the places frames
    /// of the revision due leave free.
    fn kept<'a>(&self, keys: impl Iterator<Item = &'a FrameKey>) -> Vec<FrameKey> {
        if let Some(step) = self.preroll {
            return keys.filter(|k| self.lag(k) == Some(0) && preroll_frames(self.at.frame, step).any(|f| f == k.frame)).copied().collect();
        }
        // (frames past the playhead, revisions back, frame)
        let mut behind: Option<(i64, u64, FrameKey)> = None;
        let mut ahead: Vec<(i64, u64, FrameKey)> = Vec::new();
        for k in keys {
            let Some(lag) = self.lag(k) else { continue };
            let off = (k.frame - self.at.frame).saturating_mul(self.dir);
            if off <= 0 {
                let shown = lag == 0 || off >= -PLAYING_RECENT_BACK;
                if shown && behind.is_none_or(|(b, l, _)| (off, l) > (b, lag)) {
                    behind = Some((off, lag, *k));
                }
            } else if off <= self.ahead {
                ahead.push((off, lag, *k));
            }
        }
        // the revision due first, then the nearest frame at its newest revision, once each
        ahead.sort_unstable_by_key(|(off, lag, _)| (*lag > 0, *off, *lag));
        let mut kept: Vec<FrameKey> = Vec::with_capacity(PLAYING_KEPT);
        for (_, _, k) in ahead {
            if kept.len() + 1 >= PLAYING_KEPT {
                break;
            }
            if !kept.iter().any(|x| x.frame == k.frame) {
                kept.push(k);
            }
        }
        kept.extend(behind.map(|(_, _, k)| k));
        kept
    }
}

struct Cache {
    map: HashMap<FrameKey, (Arc<Rgba>, u64)>,
    bytes: usize,
    budget: usize,
    clock: u64,
    /// The frames last asked for on screen ([`FrameServer::request`] at `prio` 0, and
    /// [`FrameServer::request_shown`]), newest first.
    /// They are never evicted and don't count against the budget: a frame larger than the budget,
    /// or two monitors' frames that don't fit it together, would otherwise be evicted before they
    /// are shown, asked for again and rendered again on every refresh.
    on_screen: VecDeque<FrameKey>,
    /// The monitors playing now, newest first ([`FrameServer::schedule_playback`]): their frames
    /// around the playhead are kept outside the budget too ([`PLAYING_KEPT`]).
    playing: VecDeque<Playing>,
}

impl Cache {
    fn insert(&mut self, k: FrameKey, v: Arc<Rgba>) {
        self.clock += 1;
        self.bytes += v.px.len();
        if let Some((old, _)) = self.map.insert(k, (v, self.clock)) {
            self.bytes -= old.px.len();
        }
        self.evict();
    }

    /// Back down to 80% of the budget, oldest first, once past it; the frames on screen are kept
    /// and not counted.
    fn evict(&mut self) {
        if self.bytes <= self.budget {
            return;
        }
        let mut protected: HashSet<FrameKey> = self.on_screen.iter().copied().collect();
        for p in &self.playing {
            protected.extend(p.kept(self.map.keys()));
        }
        protected.extend(self.stand_ins());
        let kept: usize = protected.iter().filter_map(|k| self.map.get(k)).map(|(v, _)| v.px.len()).sum();
        if self.bytes > self.budget + kept {
            let mut all: Vec<(u64, FrameKey, usize)> =
                self.map.iter().filter(|(k, _)| !protected.contains(k)).map(|(k, (v, s))| (*s, *k, v.px.len())).collect();
            all.sort_unstable_by_key(|x| x.0);
            for (_, k, b) in all {
                if self.bytes <= self.budget * 8 / 10 + kept {
                    break;
                }
                self.map.remove(&k);
                self.bytes -= b;
            }
        }
    }

    /// The newest frame of each picture on screen that has none of its [`Cache::on_screen`] frames
    /// ready: what the monitor shows meanwhile. A value dragged while paused asks for a frame per
    /// pass, so when one takes longer than [`ON_SCREEN_KEPT`] passes it is no longer among those by
    /// the time it is ready. Jobs for older revisions are left to finish, so a newer revision's may
    /// be ready first: the newest revision is kept, whichever was cached or shown last.
    fn stand_ins(&self) -> Vec<FrameKey> {
        let picture = |k: &FrameKey| (k.target, k.size, k.draft);
        let ready: Vec<_> = self.on_screen.iter().filter(|k| self.map.contains_key(k)).map(picture).collect();
        let waiting: HashSet<_> = self.on_screen.iter().map(picture).filter(|p| !ready.contains(p)).collect();
        let newest = |p: &_| self.map.iter().filter(|(k, _)| picture(k) == *p).max_by_key(|(k, (_, clock))| (k.revision, *clock)).map(|(k, _)| *k);
        waiting.iter().filter_map(newest).collect()
    }

    /// Note `k` as on screen now; the oldest of the kept frames goes back under the budget, and
    /// is evicted now if the budget can't hold it.
    fn show(&mut self, k: FrameKey) {
        if self.on_screen.front() == Some(&k) {
            return;
        }
        self.on_screen.retain(|x| *x != k);
        self.on_screen.push_front(k);
        if self.on_screen.len() > ON_SCREEN_KEPT {
            self.on_screen.truncate(ON_SCREEN_KEPT);
            self.evict();
        }
    }

    /// Note the monitor showing `at` as playing in the direction `dir`, wanting frames up to
    /// `ahead` frames past it, or waiting to start for those `preroll` apart; frames it no longer
    /// keeps go back under the budget.
    fn play(&mut self, at: FrameKey, dir: i64, ahead: i64, preroll: Option<i64>) {
        self.playing.retain(|p| !(p.at.target == at.target && p.at.size == at.size));
        self.playing.push_front(Playing { at, dir, ahead, preroll, when: Instant::now() });
        self.playing.truncate(PLAYING_MONITORS);
        if self.bytes > self.budget {
            self.evict();
        }
    }

    /// Forget the monitors that stopped playing ([`PLAYING_STALE`] before `now`): the frames kept
    /// for them go back under the budget.
    fn drop_stopped(&mut self, now: Instant) {
        let before = self.playing.len();
        self.playing.retain(|p| now.saturating_duration_since(p.when) < PLAYING_STALE);
        if self.playing.len() != before {
            self.evict();
        }
    }
}

pub struct FrameServer {
    shared: Arc<Shared>,
    pub pool: Arc<MediaPool>,
    pub services: Arc<dyn Services>,
    pub previews: Arc<PreviewStore>,
    repaint: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
}

struct FrameRequest<'a> {
    key: FrameKey,
    time: Tick,
    scale: f32,
    project: &'a Arc<Project>,
    priority: u32,
    prefetch: bool,
    catch_up: Option<Tick>,
    /// The picture it is for ([`FrameServer::request_in_view`]); 0 for everything else.
    view: u32,
    /// Shown on screen once it arrives, so the cache keeps it ([`Cache::on_screen`]).
    shown: bool,
}

/// Frames queued ahead of the playhead while playing (and how far ahead a queued job may be
/// before it is dropped as stale).
pub fn prefetch_depth(speed: f64) -> i64 {
    if speed.abs() > 1.5 { 24 } else { 14 }
}

/// Playback starts its clock once this many frames from the playhead are ready, or after
/// the playback start-wait preference (0.5 s by default): otherwise the first frames after Play are due before any decoder had a
/// chance to produce them (a seek decodes from the previous keyframe). Frames that are not ready
/// when the clock starts are dropped to keep to it.
pub const PREROLL_FRAMES: i64 = 6;

/// Frames from one of the [`preroll_frames`] to the next at `speed`, negative in reverse: the
/// frames playback shows.
fn preroll_step(speed: f64) -> i64 {
    (speed.abs().max(1.0) as i64) * if speed < 0.0 { -1 } else { 1 }
}

/// The frames playback from `frame` waits for, `step` apart ([`PREROLL_FRAMES`]).
fn preroll_frames(frame: i64, step: i64) -> impl Iterator<Item = i64> {
    (0..PREROLL_FRAMES).map(move |i| frame + i * step)
}

/// Seconds before a scrubbed-to frame whose frames a seek still decodes in full (see
/// [`FrameServer::request`]); earlier non-reference pictures are skipped on the way.
pub const SCRUB_KEEP_S: f64 = 2.0;

/// How many revisions behind the project a playing monitor's picture may be while the frame due
/// is not ready at the current one (#1673). A value dragged during playback makes a revision per
/// UI pass, so no frame was ever ready at the current revision and the picture froze until the
/// mouse rested; frames of the last few changes are what the monitor shows meanwhile.
pub const PLAYING_REVISION_LAG: u64 = 64;

/// How many frames already played a playing monitor looks back for one of those older revisions.
pub const PLAYING_RECENT_BACK: i64 = 6;

/// The frames [`FrameServer::recent`] looks for, in order: nearest frame first (`key.frame`, then
/// the ones already played: lower frames, or higher ones when `dir` < 0), newest revision first.
fn recent_keys(key: FrameKey, dir: i64, max_back: i64, lag: u64) -> impl Iterator<Item = FrameKey> {
    let back = if dir < 0 { -1 } else { 1 };
    (0..=max_back.max(0))
        .flat_map(move |d| (0..=lag.min(key.revision)).map(move |r| FrameKey { frame: key.frame - d * back, revision: key.revision - r, ..key }))
}

/// Which frames playback asks for, given the per-frame render cost (s), the displayed frame rate
/// and the worker count: `(lead, stride)`. While the workers keep up, every frame from the
/// playhead on (`(1, 1)`). When they cannot (CPU effects slower than real time), `lead` is the
/// first frame ahead of the playhead worth starting (nearer ones would be late however soon they
/// start) and `stride` the spacing the workers can finish in real time: the frames in between
/// are dropped on purpose and evenly, instead of every frame arriving late.
///
/// This is the *render* cost, which spreads over the workers. A source that decodes one picture at
/// a time is a different matter: see [`source_cannot_keep_up`] and [`SOURCE_BOUND_AHEAD`].
pub fn playback_plan(render_cost: f64, fps: f64, workers: usize) -> (i64, i64) {
    let frames_per_job = render_cost * fps;
    let load = frames_per_job * 1.15 / workers.max(1) as f64;
    if load <= 1.0 {
        return (1, 1);
    }
    (frames_per_job.ceil() as i64, load.ceil() as i64)
}

/// Frames queued ahead of the playhead while the source cannot make the frame rate: a short queue.
/// The decoder is the serialized stage, so the queue *is* the latency of every picture — and of a
/// user's scrub, which waits behind it.
pub const SOURCE_BOUND_AHEAD: i64 = 3;

/// How many of the most recent frame jobs the source estimate reads (`source_estimate`): old
/// samples (a burst of scrubs, a previous playback) age out instead of pinning it.
pub const SOURCE_WINDOW: usize = 32;

/// Whether one decoder cannot produce the sequence's frame rate (`source_cost` is one picture's
/// decode plus readback, in seconds; the workers cannot share it).
///
/// Spacing requests out does not help such a source: a long-GOP stream decodes the frames between
/// two requests anyway, so asking further ahead only makes each job costlier to reach, and the
/// picture the user is waiting for (or their own scrub) queues behind those multi-second jobs. What
/// helps is asking for the frames just ahead ([`SOURCE_BOUND_AHEAD`]) and letting the presenter show
/// the newest picture the source has ([`FrameServer::plan_lookback`]) — dropping frames instead of
/// freezing (#2696).
pub fn source_cannot_keep_up(source_cost: f64, fps: f64) -> bool {
    source_cost * fps > 1.0
}

/// The most frames [`FrameServer::plan_lookback`] reaches back: a second at 240 fps. The monitors
/// probe each frame in that range, so a hostile frame rate (zero frame duration: infinite fps)
/// must not turn it into an endless loop.
pub const MAX_LOOKBACK: i64 = 240;

/// Where a monitor may look for a picture while the exact frame is not ready: up to `frames`
/// frames *behind* the playhead in the play direction `dir` (frames already passed: earlier ones
/// forward, later ones in reverse playback, where a picture still finishing is above the playhead).
/// Paused, `dir` is 1: a scrub shows an earlier picture, such as the keyframe a seek decodes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lookback {
    pub frames: i64,
    pub dir: i64,
}

impl Lookback {
    /// Looking back towards earlier frames (paused, forward playback, the reference frame).
    pub fn backward(frames: i64) -> Self {
        Lookback { frames, dir: 1 }
    }

    /// The frames to try instead of `frame`, nearest first.
    pub fn frames_before(self, frame: i64) -> impl Iterator<Item = i64> {
        let dir = if self.dir < 0 { -1 } else { 1 };
        (1..=self.frames.clamp(0, MAX_LOOKBACK)).map(move |d| frame.saturating_sub(d * dir))
    }
}

/// [`FrameServer::plan_lookback`] for a measured picture `latency` (s; None before any job ran)
/// at `fps`: the latency in frames, at least 2, at most a second of frames and [`MAX_LOOKBACK`].
pub fn lookback_frames(latency: Option<f64>, fps: f64) -> i64 {
    let Some(latency) = latency else { return 6 };
    let fps = if fps.is_finite() { fps.clamp(2.0, MAX_LOOKBACK as f64) } else { MAX_LOOKBACK as f64 };
    let frames = latency * fps;
    if frames.is_finite() { frames.ceil().clamp(2.0, fps) as i64 } else { 2 }
}

/// How far from the playhead (in frames, either way) playback keeps jobs for its view: the frames
/// it asks for (`lead + ahead * stride`, times `step`), plus slack for frames asked a refresh ago
/// while it renders. A source-bound playback gets no slack: frames still queued from the deeper
/// render-bound prefetch would otherwise run on the serialized decoder before the short queue.
pub fn playback_span(lead: i64, ahead: i64, stride: i64, step: i64, source_bound: bool) -> i64 {
    let slack = if source_bound { 0 } else { 26 };
    lead.saturating_add(ahead.saturating_mul(stride)).saturating_mul(step).saturating_add(slack)
}

/// Whether playback keeps a job for the frame `off` frames from the playhead (`dir`: the play
/// direction): ahead of the playhead and within `span`, or at most `behind` frames late. Queued
/// jobs get `behind` 0; a source-bound playback lets *running* ones finish while they are within
/// the monitor's look-back ([`FrameServer::plan_lookback`]): a cancelled job's result is dropped,
/// so cancelling the picture a decoder is finishing would leave the monitor nothing newer to show.
pub fn keeps_playback_job(off: i64, dir: i64, span: i64, behind: i64) -> bool {
    let ahead = off.saturating_mul(dir);
    if ahead >= 0 { ahead < span } else { ahead >= behind.saturating_neg() }
}

impl FrameServer {
    /// Settings ▸ Memory ▸ frame cache budget (bytes); evicts down to it right away.
    pub fn set_cache_budget(&self, bytes: usize) {
        let mut c = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
        c.budget = bytes.max(16 << 20);
        if c.bytes > c.budget
            && let Some((k, v)) = c.map.iter().next().map(|(k, (v, _))| (*k, v.clone()))
        {
            // re-inserting an entry runs the eviction pass
            c.insert(k, v);
        }
    }

    /// (bytes cached, budget).
    pub fn cache_usage(&self) -> (usize, usize) {
        let c = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
        (c.bytes, c.budget)
    }

    /// A server with `workers` render threads on native builds. `0` starts none: jobs wait in the
    /// queue (what a backlog looks like to the UI, for tests; on the web the UI pass runs them with
    /// [`FrameServer::pump`]). The scheduling still plans for at least one worker.
    pub fn new(pool: Arc<MediaPool>, services: Arc<dyn Services>, previews: Arc<PreviewStore>, workers: usize) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            done: Mutex::new(Cache { map: HashMap::new(), bytes: 0, budget: 768 << 20, clock: 0, on_screen: VecDeque::new(), playing: VecDeque::new() }),
            plans: Mutex::new(PlanCache::default()),
            in_flight: Mutex::new(Vec::new()),
            profiling: AtomicBool::new(false),
            records: Mutex::new(Vec::new()),
            render_cost: Mutex::new(0.0),
            workers: workers.max(1),
            stats: Mutex::new(FrameStats::default()),
            raw16: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            taken: AtomicUsize::new(0),
            live_analysis: cfg!(not(target_arch = "wasm32")),
            provisional: Mutex::new(HashMap::new()),
            analyses: Mutex::new(Analyses::default()),
            analyses_cv: Condvar::new(),
            owner: {
                static OWNERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                OWNERS.fetch_add(1, Ordering::Relaxed)
            },
            settled_frames: Mutex::new(SettledFrames::default()),
        });
        let repaint: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>> = Arc::new(Mutex::new(None));
        // exactly `workers` threads: a server of none keeps its queue (a backlog, for tests), where
        // one worker would drain cheap jobs within a frame
        #[cfg(not(target_arch = "wasm32"))]
        for i in 0..workers {
            let sh = shared.clone();
            let pool = pool.clone();
            let services = services.clone();
            let rp = repaint.clone();
            let pv = previews.clone();
            std::thread::Builder::new().name(format!("filmcraft-frames-{i}")).spawn(move || worker(sh, pool, services, pv, rp)).ok();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (sh, pool, services, rp, pv) = (shared.clone(), pool.clone(), services.clone(), repaint.clone(), previews.clone());
            let _ = pv;
            std::thread::Builder::new().name("filmcraft-stabilize".into()).spawn(move || analysis_worker(sh, pool, services, rp)).ok();
        }
        #[cfg(target_arch = "wasm32")]
        let _ = workers;
        Self { shared, pool, services, previews, repaint }
    }

    /// The default number of frame workers for this machine.
    pub fn default_workers() -> usize {
        std::thread::available_parallelism().map(|n| n.get().clamp(2, 6)).unwrap_or(3)
    }

    pub fn set_context(&self, ctx: &egui::Context) {
        let mut g = self.repaint.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            let ctx = ctx.clone();
            *g = Some(Box::new(move || ctx.request_repaint()));
        }
    }

    /// Whether finished jobs wake the UI ([`Self::set_context`] has run).
    pub fn wakes_ui(&self) -> bool {
        self.repaint.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Whether the GPU compositor showing the plans uploads 16-bit planes as they are
    /// ([`filmcraft_gpu::GpuCompositor::uploads_raw_16bit`]).
    pub fn set_raw_16bit(&self, on: bool) {
        self.shared.raw16.store(on, Ordering::Relaxed);
    }

    /// Collect a [`JobRecord`] per finished job (benchmarks); `take_records` drains them.
    pub fn set_profiling(&self, on: bool) {
        self.shared.profiling.store(on, Ordering::Relaxed);
    }

    pub fn take_records(&self) -> Vec<JobRecord> {
        std::mem::take(&mut *self.shared.records.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Cumulative job statistics (`perf.stats`).
    pub fn stats(&self) -> FrameStats {
        self.shared.stats.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Worker threads.
    pub fn workers(&self) -> usize {
        self.shared.workers
    }

    /// (cached images, their bytes, cached GPU plans, their bytes).
    pub fn cache_entries(&self) -> (usize, usize, usize, usize) {
        let (n, b) = {
            let c = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
            (c.map.len(), c.bytes)
        };
        let p = self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner);
        (n, b, p.map.len(), p.bytes)
    }

    pub fn get(&self, k: &FrameKey) -> Option<Arc<Rgba>> {
        let mut c = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
        c.clock += 1;
        let clock = c.clock;
        c.map.get_mut(k).map(|(v, s)| {
            *s = clock;
            v.clone()
        })
    }

    pub fn get_plan(&self, k: &FrameKey) -> Option<Arc<GpuPlan>> {
        self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner).get(k)
    }

    /// Whether the exact frame (image or plan) is ready.
    pub fn is_ready(&self, k: &FrameKey) -> bool {
        match k.target {
            Target::SequencePlan(..) => self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner).map.contains_key(k),
            _ => self.shared.done.lock().unwrap_or_else(PoisonError::into_inner).map.contains_key(k),
        }
    }

    /// Whether the cached frame `k` was rendered without a Warp Stabilizer analysis it needs
    /// (it shows the clip unstabilised until the analysis is done).
    pub fn is_provisional(&self, k: &FrameKey) -> bool {
        self.shared.provisional.lock().unwrap_or_else(PoisonError::into_inner).contains_key(k)
    }

    /// The frames dropped since `seen` (a number this returns) because the analyses they lacked
    /// are settled: rendered again, they look different under the same key, so whatever shows
    /// one (a texture, the GPU's last frame) must be redrawn. The flag says more were dropped
    /// than could be listed: everything shown must be redrawn.
    pub fn settled_frames(&self, seen: u64) -> (u64, Vec<FrameKey>, bool) {
        let mut s = self.shared.settled_frames.lock().unwrap_or_else(PoisonError::into_inner);
        if s.number == seen {
            return (seen, Vec::new(), false);
        }
        (s.number, std::mem::take(&mut s.keys), std::mem::take(&mut s.overflowed))
    }

    /// Announce `keys` as settled frames ([`Self::settled_frames`]), for tests.
    #[cfg(test)]
    pub(crate) fn announce_settled_for_test(&self, keys: Vec<FrameKey>) {
        announce_settled(&self.shared, keys);
    }

    /// Whether the cached frame `k` waits for the analysis of a clip it shows: provisional, and
    /// not only for clips hidden under others (the frame looks the same with those; it is
    /// rendered again all the same once they are analysed).
    pub fn waits_for_shown_analysis(&self, k: &FrameKey) -> bool {
        let Some(keys) = self.shared.provisional.lock().unwrap_or_else(PoisonError::into_inner).get(k).cloned() else { return false };
        let a = self.shared.analyses.lock().unwrap_or_else(PoisonError::into_inner);
        keys.iter().any(|key| !a.hidden(*key))
    }

    /// Whether a Warp Stabilizer analysis is running, or one the view needs is still to run.
    pub fn analysing(&self) -> bool {
        let a = self.shared.analyses.lock().unwrap_or_else(PoisonError::into_inner);
        a.running.is_some() || !a.foreground().is_empty()
    }

    /// Show the server the project the user is editing, the sequence on screen and its playhead
    /// (each UI tick): the analysis thread then analyses every enabled Warp Stabilizer of the
    /// project, the clips under the playhead first. No analysis runs while `playing`.
    pub fn set_view(&self, project: &Arc<Project>, revision: u64, sequence: Option<ItemId>, playhead: Tick, playing: bool) {
        let mut a = self.shared.analyses.lock().unwrap_or_else(PoisonError::into_inner);
        let same = a.view.as_ref().is_some_and(|v| {
            v.revision == revision && Arc::ptr_eq(&v.project, project) && v.sequence == sequence && v.playhead == playhead && v.playing == playing
        });
        if same && a.background && !playing {
            return;
        }
        a.background = true;
        // the app's view is the one that counts: no render job's replaces it
        if let Some(v) = &a.view
            && v.revision > revision
        {
            a.view = None;
        }
        a.take_view(View { revision, project: project.clone(), sequence, playhead, playing });
        a.preempt();
        drop(a);
        self.shared.analyses_cv.notify_all();
    }

    /// Nearest cached plan at or before `frame`.
    /// The plan of `key`'s frame, else of the nearest frame within `back` (see [`Lookback`]).
    pub fn nearest_plan(&self, key: FrameKey, back: Lookback) -> Option<(FrameKey, Arc<GpuPlan>)> {
        let mut g = self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner);
        std::iter::once(key.frame).chain(back.frames_before(key.frame)).find_map(|frame| {
            let k = FrameKey { frame, ..key };
            g.get(&k).map(|p| (k, p))
        })
    }

    /// While playing: the cached frame closest to `key.frame` on the side already played (within
    /// `max_back` frames; `dir` -1 plays in reverse, so higher frames lie behind) at the newest
    /// revision from `key.revision` back to `lag` revisions before it, image or plan as
    /// `key.target` renders (#1673). `None` when there is none.
    pub fn recent(&self, key: FrameKey, dir: i64, max_back: i64, lag: u64) -> Option<FrameKey> {
        let keys = recent_keys(key, dir, max_back, lag);
        match key.target {
            Target::SequencePlan(..) => {
                let g = self.shared.plans.lock().unwrap_or_else(|e| e.into_inner());
                keys.into_iter().find(|k| g.map.contains_key(k))
            }
            _ => {
                let c = self.shared.done.lock().unwrap_or_else(|e| e.into_inner());
                keys.into_iter().find(|k| c.map.contains_key(k))
            }
        }
    }

    /// Queue a job unless it is cached, queued or in flight.
    ///
    /// The frame on screen (`prio` 0: scrubbing, a seek) treats frames more than
    /// [`SCRUB_KEEP_S`] before it as not wanted: a decoder seeking from a keyframe skips their
    /// non-reference pictures, while nearby frames stay decoded (and cached) for scrubbing back.
    pub fn request(&self, key: FrameKey, time: Tick, scale: f32, project: &Arc<Project>, prio: u32) {
        let late = (prio == 0).then(|| Tick::from_seconds_f64(SCRUB_KEEP_S));
        self.request_job(FrameRequest { key, time, scale, project, priority: prio, prefetch: false, catch_up: late, view: 0, shown: prio == 0 });
    }

    /// [`FrameServer::request`] for a picture shown next to the frame on screen at a lower `prio`
    /// (the Program Monitor's comparison reference, the Reference monitor): the cache keeps it
    /// like the frame on screen, and asking for it replaces nothing.
    pub fn request_shown(&self, key: FrameKey, time: Tick, scale: f32, project: &Arc<Project>, prio: u32) {
        self.request_job(FrameRequest { key, time, scale, project, priority: prio, prefetch: false, catch_up: None, view: 0, shown: true });
    }

    /// [`FrameServer::request`] at `prio` 0 for one of several pictures of the same target and
    /// size shown at once: `view` names the picture (0 is [`FrameServer::request`]'s). A frame
    /// on screen replaces only the one asked for before in its own view, so the Trim Monitor's
    /// outgoing and incoming pictures at a cut inside one take, and the Slip Monitor's In and Out
    /// frames (one item, one size), don't cancel each other's decode on every refresh while each
    /// still drops the positions a trim or a slip drag has left behind.
    pub fn request_in_view(&self, key: FrameKey, time: Tick, scale: f32, project: &Arc<Project>, view: u32) {
        let view = view.min(SHARED_VIEW - 1);
        let catch_up = Some(Tick::from_seconds_f64(SCRUB_KEEP_S));
        self.request_job(FrameRequest { key, time, scale, project, priority: 0, prefetch: false, catch_up, view, shown: true });
    }

    fn request_job(&self, request: FrameRequest<'_>) {
        let FrameRequest { key, time, scale, project, priority: prio, prefetch, catch_up, view, shown } = request;
        let hit = || self.shared.stats.lock().unwrap_or_else(PoisonError::into_inner).request_hits += 1;
        let cached = {
            let mut c = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
            c.drop_stopped(Instant::now());
            if shown && !prefetch {
                c.show(key);
            }
            c.map.contains_key(&key)
        };
        if cached || self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner).map.contains_key(&key) {
            // back on a frame shown unstabilised: its analyses are the ones wanted now (none for
            // a final one)
            if prio == 0 && !prefetch && self.shared.live_analysis {
                let keys = self.shared.provisional.lock().unwrap_or_else(PoisonError::into_inner).get(&key).cloned();
                wanted_now(&self.shared, &key, keys.unwrap_or_default());
            }
            hit();
            return;
        }
        // Another view asking for the same frame shares the job, which then belongs to neither:
        // the first view moving on must not cancel a frame the other still shows.
        let share = |v: &mut u32| {
            if *v != view {
                *v = SHARED_VIEW;
            }
        };
        if let Some((_, _, running_prefetch, v)) =
            self.shared.in_flight.lock().unwrap_or_else(PoisonError::into_inner).iter_mut().find(|(k, c, ..)| *k == key && !c.load(Ordering::Relaxed))
        {
            // as for a queued job: a frame on screen that playback was prefetching is no longer
            // only prefetch, so stopping playback must not cancel it
            *running_prefetch &= prefetch;
            share(v);
            hit();
            return;
        }
        let mut q = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(j) = q.iter_mut().find(|j| j.key == key) {
            share(&mut j.view);
            j.prio = j.prio.min(prio);
            j.prefetch &= prefetch;
            // the playhead only moves on: the newest (smallest) margin
            j.catch_up = match (j.catch_up, catch_up) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            drop(q);
            hit();
            return;
        }
        self.shared.stats.lock().unwrap_or_else(PoisonError::into_inner).request_misses += 1;
        if prio == 0 && !prefetch {
            // the monitors decode: background analyses (which share the decoders) wait
            let mut a = self.shared.analyses.lock().unwrap_or_else(PoisonError::into_inner);
            a.quiet_after = Some(Instant::now() + QUIET);
            a.preempt();
        }
        if prio == 0 {
            // A new frame on screen for this view replaces the one asked for before: scrubbing
            // asks for one per refresh, and without this the oldest position would decode
            // first (or keep a decoder busy seeking to it) while the newest waits.
            //
            // A job already running for the same frame at an older revision (a value being
            // dragged asks for a new revision per refresh) is left to finish: it needs the same
            // source frames, so it holds no decoder back, and when frames take longer than a
            // refresh, cancelling each one for the next would show nothing until the mouse rests.
            let waiting = q.len();
            q.retain(|j| !(j.prio == 0 && !j.prefetch && same_view((&key, view), (&j.key, j.view))));
            self.shared.stats.lock().unwrap_or_else(PoisonError::into_inner).replaced += waiting.saturating_sub(q.len()) as u64;
            for (k, c, prefetch, v) in self.shared.in_flight.lock().unwrap_or_else(PoisonError::into_inner).iter() {
                if !prefetch && same_view((&key, view), (k, *v)) && k.frame != key.frame {
                    c.store(true, Ordering::Relaxed);
                }
            }
        }
        q.push_back(Job { key, queued: Instant::now(), cancel: Default::default(), prefetch, catch_up, time, scale, project: project.clone(), prio, view });
        drop(q);
        self.shared.cv.notify_one();
    }

    /// Playback scheduling for the monitor showing `key` (the frame due now): request it first,
    /// then the next frames in display order, and drop queued jobs for this target that are
    /// stale (old revision, behind the playhead or too far ahead).
    ///
    /// When frames cost more to render than the frame interval (CPU effects), frames that could
    /// not be ready in time are not started and the workers get evenly spaced frames they can
    /// finish ([`playback_plan`]). While `preroll` (clock not started yet) every frame is wanted.
    pub fn schedule_playback(&self, key: FrameKey, rate: filmcraft_time::FrameRate, scale: f32, project: &Arc<Project>, speed: f64, preroll: bool) {
        let dir = if speed < 0.0 { -1 } else { 1 };
        let step = speed.abs().max(1.0) as i64;
        let fps = rate.as_f64() * speed.abs().max(1.0) / step as f64;
        let (lead, stride) = if preroll { (1, 1) } else { playback_plan(self.render_cost(), fps, self.shared.workers) };
        if lead <= 1 {
            // the frame due now; once the clock runs, the frames before it are late
            self.request_job(FrameRequest {
                key,
                time: rate.tick_of(key.frame),
                scale,
                project,
                priority: 0,
                prefetch: false,
                catch_up: (!preroll && dir > 0).then_some(Tick::ZERO),
                view: 0,
                shown: true,
            });
        }
        // During preroll the clock has not started: only the frames that gate start, not a
        // prefetch run that walks the rest of a LongGOP and evicts the playhead pictures.
        // the frames the monitor shows per second: below 1x that is fewer than the frame rate
        let shown_fps = rate.as_f64() * speed.abs() / step as f64;
        let source_bound = !preroll && source_cannot_keep_up(self.source_cost(key.target), shown_fps);
        let ahead = if preroll {
            (PREROLL_FRAMES - 1).max(0)
        } else if source_bound {
            SOURCE_BOUND_AHEAD
        } else {
            prefetch_depth(speed)
        };
        for i in 0..ahead {
            let f = key.frame + (lead + i * stride) * dir * step;
            if f >= 0 {
                // forward play: frames before the playhead are late (reverse play skips nothing)
                let late = (!preroll && dir > 0).then(|| rate.tick_of(f) - rate.tick_of(key.frame));
                self.request_job(FrameRequest {
                    key: FrameKey { frame: f, ..key },
                    time: rate.tick_of(f),
                    scale,
                    project,
                    priority: i as u32 + 1,
                    prefetch: true,
                    catch_up: late,
                    view: 0,
                    shown: false,
                });
            }
        }
        let (target, rev, cur) = (key.target, key.revision, key.frame);
        let span = playback_span(lead, ahead, stride, step, source_bound);
        // Frames rendered ahead stay cached until the playhead reaches them, even past the budget
        // (a frame larger than it, #5670): with `lead` > 1 none of them was asked for as shown.
        // Preroll keeps exactly the frames `preroll_ready` waits for, or it could never be ready.
        let waiting = preroll.then_some(preroll_step(speed));
        self.shared.done.lock().unwrap_or_else(PoisonError::into_inner).play(key, dir, span, waiting);
        let behind = if source_bound { self.plan_lookback(key.target, rate.as_f64()) } else { 0 };
        let wanted = |k: &FrameKey, behind| keeps_playback_job(k.frame - cur, dir, span, behind);
        // Queued jobs of an older revision are dropped, but one already rendering a frame still
        // ahead is left to finish (#1673): a value dragged during playback asks for a new
        // revision on every pass, and cancelling those jobs each time left nothing ever ready.
        self.retain_jobs(
            |k| k.target != target || (k.revision == rev && wanted(k, 0)),
            |k| k.target != target || (k.revision.saturating_add(PLAYING_REVISION_LAG) >= rev && k.revision <= rev && wanted(k, behind)),
        );
    }

    /// Whether playback can start at `key`: the next [`PREROLL_FRAMES`] frames (up to `last`)
    /// are ready.
    pub fn preroll_ready(&self, key: FrameKey, speed: f64, last: i64) -> bool {
        preroll_frames(key.frame, preroll_step(speed)).filter(|f| *f >= 0 && *f <= last).all(|f| self.is_ready(&FrameKey { frame: f, ..key }))
    }

    /// The estimate playback paces on, from the recent frame jobs' source phase (ms, oldest
    /// first): `(cost, latency)`, both in seconds.
    ///
    /// `cost` is the decoder's own time for one picture, taken as a low quantile: the job that
    /// waited least for its turn is the one not queued behind others, so waiting does not feed back
    /// into the plan (a deep queue would otherwise keep raising the estimate). `latency` is the
    /// median, which *is* what a picture waits when the source is behind — what the monitor's
    /// lookback needs.
    ///
    /// Only the most recent [`SOURCE_WINDOW`] jobs count, so a burst of scrubs (each seeking from a
    /// keyframe, seconds long) ages out instead of pinning the estimate at "cannot keep up".
    pub fn source_estimate(recent: &[(f32, f32)]) -> Option<(f64, f64)> {
        let tail = recent.len().saturating_sub(SOURCE_WINDOW);
        let mut v: Vec<f32> = recent.get(tail..)?.iter().map(|r| r.0).collect();
        if v.is_empty() {
            return None;
        }
        v.sort_by(|a, b| a.total_cmp(b));
        // `.get` per AGENTS §0.4: a quantile of a sorted non-empty vector, never an index panic
        let at = |q: f64| f64::from(v.get(((v.len() - 1) as f64 * q).round() as usize).copied().unwrap_or(0.0)) / 1e3;
        Some((at(0.1), at(0.5)))
    }

    /// [`source_estimate`](Self::source_estimate) of this server's recent jobs for `target`'s
    /// current source ([`current_source_samples`]): thumbnails, another monitor's frames or another
    /// clip of the sequence say nothing about the source being played.
    fn source_estimate_now(&self, target: Target) -> Option<(f64, f64)> {
        let st = self.shared.stats.lock().unwrap_or_else(PoisonError::into_inner);
        let (recent, origins): (Vec<(f32, f32)>, Vec<SampleOrigin>) = (st.recent.iter().copied().collect(), st.recent_origins.iter().copied().collect());
        drop(st);
        Self::source_estimate(&current_source_samples(&recent, &origins, target))
    }

    /// The current per-frame source cost estimate (s) of `target`, see [`playback_plan`].
    fn source_cost(&self, target: Target) -> f64 {
        self.source_estimate_now(target).map_or(0.0, |(cost, _)| cost)
    }

    /// How far behind the playhead a plan may be and still be worth showing, in frames: the measured
    /// latency of a picture, bounded to a second of frames.
    ///
    /// A second is deliberate: seeking in a long-GOP stream decodes from the previous keyframe
    /// (0.96 s in the reporter's clip), so showing that keyframe while the exact frame decodes is
    /// what makes a scrub feel immediate — while anything older is a different shot. It also covers
    /// a source that cannot make the frame rate: the monitor shows the newest picture it has rather
    /// than freezing (#2696).
    pub fn plan_lookback(&self, target: Target, fps: f64) -> i64 {
        lookback_frames(self.source_estimate_now(target).map(|(_, latency)| latency), fps)
    }

    /// The current per-frame render cost estimate (s), see [`playback_plan`].
    pub fn render_cost(&self) -> f64 {
        *self.shared.render_cost.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drop queued jobs that fail `keep` (e.g. stale revisions or frames far from the playhead).
    /// Jobs already running for such frames are cancelled: a worker blocked behind a decoder
    /// would otherwise go on to decode a frame playback has passed, possibly from its keyframe.
    pub fn retain_queue(&self, keep: impl Fn(&FrameKey) -> bool) {
        self.retain_jobs(&keep, &keep);
    }

    /// [`retain_queue`](Self::retain_queue) with one rule for queued jobs and another for running
    /// ones (cancelled when they fail `keep_running`).
    pub fn retain_jobs(&self, keep_queued: impl Fn(&FrameKey) -> bool, keep_running: impl Fn(&FrameKey) -> bool) {
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).retain(|j| keep_queued(&j.key));
        for (k, c, ..) in self.shared.in_flight.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            if !keep_running(k) {
                c.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Playback stopped: drop its queued prefetch jobs and cancel the running ones (left alone,
    /// they would keep the workers busy, e.g. rendering effects for frames nobody will see).
    pub fn stop_prefetch(&self) {
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).retain(|j| !j.prefetch);
        for (_, c, prefetch, _) in self.shared.in_flight.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            if *prefetch {
                c.store(true, Ordering::Relaxed);
            }
        }
    }

    pub fn queue_len(&self) -> usize {
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// Jobs queued or running. At 0 every job asked for so far is in [`FrameServer::stats`],
    /// cancelled ones included, so a test can take a baseline that later jobs alone change.
    pub fn pending_jobs(&self) -> usize {
        let q = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.len().saturating_add(self.shared.taken.load(Ordering::Acquire))
    }

    /// The most recent cached frame for `target` at or before `frame` within `max_back` frames.
    pub fn nearest(&self, target: Target, frame: i64, size: u32, revision: u64, max_back: i64) -> Option<Arc<Rgba>> {
        for d in 0..=max_back {
            if let Some(v) = self.get(&FrameKey { target, frame: frame - d, size, revision, draft: false }) {
                return Some(v);
            }
        }
        None
    }

    /// Without worker threads (wasm32): run queued jobs on the calling (UI) thread, highest
    /// priority first, until `budget` has passed (at least one job). Jobs whose media is still
    /// loading go back to the queue. Returns the number of jobs finished. A no-op with workers.
    pub fn pump(&self, budget: Duration) -> usize {
        if cfg!(not(target_arch = "wasm32")) {
            return 0;
        }
        let t0 = Instant::now();
        let mut done = 0;
        let mut retry = Vec::new();
        loop {
            let job = {
                let mut q = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
                if q.is_empty() {
                    break;
                }
                let best = q.iter().enumerate().min_by_key(|(i, j)| (j.prio, *i)).map(|(i, _)| i).unwrap_or(0);
                match q.remove(best) {
                    Some(job) => job,
                    None => break,
                }
            };
            if run_job(&self.shared, &job, &self.pool, &self.services, &self.previews) {
                done += 1;
            } else {
                retry.push(job);
            }
            if t0.elapsed() >= budget {
                break;
            }
        }
        if !retry.is_empty() {
            let mut q = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            for j in retry.into_iter().rev() {
                if !q.iter().any(|x| x.key == j.key) {
                    q.push_front(j);
                }
            }
        }
        done
    }
}

impl Drop for FrameServer {
    /// Stop the workers: queued jobs are dropped, running ones are cancelled, and each worker
    /// returns once it has no job, releasing the frame cache, the media pool and the services.
    fn drop(&mut self) {
        let mut q = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        self.shared.stop.store(true, Ordering::Relaxed);
        q.clear();
        drop(q);
        for (_, c, ..) in self.shared.in_flight.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            c.store(true, Ordering::Relaxed);
        }
        self.shared.cv.notify_all();
        let mut a = self.shared.analyses.lock().unwrap_or_else(PoisonError::into_inner);
        a.current.clear();
        a.view = None;
        a.background = false;
        if let Some((_, _, c)) = &a.running {
            c.store(true, Ordering::Relaxed);
        }
        drop(a);
        self.shared.analyses_cv.notify_all();
        filmcraft_render::vfx::clear_analysis_queue(self.shared.owner);
    }
}

/// Counts shown and dropped frames while playing.
///
/// A frame of the timeline is *shown* when its exact picture was on screen at some refresh while
/// it was the frame due, and *dropped* otherwise — including frames the playhead skipped because
/// no refresh happened during their interval. Frames left out on purpose (fast-forward speeds
/// step over frames) are not counted.
#[derive(Clone, Debug, Default)]
pub struct PlaybackMeter {
    pub shown: u64,
    pub dropped: u64,
    /// Frame due at the last refresh, and whether its exact picture has been shown.
    current: Option<(i64, bool)>,
    /// Frames advanced per displayed frame (speed), and direction.
    step: i64,
}

impl PlaybackMeter {
    pub fn start(&mut self, speed: f64) {
        *self = Self { step: (speed.abs().max(1.0) as i64) * if speed < 0.0 { -1 } else { 1 }, ..Default::default() };
    }

    /// Record one display refresh: `frame` is due now and `exact` says whether it is on screen.
    pub fn refresh(&mut self, frame: i64, exact: bool) {
        let step = if self.step == 0 { 1 } else { self.step };
        match self.current {
            Some((f, seen)) if f == frame => self.current = Some((f, seen || exact)),
            Some((f, seen)) => {
                self.close(seen);
                let moved = (frame - f) / step;
                // Forward progress: count frames passed over without a refresh. A jump backwards
                // (loop restart) or a huge jump is a discontinuity, not a drop.
                if moved > 1 && moved < 1000 {
                    self.dropped += (moved - 1) as u64;
                }
                self.current = Some((frame, exact));
            }
            None => self.current = Some((frame, exact)),
        }
    }

    fn close(&mut self, seen: bool) {
        if seen {
            self.shown += 1;
        } else {
            self.dropped += 1;
        }
    }

    /// Continue from `frame` without counting what happened since the last refresh (the window
    /// was hidden, so nothing could be shown).
    pub fn resync(&mut self, frame: i64, exact: bool) {
        self.current = Some((frame, exact));
    }

    /// Playback stopped: account for the frame on screen.
    pub fn finish(&mut self) {
        if let Some((_, seen)) = self.current.take() {
            self.close(seen);
        }
    }

    /// Shown and dropped so far, counting the frame currently due as shown when it is.
    pub fn counts(&self) -> (u64, u64) {
        match self.current {
            Some((_, true)) => (self.shown + 1, self.dropped),
            _ => (self.shown, self.dropped),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn worker(
    sh: Arc<Shared>,
    pool: Arc<MediaPool>,
    services: Arc<dyn Services>,
    previews: Arc<PreviewStore>,
    repaint: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
) {
    loop {
        let job = {
            let mut q = sh.queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if sh.stop.load(Ordering::Relaxed) {
                    return;
                }
                if !q.is_empty() {
                    // highest priority (lowest number) first; FIFO among equals
                    let best = q.iter().enumerate().min_by_key(|(i, j)| (j.prio, *i)).map(|(i, _)| i).unwrap_or(0);
                    if let Some(job) = q.remove(best) {
                        sh.taken.fetch_add(1, Ordering::AcqRel);
                        break job;
                    }
                }
                q = sh.cv.wait(q).unwrap_or_else(PoisonError::into_inner);
            }
        };
        // A panic while decoding or rendering one frame (bad media, a decoder bug) must not take
        // the worker down with it: a dead worker leaves its frame "in flight" forever and the
        // monitors blank. Log it, forget the job and keep serving.
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_job(&sh, &job, &pool, &services, &previews)));
        if ran.is_err() {
            sh.in_flight.lock().unwrap_or_else(PoisonError::into_inner).retain(|(k, c, ..)| !(*k == job.key && Arc::ptr_eq(c, &job.cancel)));
            sh.stats.lock().unwrap_or_else(PoisonError::into_inner).failed += 1;
            log::error!("frame job {:?} panicked; the worker continues", job.key);
        }
        // its counts are recorded (`run_job`, or `failed` above)
        sh.taken.fetch_sub(1, Ordering::AcqRel);
        if let Some(f) = repaint.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            f();
        }
    }
}

/// Run one job and cache its result. Returns false when the job's media was still loading (an
/// asynchronous web read): nothing was cached and the job should be retried.
fn run_job(sh: &Shared, job: &Job, pool: &Arc<MediaPool>, services: &Arc<dyn Services>, previews: &PreviewStore) -> bool {
    {
        let mut in_flight = sh.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
        // A job taken from the queue just before the server was dropped is not in the list
        // that `Drop` cancels.
        if sh.stop.load(Ordering::Relaxed) {
            job.cancel.store(true, Ordering::Relaxed);
        }
        in_flight.push((job.key, job.cancel.clone(), job.prefetch, job.view));
    }

    let profiling = sh.profiling.load(Ordering::Relaxed);
    let (started, cpu0) = (Instant::now(), if profiling { thread_cpu_time().unwrap_or_default() } else { Duration::ZERO });
    SOURCE_TIME.with(|s| s.set((Duration::ZERO, Duration::ZERO)));
    SLOWEST_SOURCE.with(|s| s.set(None));
    PROFILING.with(|p| p.set(profiling));
    // A cancelled job may have missed layers (its source gave up): its result is not cached.
    // A job whose media bytes were still loading (web) rendered with missing layers: like a
    // cancelled one, its result is not cached (the caller retries it).
    let _ = filmcraft_media::pending::take();
    let mut loading = false;
    let mut render = || {
        filmcraft_media::cancel::with_cancel(&job.cancel, || {
            filmcraft_media::cancel::with_catch_up(job.catch_up, || {
                filmcraft_media::cancel::with_draft(job.key.draft, || {
                    filmcraft_media::cancel::with_background(is_background(job), || {
                        if let Target::SequencePlan(seq, caps) = job.key.target {
                            let (plan, pv) = plan_job(job, seq, caps, pool, services, previews);
                            loading = filmcraft_media::pending::take();
                            if !job.cancel.load(Ordering::Relaxed) && !loading {
                                // Convert texels for upload here, not on the UI thread when the frame is shown.
                                let prepared = filmcraft_gpu::prepare_with(&plan, sh.raw16.load(Ordering::Relaxed));
                                sh.plans.lock().unwrap_or_else(PoisonError::into_inner).insert(job.key, GpuPlan { plan, prepared });
                            }
                            pv
                        } else {
                            let (img, pv) = render_job(job, pool, services, previews);
                            loading = filmcraft_media::pending::take();
                            if !job.cancel.load(Ordering::Relaxed) && !loading {
                                sh.done.lock().unwrap_or_else(PoisonError::into_inner).insert(job.key, Arc::new(img));
                            }
                            pv
                        }
                    })
                })
            })
        })
    };
    let (preview, waiting) = if sh.live_analysis { filmcraft_render::vfx::without_waiting_for_analysis(render) } else { (render(), Vec::new()) };
    let cancelled = job.cancel.load(Ordering::Relaxed);
    if !waiting.is_empty() && !cancelled && !loading {
        provisional(sh, job, waiting);
    } else if sh.live_analysis && !cancelled && !loading && job.prio == 0 && !job.prefetch {
        // the frame on screen is final: what the last one wanted isn't wanted now
        wanted_now(sh, &job.key, Vec::new());
    }
    sh.in_flight.lock().unwrap_or_else(PoisonError::into_inner).retain(|(k, c, ..)| !(*k == job.key && Arc::ptr_eq(c, &job.cancel)));
    if job.prefetch {
        // Work beyond fetching source frames (decoding is sequential per source and is
        // not saved by skipping frames, so it is left out of the estimate). A cancelled job
        // only tells that the work takes at least this long.
        let cost = started.elapsed().saturating_sub(SOURCE_TIME.with(|s| s.get()).0).as_secs_f64();
        let mut c = sh.render_cost.lock().unwrap_or_else(PoisonError::into_inner);
        if !cancelled || cost > *c {
            *c = if *c == 0.0 { cost } else { *c * 0.8 + cost * 0.2 };
        }
    }
    {
        let job_wall = started.elapsed();
        let source = SOURCE_TIME.with(|s| s.get()).0;
        let (src_ms, render_ms) = (source.as_secs_f64() * 1e3, job_wall.saturating_sub(source).as_secs_f64() * 1e3);
        let mut st = sh.stats.lock().unwrap_or_else(PoisonError::into_inner);
        st.jobs += 1;
        st.cancelled += cancelled as u64;
        st.preview += preview as u64;
        st.prefetch += job.prefetch as u64;
        st.source_ms += src_ms;
        st.render_ms += render_ms;
        st.job_ms += job_wall.as_secs_f64() * 1e3;
        if st.recent.len() >= FrameStats::RECENT {
            st.recent.pop_front();
        }
        st.recent.push_back((src_ms as f32, render_ms as f32));
        if st.recent_origins.len() >= FrameStats::RECENT {
            st.recent_origins.pop_front();
        }
        st.recent_origins.push_back(SampleOrigin { target: job.key.target, source: SLOWEST_SOURCE.with(|s| s.get()).map(|(item, _)| item) });
    }
    if profiling {
        let (source_wall, source_cpu) = SOURCE_TIME.with(|s| s.get());
        let rec = JobRecord {
            key: job.key,
            prio: job.prio,
            queued: job.queued,
            started,
            finished: Instant::now(),
            cpu: thread_cpu_time().unwrap_or_default().saturating_sub(cpu0),
            source_wall,
            source_cpu,
            preview,
            cancelled,
        };
        sh.records.lock().unwrap_or_else(PoisonError::into_inner).push(rec);
    }
    !loading
}

/// Note the frame `job` cached without the analyses `keys`, and ask the analysis thread for them.
fn provisional(sh: &Shared, job: &Job, keys: Vec<u64>) {
    let mut a = sh.analyses.lock().unwrap_or_else(PoisonError::into_inner);
    if sh.stop.load(Ordering::Relaxed) {
        return;
    }
    // an analysis that failed stays undone: the frame is final as it is
    if keys.iter().all(|k| a.failed.contains(k)) {
        return;
    }
    {
        let mut p = sh.provisional.lock().unwrap_or_else(PoisonError::into_inner);
        // frames the caches let go of are not shown again from them
        if p.len() >= 64 {
            let done = sh.done.lock().unwrap_or_else(PoisonError::into_inner);
            let plans = sh.plans.lock().unwrap_or_else(PoisonError::into_inner);
            p.retain(|f, _| done.map.contains_key(f) || plans.map.contains_key(f));
        }
        p.insert(job.key, keys.clone());
    }
    // A job of the project the app shows (its revision) speaks for the view; the app's view is
    // the only one taken once it shows one (the eyedropper renders a project of its own, under a
    // revision of its own). Without the app (headless), the newest job's project is the view.
    let of_view = a.view.as_ref().is_some_and(|v| v.revision == job.key.revision);
    if !a.background {
        let sequence = match job.key.target {
            Target::Sequence(s) | Target::SequencePlan(s, _) | Target::SequenceLive(s) => Some(s),
            _ => a.view.as_ref().and_then(|v| v.sequence),
        };
        let playhead = a.view.as_ref().filter(|v| v.sequence == sequence).map_or(job.time, |v| v.playhead);
        a.take_view(View { revision: job.key.revision, project: job.project.clone(), sequence, playhead, playing: false });
    }
    if !a.background || of_view {
        // the frame went without them: whatever was settled, they are wanted (again)
        for k in &keys {
            if !a.failed.contains(k) && !filmcraft_render::vfx::stabilizer_analysed(*k) {
                a.settled.remove(k);
            }
        }
        // the frame on screen says what is wanted now; frames fetched ahead don't (playback
        // would keep the clip it left wanted)
        if job.prio == 0 && !job.prefetch {
            a.current = keys;
        }
    }
    a.preempt();
    drop(a);
    sh.analyses_cv.notify_all();
    // finished meanwhile
    drop_provisional(sh);
}

/// The frame on screen, `frame`, needs the analyses `keys` (a provisional one shown again; none
/// for a final one). Only a frame of the view counts once the app shows one (its revision and
/// sequence): the eyedropper's frames or another monitor's don't speak for the playhead.
fn wanted_now(sh: &Shared, frame: &FrameKey, keys: Vec<u64>) {
    let mut a = sh.analyses.lock().unwrap_or_else(PoisonError::into_inner);
    if a.current == keys {
        return;
    }
    let sequence = match frame.target {
        Target::Sequence(s) | Target::SequencePlan(s, _) | Target::SequenceLive(s) => Some(s),
        _ => None,
    };
    if a.background && !a.view.as_ref().is_some_and(|v| v.revision == frame.revision && v.sequence.is_some() && v.sequence == sequence) {
        return;
    }
    a.current = keys;
    a.preempt();
    drop(a);
    sh.analyses_cv.notify_all();
}

/// Drop the provisional frames whose analyses are all settled from the caches: the monitors
/// render them again, with those analyses. True when there were any.
fn drop_provisional(sh: &Shared) -> bool {
    let settled = sh.analyses.lock().unwrap_or_else(PoisonError::into_inner).settled.clone();
    let keys: Vec<FrameKey> = {
        let mut p = sh.provisional.lock().unwrap_or_else(PoisonError::into_inner);
        let ready: Vec<FrameKey> =
            p.iter().filter(|(_, keys)| keys.iter().all(|k| settled.contains(k) || filmcraft_render::vfx::stabilizer_analysed(*k))).map(|(f, _)| *f).collect();
        for f in &ready {
            p.remove(f);
        }
        ready
    };
    if keys.is_empty() {
        return false;
    }
    {
        let mut c = sh.done.lock().unwrap_or_else(PoisonError::into_inner);
        for k in &keys {
            if let Some((v, _)) = c.map.remove(k) {
                c.bytes = c.bytes.saturating_sub(v.px.len());
            }
        }
    }
    {
        let mut p = sh.plans.lock().unwrap_or_else(PoisonError::into_inner);
        for k in &keys {
            if let Some((_, _, b)) = p.map.remove(k) {
                p.bytes = p.bytes.saturating_sub(b);
            }
        }
    }
    // Announced only once the frames are out of the caches: the app, told sooner, could take
    // the provisional frame again and show it under the key it just let go of.
    announce_settled(sh, keys);
    true
}

/// Tell the app the frames `keys` are rendered again with settled analyses.
fn announce_settled(sh: &Shared, keys: Vec<FrameKey>) {
    #[cfg(test)]
    let cached = {
        let done = sh.done.lock().unwrap_or_else(PoisonError::into_inner);
        let plans = sh.plans.lock().unwrap_or_else(PoisonError::into_inner);
        keys.iter().any(|k| done.map.contains_key(k) || plans.map.contains_key(k))
    };
    let mut s = sh.settled_frames.lock().unwrap_or_else(PoisonError::into_inner);
    #[cfg(test)]
    {
        s.announced_cached |= cached;
    }
    s.number = s.number.wrapping_add(1);
    s.keys.extend(keys);
    // the app reads them every frame: a backlog means it didn't, and it redraws everything
    if s.keys.len() > MAX_SETTLED {
        let excess = s.keys.len() - MAX_SETTLED;
        s.keys.drain(..excess);
        s.overflowed = true;
    }
}

/// The analysis thread: runs the Warp Stabilizer analyses, one at a time, in the order
/// [`Analyses::next`] gives. The analysis itself runs on its own pool (`filmcraft_render`); this
/// thread only waits, so no frame worker is held up meanwhile. Not on wasm32: no thread runs it.
#[cfg(not(target_arch = "wasm32"))]
fn analysis_worker(sh: Arc<Shared>, pool: Arc<MediaPool>, services: Arc<dyn Services>, repaint: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>) {
    loop {
        let (clip, background, cancel, project) = {
            let mut a = sh.analyses.lock().unwrap_or_else(PoisonError::into_inner);
            let next = loop {
                if sh.stop.load(Ordering::Relaxed) {
                    return;
                }
                a.refresh();
                // clips analysed before (kept on disk, or by a render meanwhile) are settled by
                // looking, not in their turn: otherwise they would hold places in the queue
                let unprobed: Vec<filmcraft_render::vfx::StabilizerClip> =
                    a.clips.iter().filter(|c| !a.settled.contains(&c.key) && !a.probed.contains(&c.key)).cloned().collect();
                if let (false, Some(project)) = (unprobed.is_empty(), a.view.as_ref().map(|v| v.project.clone())) {
                    a.probed.extend(unprobed.iter().map(|c| c.key));
                    drop(a);
                    let ready: Vec<u64> = unprobed.iter().filter(|c| filmcraft_render::vfx::stabilizer_ready(&project, c)).map(|c| c.key).collect();
                    a = sh.analyses.lock().unwrap_or_else(PoisonError::into_inner);
                    let any = !ready.is_empty();
                    a.settled.extend(ready);
                    if any {
                        drop(a);
                        if drop_provisional(&sh)
                            && let Some(f) = repaint.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
                        {
                            f();
                        }
                        a = sh.analyses.lock().unwrap_or_else(PoisonError::into_inner);
                    }
                    continue;
                }
                if let Some(n) = a.next() {
                    break n;
                }
                if a.background {
                    filmcraft_render::vfx::set_analysis_queue(sh.owner, a.order());
                }
                // background analyses wait for the monitors, playback or a render: look again soon
                let waiting = a.background && a.clips.iter().any(|c| !a.settled.contains(&c.key));
                a = if waiting {
                    sh.analyses_cv.wait_timeout(a, Duration::from_millis(200)).map_or_else(|e| e.into_inner().0, |(g, _)| g)
                } else {
                    sh.analyses_cv.wait(a).unwrap_or_else(PoisonError::into_inner)
                };
            };
            let Some(project) = a.view.as_ref().map(|v| v.project.clone()) else { continue };
            let cancel = Arc::new(AtomicBool::new(false));
            a.running = Some((next.0.key, next.1, cancel.clone()));
            #[cfg(test)]
            a.started.push(next.0.key);
            if a.background {
                filmcraft_render::vfx::set_analysis_queue(sh.owner, a.order());
            }
            (next.0, next.1, cancel, project)
        };
        let provider = JobProvider { inner: pool.provider(project.clone(), services.clone()) };
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            filmcraft_media::cancel::with_cancel(&cancel, || {
                filmcraft_media::cancel::with_background(false, || {
                    if background {
                        filmcraft_render::vfx::giving_way(|| filmcraft_render::vfx::analyse_stabilizer(&project, &clip, &provider))
                    } else {
                        filmcraft_render::vfx::analyse_stabilizer(&project, &clip, &provider)
                    }
                })
            })
        }));
        let run = ran.unwrap_or_else(|_| {
            log::error!("Warp Stabilizer analysis of clip {:?} panicked; the analysis thread continues", clip.clip);
            filmcraft_render::vfx::AnalysisRun::Failed
        });
        {
            let mut a = sh.analyses.lock().unwrap_or_else(PoisonError::into_inner);
            a.running = None;
            // stopped for another analysis, the monitors or a render: it goes on later. Anything
            // else (it ended, or failed) settles it, so the thread never analyses it again and again.
            if run != filmcraft_render::vfx::AnalysisRun::Stopped {
                a.settled.insert(clip.key);
            }
            if run == filmcraft_render::vfx::AnalysisRun::Failed {
                a.failed.insert(clip.key);
            }
        }
        if drop_provisional(&sh)
            && let Some(f) = repaint.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
        {
            f();
        }
    }
}

/// The preview frame for a sequence job, when its segment has been rendered.
fn preview_frame(job: &Job, seq: ItemId, pool: &MediaPool, previews: &PreviewStore) -> Option<Arc<filmcraft_frame::VideoFrame>> {
    let rate = job.project.sequence(seq)?.settings.frame_rate;
    timed_source(|| previews.frame(pool, &job.project, seq, rate.frame_at(job.time), job.scale))
}

fn provider(job: &Job, pool: &Arc<MediaPool>, services: &Arc<dyn Services>) -> JobProvider {
    JobProvider { inner: pool.provider(job.project.clone(), services.clone()) }
}

fn plan_job(
    job: &Job,
    seq: ItemId,
    caps: filmcraft_render::plan::DeviceCaps,
    pool: &Arc<MediaPool>,
    services: &Arc<dyn Services>,
    previews: &PreviewStore,
) -> (filmcraft_render::plan::FramePlan, bool) {
    let opts = filmcraft_render::RenderOptions { scale: job.scale, captions: true, ..Default::default() };
    if let Some(frame) = preview_frame(job, seq, pool, previews)
        && let Some(q) = job.project.sequence(seq)
    {
        // One full-frame layer: the preview scaled to the output size. Previews never contain
        // captions (they are not part of the preview hash), so captions are layered on live.
        let (w, h) = filmcraft_render::output_size(q, job.scale);
        let matrix = filmcraft_geom::Affine::scale(w as f64 / frame.width.max(1) as f64, h as f64 / frame.height.max(1) as f64);
        let mut layers = vec![filmcraft_render::plan::PlanLayer { frame, matrix, opacity: 1.0, blend: filmcraft_render::Blend::Normal, fx: None, input: None }];
        for o in filmcraft_render::caption_overlays(q, job.time, w, h) {
            layers.push(filmcraft_render::plan::PlanLayer {
                frame: Arc::new(filmcraft_frame::VideoFrame::rgba_f32(o.w as u32, o.h as u32, o.px)),
                matrix: filmcraft_geom::Affine::translate(o.x as f64, o.y as f64),
                opacity: 1.0,
                blend: filmcraft_render::Blend::Normal,
                fx: None,
                input: None,
            });
        }
        return (filmcraft_render::plan::FramePlan::Layers { width: w, height: h, layers }, true);
    }
    let provider = provider(job, pool, services);
    (filmcraft_render::plan::plan_frame(&job.project, seq, job.time, opts, caps, &provider), false)
}

/// Render a job to RGBA8; the flag says whether it came from a render preview.
fn render_job(job: &Job, pool: &Arc<MediaPool>, services: &Arc<dyn Services>, previews: &PreviewStore) -> (Rgba, bool) {
    if let Target::Sequence(seq) | Target::SequencePlan(seq, _) = job.key.target
        && let Some(f) = preview_frame(job, seq, pool, previews)
        && let Some(q) = job.project.sequence(seq)
    {
        let (w, h) = filmcraft_render::output_size(q, job.scale);
        let img = filmcraft_render::Image { w: f.width as usize, h: f.height as usize, px: f.to_linear_f32() };
        let mut img = if img.w == w && img.h == h {
            img
        } else {
            img.transformed(w, h, &filmcraft_geom::Affine::scale(w as f64 / img.w.max(1) as f64, h as f64 / img.h.max(1) as f64))
        };
        if matches!(job.key.target, Target::Sequence(_)) {
            for o in filmcraft_render::caption_overlays(q, job.time, w, h) {
                o.composite_onto(&mut img.px, w, h);
            }
        }
        return (Rgba { w: img.w, h: img.h, px: img.over_black_with_alpha_rgba8() }, true);
    }
    let provider = provider(job, pool, services);
    let opts = filmcraft_render::RenderOptions { scale: job.scale, captions: true, ..Default::default() };
    let img = match job.key.target {
        Target::Sequence(seq) | Target::SequencePlan(seq, _) | Target::SequenceLive(seq) => {
            let (w, h, px) = filmcraft_render::render_sequence_rgba8(&job.project, seq, job.time, opts, &provider);
            return (Rgba { w, h, px }, false);
        }
        Target::Item(item) => filmcraft_render::render_item(&job.project, item, job.time, job.scale, &provider),
        Target::MulticamGrid(item, side, page) => {
            let side = (side > 0).then_some(side as usize);
            filmcraft_render::multicam::render_grid_page(&job.project, item, job.time, job.scale, side, page as usize, &provider).map(|(img, _)| img)
        }
        Target::MulticamAngle(item, angle) => {
            filmcraft_render::multicam::render_angle_thumbnail(&job.project, item, angle as usize, job.time, job.scale, &provider)
        }
    };
    let rgba = match img {
        Some(img) => Rgba { w: img.w, h: img.h, px: img.over_black_with_alpha_rgba8() },
        None => Rgba { w: 1, h: 1, px: vec![0, 0, 0, 255] },
    };
    (rgba, false)
}

/// The view of a job asked for in more than one view: no view's newer frame replaces it.
const SHARED_VIEW: u32 = u32::MAX;

/// Whether two foreground requests are for the same picture on screen, so the newer replaces the
/// older: the same view ([`FrameServer::request_in_view`]), target and size.
fn same_view(a: (&FrameKey, u32), b: (&FrameKey, u32)) -> bool {
    a.1 == b.1 && a.0.target == b.0.target && a.0.size == b.0.size
}

#[cfg(test)]
mod tests {
    use super::{
        FrameKey, Lookback, PlaybackMeter, SOURCE_BOUND_AHEAD, SampleOrigin, Target, current_source_samples, keeps_playback_job, lookback_frames,
        playback_plan, playback_span, prefetch_depth, recent_keys, source_cannot_keep_up,
    };
    use filmcraft_project::ItemId;

    #[test]
    fn frames_on_screen_stay_cached_when_they_do_not_fit_the_budget() {
        use super::{FrameServer, Rgba};
        use filmcraft_time::Tick;
        use std::sync::Arc;

        // Settings ▸ Memory at its smallest, and frames as large as a paused Full frame of an 8K
        // sequence is next to it (#5670): a frame cache that evicts a frame before the monitor shows
        // it renders that frame again on every refresh.
        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        fs.set_cache_budget(0);
        let budget = fs.cache_usage().1;
        let key = |item, frame| FrameKey { target: Target::Item(ItemId(item)), frame, size: 1000, revision: 0, draft: false };
        let frame = |bytes: usize| Arc::new(Rgba { w: 1, h: 1, px: vec![0; bytes] });
        let ask = |k, prio| fs.request(k, Tick::ZERO, 1.0, &s.project, prio);
        let finish = |k, bytes| fs.shared.done.lock().unwrap().insert(k, frame(bytes));

        // the Program and Source monitors, each frame over half the budget
        let (program, source) = (key(1, 10), key(2, 20));
        ask(program, 0);
        ask(source, 0);
        finish(program, budget * 6 / 10);
        finish(source, budget * 6 / 10);
        assert!(fs.get(&program).is_some(), "the Program frame was evicted for the Source frame before it was shown");
        assert!(fs.get(&source).is_some());

        // one frame larger than the whole budget
        let huge = key(1, 11);
        ask(huge, 0);
        finish(huge, budget * 2);
        assert!(fs.get(&huge).is_some(), "a frame larger than the budget was evicted as it was cached");

        // a thumbnail that doesn't fit is still evicted, so off-screen frames stay within the budget
        let thumbnail = key(3, 0);
        ask(thumbnail, 50);
        finish(thumbnail, budget * 2);
        assert!(fs.get(&thumbnail).is_none(), "an off-screen frame past the budget stayed cached");

        // only the frames last asked for on screen are kept: enough more, and the Program frame goes
        for f in 0..super::ON_SCREEN_KEPT as i64 {
            ask(key(4, f), 0);
        }
        finish(key(5, 0), budget);
        assert!(fs.get(&program).is_none(), "frames no longer on screen were kept outside the budget");
    }

    #[test]
    fn the_comparison_reference_stays_cached_and_leaves_the_frame_on_screen_queued() {
        use super::{FrameServer, Rgba};
        use filmcraft_time::Tick;
        use std::sync::Arc;

        // The Program Monitor in Comparison view asks for its reference at a lower priority than
        // the current frame (#5670). With the frame cache at its smallest, a reference larger than
        // the budget must still reach the screen, and asking for it must not drop the current frame.
        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        fs.set_cache_budget(0);
        let budget = fs.cache_usage().1;
        let key = |frame| FrameKey { target: Target::Item(ItemId(1)), frame, size: 1000, revision: 0, draft: false };
        let (current, reference) = (key(30), key(10));
        fs.request(current, Tick::ZERO, 1.0, &s.project, 0);
        fs.request_shown(reference, Tick::ZERO, 1.0, &s.project, 1);
        assert!(fs.shared.queue.lock().unwrap().iter().any(|j| j.key == current), "asking for the reference dropped the current frame's job");
        fs.shared.done.lock().unwrap().insert(reference, Arc::new(Rgba { w: 1, h: 1, px: vec![0; budget * 2] }));
        assert!(fs.get(&reference).is_some(), "the comparison reference was evicted before it was shown");
    }

    #[test]
    fn frames_rendered_ahead_stay_cached_until_the_playhead_reaches_them() {
        use super::{FrameServer, Rgba};
        use filmcraft_time::FrameRate;
        use std::sync::Arc;

        // Frames that cost more than the frame interval: playback asks only for frames ahead of the
        // playhead, none of them as shown (#5670). With the frame cache at its smallest and each
        // frame larger than the whole budget, the next one must still be cached when the playhead
        // reaches it, while the rest of what playback prefetched stays within the budget.
        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        fs.set_cache_budget(0);
        let budget = fs.cache_usage().1;
        *fs.shared.render_cost.lock().unwrap() = 0.5;
        let rate = FrameRate::FPS_24;
        assert!(playback_plan(fs.render_cost(), rate.as_f64(), 1).0 > 1, "the frames are not costly enough to play ahead only");
        let key = |frame| FrameKey { target: Target::Item(ItemId(1)), frame, size: 1000, revision: 0, draft: false };
        let finish = |k, bytes: usize| fs.shared.done.lock().unwrap().insert(k, Arc::new(Rgba { w: 1, h: 1, px: vec![0; bytes] }));
        let play_at = |frame| {
            fs.schedule_playback(key(frame), rate, 1.0, &s.project, 1.0, false);
            let mut asked: Vec<FrameKey> = fs.shared.queue.lock().unwrap().drain(..).map(|j| j.key).collect();
            asked.sort_unstable_by_key(|k| k.frame);
            for k in &asked {
                finish(*k, budget * 2);
            }
            asked
        };

        let asked = play_at(100);
        assert!(asked.iter().all(|k| k.frame > 100), "playback asked for the frame due now");
        let next = asked[0];
        assert!(fs.get(&next).is_some(), "the next frame playback rendered was evicted before the playhead reached it");
        assert!(asked.iter().any(|k| fs.get(k).is_none()), "every frame playback prefetched was kept outside the budget");

        // the playhead reaches it, and playback renders further ahead: it stays until it is passed
        play_at(next.frame);
        assert!(fs.get(&next).is_some(), "the frame due now was evicted for the frames rendered after it");

        // playback stopped: the frames kept for it go back under the budget
        fs.shared.done.lock().unwrap().drop_stopped(super::Instant::now() + super::PLAYING_STALE);
        assert!(fs.cache_usage().0 <= budget, "frames of a playback that stopped stayed cached past the budget");
    }

    #[test]
    fn preroll_keeps_every_frame_it_waits_for() {
        use super::{FrameServer, Rgba};
        use filmcraft_time::{FrameRate, Tick};
        use std::sync::Arc;

        // Frames larger than the whole budget (Full resolution, a small frame cache), away from
        // the sequence's ends: every frame preroll asked for is rendered, so playback can start.
        // At 2x it waits for every second frame, and a frame cached between them (shown on screen
        // before) must not take the place of one it waits for.
        for speed in [1.0, 2.0, -1.0, -2.0] {
            let s = filmcraft_engine::Session::default();
            let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
            fs.set_cache_budget(0);
            let budget = fs.cache_usage().1;
            let key = |frame| FrameKey { target: Target::Item(ItemId(1)), frame, size: 1000, revision: 0, draft: false };
            let finish = |k| fs.shared.done.lock().unwrap().insert(k, Arc::new(Rgba { w: 1, h: 1, px: vec![0; budget * 2] }));
            for frame in [93, 107] {
                fs.request(key(frame), Tick::ZERO, 1.0, &s.project, 0);
                finish(key(frame));
            }
            fs.shared.queue.lock().unwrap().clear();
            fs.schedule_playback(key(100), FrameRate::FPS_24, 1.0, &s.project, speed, true);
            let asked: Vec<FrameKey> = fs.shared.queue.lock().unwrap().drain(..).map(|j| j.key).collect();
            for k in &asked {
                finish(*k);
            }
            assert!(fs.preroll_ready(key(100), speed, 1000), "at {speed}x, preroll's frames were evicted as they were cached, so playback never became ready");
        }
    }

    #[test]
    fn a_playing_monitor_keeps_the_frames_it_shows_while_a_value_is_dragged() {
        use super::{Cache, PLAYING_KEPT, PLAYING_RECENT_BACK, PLAYING_REVISION_LAG, Rgba};
        use std::collections::VecDeque;
        use std::sync::Arc;

        // A value dragged during playback: each frame is rendered at a revision that is an older
        // one by the time it is cached. The monitor shows those meanwhile, so a frame larger than
        // the budget must stay cached until the playhead passes it.
        let budget = 100;
        let mut cache = Cache { map: Default::default(), bytes: 0, budget, clock: 0, on_screen: VecDeque::new(), playing: VecDeque::new() };
        let key = |frame, revision| FrameKey { target: Target::Item(ItemId(1)), frame, size: 1000, revision, draft: false };
        let rgba = || Arc::new(Rgba { w: 1, h: 1, px: vec![0; budget * 2] });
        let now = 500;
        cache.play(key(100, now), 1, 14, None);
        // too old to show, or another picture: not kept
        cache.insert(key(101, now - PLAYING_REVISION_LAG - 1), rgba());
        cache.insert(key(101, now + 1), rgba());
        cache.insert(FrameKey { draft: true, ..key(101, now) }, rgba());
        assert!(cache.map.is_empty());
        for frame in 100..110 {
            cache.insert(key(frame, now - 2), rgba());
        }
        let mut kept: Vec<i64> = cache.map.keys().map(|k| k.frame).collect();
        kept.sort_unstable();
        assert_eq!(kept, [100, 101, 102, 103], "the frame due and the next ones, no more than a still project keeps");
        // the frame rendered at the revision due takes an older one's place
        cache.insert(key(105, now), rgba());
        let mut kept: Vec<(i64, u64)> = cache.map.keys().map(|k| (k.frame, now - k.revision)).collect();
        kept.sort_unstable();
        assert_eq!(kept, [(100, 2), (101, 2), (102, 2), (105, 0)]);
        assert_eq!(kept.len(), PLAYING_KEPT);
        // the playhead moves on: the older frame passed is kept only while the monitor may show it
        cache.map.clear();
        cache.bytes = 0;
        cache.play(key(100, now), 1, 14, None);
        cache.insert(key(100 - PLAYING_RECENT_BACK, now - 2), rgba());
        cache.insert(key(100 - PLAYING_RECENT_BACK - 1, now), rgba());
        assert_eq!(cache.map.keys().map(|k| k.frame).collect::<Vec<_>>(), [100 - PLAYING_RECENT_BACK], "the nearest one shows");
        cache.play(key(101, now), 1, 14, None);
        assert!(cache.map.is_empty(), "passed too long ago to show");
    }

    #[test]
    fn a_paused_monitor_keeps_the_last_frame_ready_while_a_value_is_dragged() {
        use super::{Cache, ON_SCREEN_KEPT, Rgba};
        use std::collections::VecDeque;
        use std::sync::Arc;

        // A value dragged while paused asks for the same frame at a new revision on every pass.
        // Each takes longer to render than the cache remembers passes, and is larger than the
        // budget: the monitor shows the last one ready, so it stays until a newer one is.
        let budget = 100;
        let mut cache = Cache { map: Default::default(), bytes: 0, budget, clock: 0, on_screen: VecDeque::new(), playing: VecDeque::new() };
        let key = |item, revision| FrameKey { target: Target::Item(ItemId(item)), frame: 10, size: 1000, revision, draft: false };
        let rgba = || Arc::new(Rgba { w: 1, h: 1, px: vec![0; budget * 2] });
        let late = ON_SCREEN_KEPT as u64 + 4;
        for revision in 0..30 {
            cache.show(key(1, revision));
            if revision >= late {
                cache.insert(key(1, revision - late), rgba());
                assert_eq!(cache.map.keys().copied().collect::<Vec<_>>(), [key(1, revision - late)], "the last frame ready, and only that");
            }
        }
        // another picture's frame, and this one's thumbnail, are not stand-ins for it
        cache.insert(key(2, 0), rgba());
        cache.insert(FrameKey { size: 100, ..key(1, 29) }, rgba());
        assert_eq!(cache.map.len(), 1);
        // jobs finish out of order: a newer revision takes its place, an older one does not
        cache.insert(key(1, 23), rgba());
        cache.insert(key(1, 22), rgba());
        assert_eq!(cache.map.keys().copied().collect::<Vec<_>>(), [key(1, 23)], "never an older revision than one ready");
        // the mouse rests: the frame asked for last takes its place
        cache.insert(key(1, 29), rgba());
        assert_eq!(cache.map.keys().copied().collect::<Vec<_>>(), [key(1, 29)]);
    }

    #[test]
    fn a_frame_that_leaves_the_screen_goes_back_under_the_budget_at_once() {
        use super::{FrameServer, Rgba};
        use filmcraft_time::Tick;
        use std::sync::Arc;

        // A frame larger than the budget is kept only while it is among the frames on screen. When
        // cache hits alone push it out of them, nothing new is cached, and the cache must still
        // shrink back to its budget then, not when the next frame finishes rendering.
        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        fs.set_cache_budget(0);
        let budget = fs.cache_usage().1;
        let key = |frame| FrameKey { target: Target::Item(ItemId(1)), frame, size: 1000, revision: 0, draft: false };
        let ask = |k| fs.request(k, Tick::ZERO, 1.0, &s.project, 0);
        let finish = |k, bytes: usize| fs.shared.done.lock().unwrap().insert(k, Arc::new(Rgba { w: 1, h: 1, px: vec![0; bytes] }));
        let small = budget / 64;
        // cached earlier, off screen
        let earlier = key(0);
        finish(earlier, small);
        let huge = key(100);
        ask(huge);
        finish(huge, budget * 2);
        for f in 1..super::ON_SCREEN_KEPT as i64 {
            ask(key(f));
            finish(key(f), small);
        }
        assert!(fs.get(&huge).is_some());
        // a cache hit: nothing is inserted after it
        ask(earlier);
        assert!(fs.get(&huge).is_none(), "a frame no longer on screen stayed cached past the budget");
        assert!(fs.cache_usage().0 <= budget, "the cache stayed over its budget");
    }

    #[test]
    fn the_other_pictures_running_decode_survives_a_request() {
        use super::FrameServer;
        use filmcraft_time::Tick;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // The request path, with the Trim Monitor's outgoing picture (view 1) still decoding: a
        // stand-in entry in `in_flight` that no worker owns, so no decode can finish it first.
        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        let key = |frame| FrameKey { target: Target::Item(ItemId(1)), frame, size: 500, revision: 0, draft: false };
        let running = Arc::new(AtomicBool::new(false));
        fs.shared.in_flight.lock().unwrap().push((key(120), running.clone(), false, 1));
        fs.request_in_view(key(121), Tick::ZERO, 1.0, &s.project, 2);
        assert!(!running.load(Ordering::Relaxed), "the incoming picture's request cancelled the outgoing one's decode");
        fs.request_in_view(key(119), Tick::ZERO, 1.0, &s.project, 1);
        assert!(running.load(Ordering::Relaxed), "a newer frame in its own view replaces it");
    }

    #[test]
    fn a_new_playback_revision_keeps_running_prefetch_and_replaces_queued_prefetch() {
        use super::FrameServer;
        use filmcraft_time::FrameRate;
        use std::sync::atomic::Ordering;

        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        let current = FrameKey { target: Target::Sequence(ItemId(1)), frame: 20, size: 32, revision: 1, draft: false };
        let ahead = FrameKey { frame: current.frame + 1, ..current };
        let waiting = FrameKey { frame: current.frame + 2, ..current };
        let schedule = |key| fs.schedule_playback(key, FrameRate::FPS_24, 1.0, &s.project, 1.0, true);
        schedule(current);

        // Take one real preroll request as a worker would, then hold it in flight.
        let running = {
            let mut queue = fs.shared.queue.lock().unwrap();
            assert!(queue.iter().any(|job| job.key == waiting && job.prefetch));
            let position = queue.iter().position(|job| job.key == ahead && job.prefetch).expect("prefetch ahead of the playhead");
            queue.remove(position).unwrap()
        };
        let cancel = running.cancel.clone();
        fs.shared.in_flight.lock().unwrap().push((running.key, running.cancel, running.prefetch, running.view));

        let newer = FrameKey { revision: current.revision + 1, ..current };
        schedule(newer);

        assert!(!cancel.load(Ordering::Relaxed), "the running prefetch can still finish");
        let queue = fs.shared.queue.lock().unwrap();
        assert!(!queue.iter().any(|job| job.key == waiting), "the stale queued prefetch is dropped");
        assert!(
            queue.iter().any(|job| job.key == FrameKey { revision: newer.revision, ..ahead } && job.prefetch),
            "the newer prefetch for the same frame is queued"
        );
    }

    #[test]
    fn a_running_prefetch_a_picture_asks_for_survives_stopping_playback() {
        use super::FrameServer;
        use filmcraft_time::Tick;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // Playback is prefetching a frame (a stand-in entry no worker owns) when a Trim Monitor
        // picture asks for that exact frame; then playback stops.
        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        let key = |frame| FrameKey { target: Target::Item(ItemId(1)), frame, size: 500, revision: 0, draft: false };
        let prefetching = Arc::new(AtomicBool::new(false));
        let other = Arc::new(AtomicBool::new(false));
        fs.shared.in_flight.lock().unwrap().push((key(120), prefetching.clone(), true, 0));
        fs.shared.in_flight.lock().unwrap().push((key(121), other.clone(), true, 0));
        fs.request_in_view(key(120), Tick::ZERO, 1.0, &s.project, 1);
        fs.stop_prefetch();
        assert!(!prefetching.load(Ordering::Relaxed), "stopping playback cancelled the frame a picture waits for");
        assert!(other.load(Ordering::Relaxed), "a prefetch nobody else asked for is still cancelled");
    }

    #[test]
    fn a_decode_both_pictures_wait_for_survives_either_moving_on() {
        use super::FrameServer;
        use filmcraft_time::Tick;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // Both Trim Monitor pictures can show the same frame (the incoming clip starting on the
        // outgoing one's last frame); a trim then moves one of them on while the other still waits.
        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        let key = |frame| FrameKey { target: Target::Item(ItemId(1)), frame, size: 500, revision: 0, draft: false };
        let running = Arc::new(AtomicBool::new(false));
        fs.shared.in_flight.lock().unwrap().push((key(120), running.clone(), false, 1));
        fs.request_in_view(key(120), Tick::ZERO, 1.0, &s.project, 2);
        fs.request_in_view(key(121), Tick::ZERO, 1.0, &s.project, 1);
        assert!(!running.load(Ordering::Relaxed), "the outgoing picture moving on cancelled the frame the incoming one waits for");
        fs.request_in_view(key(119), Tick::ZERO, 1.0, &s.project, 2);
        assert!(!running.load(Ordering::Relaxed), "a shared decode is left to finish");
    }

    #[test]
    fn the_straight_color_table_matches_the_formula() {
        use egui::ecolor::{gamma_u8_from_linear_f32, linear_f32_from_gamma_u8};
        for a in 1..=255u8 {
            for v in 0..=255u8 {
                let want = gamma_u8_from_linear_f32((linear_f32_from_gamma_u8(v) / (f32::from(a) / 255.0)).min(1.0));
                assert_eq!(super::straight_srgb(a, v), want, "a {a} v {v}");
            }
        }
    }

    #[test]
    fn a_frame_goes_up_opaque_or_with_its_alpha() {
        use egui::Color32;
        // opaque red, transparent, and half-transparent white
        let img = super::Rgba { w: 3, h: 1, px: vec![255, 0, 0, 255, 0, 0, 0, 0, 188, 188, 188, 128] };
        let opaque = img.color_image(false).pixels;
        let with_alpha = img.color_image(true).pixels;
        assert_eq!(opaque[0], Color32::from_rgb(255, 0, 0));
        assert_eq!(with_alpha[0], opaque[0], "an opaque pixel is the same either way");
        assert_eq!(with_alpha[1], Color32::TRANSPARENT, "transparent stays transparent");
        assert_eq!(with_alpha[2].a(), 128, "a translucent pixel keeps its alpha");
        assert_eq!(with_alpha[2], Color32::from_rgba_unmultiplied(255, 255, 255, 128), "half-transparent white stays white");
    }

    /// #1673: the recent-frame fallback looks at frames already played, newest revision first.
    #[test]
    fn recent_frames_lie_on_the_played_side() {
        let key = FrameKey { target: Target::Sequence(ItemId(1)), frame: 10, size: 1000, revision: 5, draft: false };
        let fwd: Vec<(i64, u64)> = recent_keys(key, 1, 2, 1).map(|k| (k.frame, k.revision)).collect();
        assert_eq!(fwd, [(10, 5), (10, 4), (9, 5), (9, 4), (8, 5), (8, 4)]);
        let rev: Vec<(i64, u64)> = recent_keys(key, -1, 2, 1).map(|k| (k.frame, k.revision)).collect();
        assert_eq!(rev, [(10, 5), (10, 4), (11, 5), (11, 4), (12, 5), (12, 4)]);
        // no revision before the first
        assert_eq!(recent_keys(FrameKey { revision: 0, ..key }, 1, 0, 64).count(), 1);
    }

    #[test]
    fn source_estimate_ignores_the_queue_and_ages_out_scrubs() {
        use super::{FrameServer, SOURCE_WINDOW};
        let source_estimate = FrameServer::source_estimate;
        // The cost is a low quantile: a queue that stretches most jobs must not stretch the cost
        // (that would feed back into the plan), while the latency is the median and does see it.
        let queued: Vec<(f32, f32)> = (0..SOURCE_WINDOW).map(|i| if i % 8 == 0 { (30.0, 1.0) } else { (900.0, 1.0) }).collect();
        let (cost, latency) = source_estimate(&queued).expect("samples");
        assert!((cost - 0.030).abs() < 1e-6, "cost {cost}");
        assert!(latency > 0.5, "latency {latency}");
        // A burst of scrubs (each seeking from a keyframe, seconds long) ages out: only the last
        // SOURCE_WINDOW jobs count, so playback afterwards is not pinned at "cannot keep up".
        let mut burst: Vec<(f32, f32)> = vec![(4000.0, 1.0); 200];
        burst.extend((0..SOURCE_WINDOW).map(|_| (28.0f32, 1.0f32)));
        let (cost, latency) = source_estimate(&burst).expect("samples");
        assert!((cost - 0.028).abs() < 1e-6 && (latency - 0.028).abs() < 1e-6, "cost {cost}, latency {latency}");
        // Nothing ran yet.
        assert!(source_estimate(&[]).is_none());
    }

    #[test]
    fn playback_plan_skips_frames_only_when_workers_cannot_keep_up() {
        // decode-only / light frames: every frame from the playhead on
        let light = playback_plan(0.15, 24.0, 6);
        assert_eq!(light.1, 1, "workers keep up: no frame is skipped");
        assert!(light.0 <= 1, "workers keep up: the frame due now is requested (`schedule_playback` asks for it at a lead of 1)");
        assert_eq!(playback_plan(0.0, 24.0, 6), light, "decode-only frames plan as light ones");
        assert!(source_cannot_keep_up(0.030, 50.0));
        assert!(!source_cannot_keep_up(0.012, 50.0));
        assert!(SOURCE_BOUND_AHEAD < prefetch_depth(1.0));
        // heavy effects: a job starts further ahead and frames between jobs are skipped
        let heavy = playback_plan(0.5, 24.0, 6);
        assert!(heavy.0 > light.0, "a heavier frame starts further ahead");
        assert!(heavy.1 > light.1, "a heavier frame skips more");
    }

    #[test]
    fn lookback_is_bounded_for_any_frame_rate() {
        assert_eq!(lookback_frames(None, 50.0), 6);
        // 0.8 s of picture latency at 50 fps: 40 frames; at most a second
        assert_eq!(lookback_frames(Some(0.8), 50.0), 40);
        assert_eq!(lookback_frames(Some(5.0), 50.0), 50);
        assert_eq!(lookback_frames(Some(0.001), 50.0), 2);
        // a zero frame duration (infinite fps), NaN or a negative latency stay bounded
        for (latency, fps) in [(0.8, f64::INFINITY), (0.8, f64::NAN), (f64::NAN, 50.0), (f64::INFINITY, 50.0), (-1.0, 50.0), (0.8, 0.0)] {
            let n = lookback_frames(Some(latency), fps);
            assert!((2..=super::MAX_LOOKBACK).contains(&n), "{latency} s at {fps} fps: {n}");
        }
    }

    #[test]
    fn source_bound_playback_keeps_a_short_queue_and_the_pictures_being_finished() {
        // switching to source-bound: frames queued under the render-bound depth fall outside
        let span = playback_span(1, SOURCE_BOUND_AHEAD, 1, 1, true);
        assert!((1..=SOURCE_BOUND_AHEAD).all(|off| keeps_playback_job(off, 1, span, 0)), "the frames it asks for");
        assert!(!keeps_playback_job(prefetch_depth(1.0), 1, span, 0), "a deep prefetch frame is dropped");
        assert!(keeps_playback_job(prefetch_depth(1.0), 1, playback_span(1, prefetch_depth(1.0), 1, 1, false), 0));
        // behind the playhead: queued jobs go, a running one within the look-back may finish
        assert!(!keeps_playback_job(-2, 1, span, 0));
        assert!(keeps_playback_job(-2, 1, span, 5));
        assert!(!keeps_playback_job(-6, 1, span, 5), "older than the look-back");
        // the look-back, not the (short) forward span, bounds how late a running job may be
        assert!(keeps_playback_job(-10, 1, span, 40) && span < 10);
        // reverse play: "behind" is the other way
        assert!(keeps_playback_job(-1, -1, span, 0) && !keeps_playback_job(1, -1, span, 0));
    }

    #[test]
    fn source_estimate_follows_the_source_being_played() {
        use super::FrameServer;
        let seq = Target::SequencePlan(ItemId(1), filmcraft_render::plan::DeviceCaps::NONE);
        let (fast, slow) = (Some(ItemId(2)), Some(ItemId(3)));
        // a fast clip played for 31 jobs, then the playhead reached a slow clip of the same
        // sequence (the same target): one slow sample
        let mut recent: Vec<(f32, f32)> = vec![(5.0, 1.0); 31];
        let mut origins: Vec<SampleOrigin> = vec![SampleOrigin { target: seq, source: fast }; 31];
        recent.push((80.0, 1.0));
        origins.push(SampleOrigin { target: seq, source: slow });
        // a thumbnail of another target finished last: it is not the playback source
        recent.push((1.0, 1.0));
        origins.push(SampleOrigin { target: Target::Item(ItemId(9)), source: Some(ItemId(9)) });
        let samples = current_source_samples(&recent, &origins, seq);
        assert_eq!(samples, vec![(80.0, 1.0)], "only the slow clip's samples");
        let (cost, _) = FrameServer::source_estimate(&samples).expect("a sample");
        assert!(source_cannot_keep_up(cost, 50.0), "the slow clip makes playback source-bound at once ({cost} s)");
        // by target alone the fast clip's samples kept the estimate low
        let by_target: Vec<(f32, f32)> = recent.iter().zip(&origins).filter(|(_, o)| o.target == seq).map(|(r, _)| *r).collect();
        let (cost, _) = FrameServer::source_estimate(&by_target).expect("samples");
        assert!(!source_cannot_keep_up(cost, 50.0), "{cost} s");
        // and back on the fast clip, the slow samples stop counting
        recent.push((5.0, 1.0));
        origins.push(SampleOrigin { target: seq, source: fast });
        assert!(current_source_samples(&recent, &origins, seq).iter().all(|r| r.0 == 5.0));
        // nothing for a target that ran no job
        assert!(current_source_samples(&recent, &origins, Target::Item(ItemId(4))).is_empty());
    }

    #[test]
    fn lookback_follows_the_play_direction() {
        // paused or playing forward: earlier frames; playing in reverse: later ones
        assert_eq!(Lookback::backward(3).frames_before(10).collect::<Vec<_>>(), vec![9, 8, 7]);
        assert_eq!(Lookback { frames: 3, dir: -1 }.frames_before(10).collect::<Vec<_>>(), vec![11, 12, 13]);
        assert_eq!(Lookback::backward(0).frames_before(10).count(), 0);
        // a reverse source-bound playback keeps a running job 3 frames above the playhead, and the
        // monitor's look-back reaches it (it used to search below the playhead only)
        let span = playback_span(1, SOURCE_BOUND_AHEAD, 1, 1, true);
        assert!(keeps_playback_job(3, -1, span, 5));
        assert!(Lookback { frames: 5, dir: -1 }.frames_before(100).any(|f| f == 103));
        // hostile sizes stay bounded and never overflow
        assert_eq!(Lookback::backward(i64::MAX).frames_before(0).count() as i64, super::MAX_LOOKBACK);
        assert_eq!(Lookback { frames: -5, dir: 1 }.frames_before(0).count(), 0);
        assert!(Lookback { frames: 3, dir: -1 }.frames_before(i64::MAX).all(|f| f == i64::MAX));
        assert!(Lookback::backward(3).frames_before(i64::MIN).all(|f| f == i64::MIN));
    }

    #[test]
    fn meter_resync_does_not_count_hidden_time() {
        let mut m = PlaybackMeter::default();
        m.start(1.0);
        m.refresh(0, true);
        m.resync(60, false); // window hidden for 2.5 s
        m.refresh(60, true);
        m.refresh(61, true);
        m.finish();
        assert_eq!((m.shown, m.dropped), (2, 0));
    }

    #[test]
    fn meter_counts_frames_not_refreshes() {
        // 24 fps on a 60 Hz display: each frame is due for 2–3 refreshes.
        let mut m = PlaybackMeter::default();
        m.start(1.0);
        for (f, exact) in [(0, true), (0, true), (0, true), (1, false), (1, true), (2, false), (2, false), (3, true)] {
            m.refresh(f, exact);
        }
        m.finish();
        // frame 1 arrived late but was on screen while due → shown; frame 2 never → dropped.
        assert_eq!((m.shown, m.dropped), (3, 1));
    }

    #[test]
    fn meter_counts_skipped_frames_but_not_speed_steps_or_loops() {
        let mut m = PlaybackMeter::default();
        m.start(1.0);
        m.refresh(10, true);
        m.refresh(14, true); // no refresh during 11..13 (UI stalled)
        m.refresh(0, true); // loop restart
        m.finish();
        assert_eq!((m.shown, m.dropped), (3, 3));
        let mut m = PlaybackMeter::default();
        m.start(2.0); // 2× steps over every other frame on purpose
        for f in [0, 2, 4, 6] {
            m.refresh(f, true);
        }
        m.finish();
        assert_eq!((m.shown, m.dropped), (4, 0));
    }

    /// The workers of a dropped server return and release its state (the frame cache, the media
    /// pool, the projects of queued jobs) instead of waiting for jobs for the rest of the process.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn dropping_the_server_ends_its_workers() {
        use super::{FrameKey, FrameServer};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 3);
        let p = Arc::new(filmcraft_project::Project::new("Frames"));
        let key = FrameKey { target: Target::Item(ItemId(999)), frame: 0, size: 32, revision: 0, draft: false };
        server.request(key, filmcraft_time::Tick::ZERO, 0.1, &p, 0);
        let (shared, project) = (Arc::downgrade(&server.shared), Arc::downgrade(&p));
        drop(p);
        drop(server);
        let t0 = Instant::now();
        while (shared.strong_count() > 0 || project.strong_count() > 0) && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(shared.strong_count(), 0, "a worker still holds the dropped server's state");
        assert_eq!(project.strong_count(), 0, "a queued job still holds its project");
    }

    /// A job a worker took from the queue before the server was dropped runs cancelled.
    #[test]
    fn a_job_started_after_the_drop_is_cancelled() {
        use super::{FrameKey, FrameServer, Job, run_job};
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        let job = Job {
            key: FrameKey { target: Target::Item(ItemId(999)), frame: 0, size: 32, revision: 0, draft: false },
            queued: web_time::Instant::now(),
            cancel: Default::default(),
            prefetch: false,
            catch_up: None,
            time: filmcraft_time::Tick::ZERO,
            scale: 0.1,
            project: Arc::new(filmcraft_project::Project::new("Frames")),
            prio: 0,
            view: 0,
        };
        // what `Drop` sets before it cancels the jobs in flight
        server.shared.stop.store(true, Ordering::Relaxed);
        run_job(&server.shared, &job, &server.pool, &server.services, &server.previews);
        assert!(job.cancel.load(Ordering::Relaxed), "the job ran without its cancel flag");
        assert!(!server.is_ready(&job.key), "a cancelled job's frame is not cached");
    }
    /// A sequence plan is made for the caps in its key: the same frame asked for a device without
    /// an effect stage and for one with it gives two cached plans, the CPU image and the plan with
    /// the adjustment step, so a plan made for one device is never shown on the other.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_sequence_plan_is_made_for_the_caps_in_its_key() {
        use super::{FrameKey, FrameServer};
        use filmcraft_media::generators::GeneratorSource;
        use filmcraft_media::{Generator, MediaSource};
        use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
        use filmcraft_render::plan::{DeviceCaps, FramePlan, PlanStep};
        use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let r = FrameRate::FPS_24;
        let mut p = Project::new("Frames");
        let g = GeneratorSource::new(Generator::ColorMatte { color: [0.9, 0.2, 0.1, 1.0] }, 320, 180, r, Tick(2 * TICKS_PER_SECOND));
        let info = g.info().clone();
        let matte = p.add_item(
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
        let adj =
            p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 320, height: 180, rate: r, duration: r.tick_of(24) }, None);
        let seq = p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: r, ..Default::default() }, 2, 0, None);
        for (track, item) in [(0, matte), (1, adj)] {
            let mut ti = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
            if item == adj {
                ti.effects.insert(0, filmcraft_project::find_effect("invert").unwrap().instance());
            }
            p.sequence_mut(seq).unwrap().video_tracks[track].items.push(ti);
        }
        let p = Arc::new(p);
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 2);
        let key = |caps| FrameKey { target: Target::SequencePlan(seq, caps), frame: 0, size: 1000, revision: 0, draft: false };
        for caps in [DeviceCaps::NONE, DeviceCaps::ALL] {
            server.request(key(caps), Tick::ZERO, 1.0, &p, 0);
        }
        let t0 = Instant::now();
        while !(server.is_ready(&key(DeviceCaps::NONE)) && server.is_ready(&key(DeviceCaps::ALL))) && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let none = server.get_plan(&key(DeviceCaps::NONE)).expect("the plan for a device without an effect stage");
        assert!(matches!(none.plan, FramePlan::Image(_)), "no effect stage: the worker renders the frame on the CPU");
        let all = server.get_plan(&key(DeviceCaps::ALL)).expect("the plan for a device with an effect stage");
        assert!(
            matches!(&all.plan, FramePlan::Composite { steps, .. } if steps.iter().any(|st| matches!(st, PlanStep::Adjust { .. }))),
            "an effect stage: the adjustment layer is a step of the plan"
        );
    }

    /// A stabilised clip and a project holding it, for the Warp Stabilizer tests below.
    #[cfg(not(target_arch = "wasm32"))]
    fn stabilised_clip(seconds: i64) -> (filmcraft_project::Project, filmcraft_project::ItemId) {
        use filmcraft_media::generators::GeneratorSource;
        use filmcraft_media::{DemoScene, MediaSource};
        use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, Tick, TimeRange};

        let r = FrameRate::FPS_24;
        let mut p = Project::new("Frames");
        let g = GeneratorSource::demo(DemoScene::OceanSunset);
        let info = g.info().clone();
        let media = p.add_item(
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
        let seq = p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: r, ..Default::default() }, 1, 0, None);
        let mut ti = p.make_track_item(media, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24 * seconds)), r).unwrap();
        ti.scale_to_frame = true;
        ti.effects.push(filmcraft_project::find_effect("warp_stabilizer").unwrap().instance());
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
        (p, seq)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn job(key: super::FrameKey, project: &std::sync::Arc<filmcraft_project::Project>) -> super::Job {
        super::Job {
            key,
            queued: web_time::Instant::now(),
            cancel: Default::default(),
            prefetch: false,
            catch_up: None,
            time: filmcraft_time::FrameRate::FPS_24.tick_of(key.frame),
            scale: 1.0,
            project: project.clone(),
            prio: 0,
            view: 0,
        }
    }

    /// A monitor frame of a stabilised clip doesn't wait for the clip's analysis: it is shown
    /// unstabilised at once (provisional), the server's analysis thread runs the analysis, and
    /// then the provisional frame is dropped so the monitor renders it again, stabilised.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_monitor_frame_is_shown_while_its_clip_is_analysed() {
        let _turn = one_at_a_time();
        use super::{FrameKey, FrameServer, run_job};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let (p, seq) = stabilised_clip(4);
        let p = Arc::new(p);
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        let key = FrameKey { target: Target::Sequence(seq), frame: 30, size: 1000, revision: 1, draft: false };
        let t0 = Instant::now();
        run_job(&server.shared, &job(key, &p), &server.pool, &server.services, &server.previews);
        let shown = server.get(&key).expect("the frame is cached and shown");
        assert!(server.is_provisional(&key), "rendered without its analysis ({:?})", t0.elapsed());
        let keys = filmcraft_render::vfx::stabilizer_keys(&p);
        let done = || keys.iter().all(|&k| filmcraft_render::vfx::stabilizer_analysed(k));
        while !(done() && !server.analysing()) && t0.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(done(), "the analysis thread analysed the clip");
        let t1 = Instant::now();
        while server.is_provisional(&key) && t1.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!server.is_provisional(&key) && server.get(&key).is_none(), "the unstabilised frame is dropped");
        run_job(&server.shared, &job(key, &p), &server.pool, &server.services, &server.previews);
        let stabilised = server.get(&key).expect("rendered again");
        assert!(!server.is_provisional(&key));
        assert_ne!(shown.px, stabilised.px, "now stabilised");
    }

    /// Dragging a trim makes a new analysis for every length: the one running for a clip the
    /// newest project no longer has is stopped instead of finishing first.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_analysis_the_project_no_longer_needs_is_stopped() {
        let _turn = one_at_a_time();
        use super::{FrameKey, FrameServer, provisional};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (p, seq) = stabilised_clip(1);
        let p = Arc::new(p);
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        let wanted = *filmcraft_render::vfx::stabilizer_keys(&p).iter().next().unwrap();
        let (gone, kept) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let key = |revision| FrameKey { target: Target::Sequence(seq), frame: 3, size: 1000, revision, draft: false };
        // an analysis of a clip that is still in the project goes on
        server.shared.analyses.lock().unwrap().running = Some((wanted, false, kept.clone()));
        provisional(&server.shared, &job(key(5), &p), vec![wanted]);
        assert!(!kept.load(Ordering::SeqCst));
        // one of a clip the newer project doesn't have is stopped
        server.shared.analyses.lock().unwrap().running = Some((wanted ^ 1, false, gone.clone()));
        provisional(&server.shared, &job(key(6), &p), vec![wanted]);
        assert!(gone.load(Ordering::SeqCst), "stopped");
    }

    use std::sync::Arc;

    /// Analyses take turns process-wide: the tests that run them take turns too, so one test's
    /// analysis doesn't hold up another's render.
    fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
        L.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A project with one moving source, read through [`Slow`] when `delay` is set, and the
    /// clips `(sequence, start, source in, duration)` in frames, each with a Warp Stabilizer.
    struct Background {
        p: Arc<filmcraft_project::Project>,
        seqs: Vec<filmcraft_project::ItemId>,
        clips: Vec<filmcraft_project::ClipId>,
        server: super::FrameServer,
        session: filmcraft_engine::Session,
    }

    /// A source that takes `delay` for each frame.
    struct Slow(filmcraft_media::SharedSource, std::time::Duration);

    impl filmcraft_media::MediaSource for Slow {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            self.0.info()
        }
        fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            std::thread::sleep(self.1);
            self.0.video_frame(req)
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.0.audio(start, frames, sample_rate)
        }
    }

    fn background(names: &[&str], clips: &[(usize, i64, i64, i64)], delay: Option<std::time::Duration>) -> Background {
        background_on(names, 1, clips, delay)
    }

    /// [`background`] with `tracks` video tracks in each sequence (the clips go on V1).
    fn background_on(names: &[&str], tracks: usize, clips: &[(usize, i64, i64, i64)], delay: Option<std::time::Duration>) -> Background {
        use filmcraft_media::generators::GeneratorSource;
        use filmcraft_media::{DemoScene, MediaSource};
        use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
        use filmcraft_time::{FrameRate, TimeRange};
        let r = FrameRate::FPS_24;
        let mut p = Project::new("Background");
        let g = GeneratorSource::demo(DemoScene::OceanSunset);
        let info = g.info().clone();
        // Analyses of clips without a file identity are keyed by the media item and the clip's
        // place: each fixture's media gets an id of its own, so tests don't share analyses.
        static FIXTURES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        for _ in 0..FIXTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) {
            p.add_item(
                "spacer",
                Label::Iris,
                ItemKind::Media(Box::new(MediaClip {
                    media: MediaRef::Generator(g.generator.clone()),
                    info: info.clone(),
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
        }
        let media = p.add_item(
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
        let seqs: Vec<_> = names
            .iter()
            .map(|n| p.new_sequence(n, SequenceSettings { width: 160, height: 90, frame_rate: r, ..Default::default() }, tracks, 0, None))
            .collect();
        let mut ids = Vec::new();
        for &(seq, start, src_in, dur) in clips {
            let mut ti = p.make_track_item(media, TrackKind::Video, r.tick_of(start), TimeRange::new(r.tick_of(src_in), r.tick_of(dur)), r).unwrap();
            ti.scale_to_frame = true;
            ti.effects.push(filmcraft_project::find_effect("warp_stabilizer").unwrap().instance());
            ids.push(ti.id);
            p.sequence_mut(seqs[seq]).unwrap().video_tracks[0].items.push(ti);
        }
        let session = filmcraft_engine::Session::default();
        if let Some(d) = delay {
            session.media.insert(media, Arc::new(Slow(Arc::new(g), d)));
        }
        let server = super::FrameServer::new(session.media.clone(), session.services.clone(), session.previews.clone(), 1);
        Background { p: Arc::new(p), seqs, clips: ids, server, session }
    }

    impl Background {
        fn key(&self, clip: filmcraft_project::ClipId) -> u64 {
            filmcraft_render::vfx::stabilizer_clips(&self.p, None).into_iter().find(|c| c.clip == clip).map(|c| c.key).expect("a stabilised clip")
        }
        fn show(&self, seq: usize, frame: i64) {
            self.server.set_view(&self.p, 1, Some(self.seqs[seq]), filmcraft_time::FrameRate::FPS_24.tick_of(frame), false);
        }
        fn started(&self) -> Vec<u64> {
            self.server.shared.analyses.lock().unwrap().started.clone()
        }
        fn running(&self) -> Option<u64> {
            self.server.shared.analyses.lock().unwrap().running.as_ref().map(|r| r.0)
        }
        fn settled(&self, k: u64) -> bool {
            self.server.shared.analyses.lock().unwrap().settled.contains(&k)
        }
        /// Wait (up to `secs`) for `f`.
        fn until(&self, secs: u64, f: impl Fn(&Self) -> bool) -> bool {
            let t0 = std::time::Instant::now();
            while !f(self) {
                if t0.elapsed() > std::time::Duration::from_secs(secs) {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            true
        }
    }

    /// An open project's stabilised clips are all analysed: the one under the playhead first, then
    /// the sequence on screen in timeline order, then the other sequences by name. Disabled clips
    /// and effects are left alone.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_open_project_is_analysed_in_order() {
        let _turn = one_at_a_time();
        let mut b = background(
            &["Visible", "b second", "A first"],
            &[(0, 96, 40, 12), (0, 0, 0, 12), (0, 48, 20, 12), (1, 0, 60, 12), (2, 0, 80, 12), (0, 150, 100, 12), (0, 200, 120, 12)],
            None,
        );
        {
            let p = Arc::make_mut(&mut b.p);
            let q = p.sequence_mut(b.seqs[0]).unwrap();
            let (off, no_fx) = (b.clips[5], b.clips[6]);
            for c in &mut q.video_tracks[0].items {
                if c.id == off {
                    c.enabled = false;
                }
                if c.id == no_fx {
                    c.effects.iter_mut().filter(|e| e.effect == "warp_stabilizer").for_each(|e| e.enabled = false);
                }
            }
        }
        let k = |i: usize| b.key(b.clips[i]);
        let want = vec![k(2), k(1), k(0), k(4), k(3)];
        b.show(0, 50);
        assert!(b.until(120, |b| want.iter().all(|k| b.settled(*k)) && b.running().is_none()), "analysed {:?}", b.started());
        // an analysis stopped part way (another test's render waited for its turn) starts again
        let mut first = Vec::new();
        for k in b.started() {
            if !first.contains(&k) {
                first.push(k);
            }
        }
        assert_eq!(first, want, "under the playhead, then Visible in timeline order, then A first, then b second");
        assert!(!b.server.analysing());
    }

    /// More stabilised clips than the render crate keeps finished paths of, one of them with no
    /// frame to read: each is analysed once, and the thread goes idle.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_analysis_thread_finishes_a_large_project() {
        let _turn = one_at_a_time();
        let clips: Vec<(usize, i64, i64, i64)> = (0..70).map(|i| (0, i * 2, i * 2, 2)).collect();
        let mut b = background(&["Many"], &clips, None);
        {
            use filmcraft_media::MediaSource;
            let p = Arc::make_mut(&mut b.p);
            let info = filmcraft_media::generators::GeneratorSource::demo(filmcraft_media::DemoScene::OceanSunset).info().clone();
            let gone = p.add_item(
                "gone.mov",
                filmcraft_project::Label::Iris,
                filmcraft_project::ItemKind::Media(Box::new(filmcraft_project::MediaClip {
                    media: filmcraft_project::MediaRef::File { path: "/nonexistent/gone.mov".into() },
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
            let r = filmcraft_time::FrameRate::FPS_24;
            let mut ti = p
                .make_track_item(
                    gone,
                    filmcraft_project::TrackKind::Video,
                    r.tick_of(200),
                    filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, r.tick_of(4)),
                    r,
                )
                .unwrap();
            ti.effects.push(filmcraft_project::find_effect("warp_stabilizer").unwrap().instance());
            p.sequence_mut(b.seqs[0]).unwrap().video_tracks[0].items.push(ti);
        }
        b.show(0, 1000);
        let all = filmcraft_render::vfx::stabilizer_clips(&b.p, None);
        assert_eq!(all.len(), 71);
        assert!(
            b.until(240, |b| all.iter().all(|c| b.settled(c.key)) && b.running().is_none()),
            "{} of 71 settled",
            all.iter().filter(|c| b.settled(c.key)).count()
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        let started = b.started();
        let unique: std::collections::HashSet<u64> = started.iter().copied().collect();
        assert_eq!(unique.len(), 71, "each analysed");
        assert!(started.len() < 2 * 71, "{} starts for 71 clips: none again and again", started.len());
        assert!(!b.server.analysing() && b.running().is_none(), "idle");
    }

    /// Moving the playhead onto another clip moves the analysis there at once; the one it left
    /// goes on later.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_analysis_follows_the_playhead() {
        let _turn = one_at_a_time();
        let b = background(&["s"], &[(0, 0, 0, 48), (0, 48, 100, 48)], Some(std::time::Duration::from_millis(20)));
        let (first, second) = (b.key(b.clips[0]), b.key(b.clips[1]));
        b.show(0, 10);
        assert!(b.until(30, |b| b.running() == Some(first)));
        std::thread::sleep(std::time::Duration::from_millis(100));
        b.show(0, 60);
        assert!(b.until(60, |b| b.settled(second)), "{:?}", b.started());
        assert_eq!(b.started()[..2], [first, second], "the second clip was started as soon as the playhead moved");
        assert!(!b.settled(first) || b.started().len() == 3, "the first was stopped, then finished after");
        assert!(b.until(60, |b| b.settled(first)), "and it is finished in the background");
    }

    /// A render that waits for an analysis (an export) doesn't wait behind a background one.
    /// Frames take 50 ms to read, so the background analysis needs at least 6 s and the render
    /// well under half of that, however coarse the platform's timers (Windows sleeps in 15.6 ms
    /// steps).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_background_analysis_gives_way_to_a_render() {
        let _turn = one_at_a_time();
        let b = background(&["s"], &[(0, 0, 0, 120), (0, 200, 200, 6)], Some(std::time::Duration::from_millis(50)));
        let (long, short) = (b.key(b.clips[0]), b.key(b.clips[1]));
        // the playhead on neither: both are background analyses, the long one first
        b.show(0, 150);
        assert!(b.until(30, |b| b.running() == Some(long)));
        let t0 = std::time::Instant::now();
        let provider = b.session.media.provider(b.p.clone(), b.session.services.clone());
        let r = filmcraft_time::FrameRate::FPS_24;
        filmcraft_render::render_sequence(&b.p, b.seqs[0], r.tick_of(202), filmcraft_render::RenderOptions::default(), &provider);
        let took = t0.elapsed();
        assert!(filmcraft_render::vfx::stabilizer_analysed(short), "the render analysed its clip");
        assert!(!b.settled(long), "the background analysis stopped for it");
        assert!(took < std::time::Duration::from_secs(3), "rendered in {took:?}, not behind the 120-frame analysis");
        assert!(b.until(60, |b| b.settled(long)), "and went on after");
    }
    /// A clip covered by an opaque clip above it is analysed after every clip that can be seen,
    /// even under the playhead, and a frame that only lacks its analysis shows no badge.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_hidden_clip_is_analysed_last() {
        let _turn = one_at_a_time();
        let mut b = background_on(&["s"], 2, &[(0, 0, 0, 12), (0, 24, 40, 12)], None);
        {
            use filmcraft_media::MediaSource;
            let p = Arc::make_mut(&mut b.p);
            let mut info = filmcraft_media::generators::GeneratorSource::demo(filmcraft_media::DemoScene::OceanSunset).info().clone();
            if let Some(v) = &mut info.video {
                v.has_alpha = false;
            }
            let cover = p.add_item(
                "cover.mov",
                filmcraft_project::Label::Iris,
                filmcraft_project::ItemKind::Media(Box::new(filmcraft_project::MediaClip {
                    media: filmcraft_project::MediaRef::File { path: "/footage/cover.mov".into() },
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
            let r = filmcraft_time::FrameRate::FPS_24;
            let mut ti = p
                .make_track_item(
                    cover,
                    filmcraft_project::TrackKind::Video,
                    filmcraft_time::Tick::ZERO,
                    filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, r.tick_of(20)),
                    r,
                )
                .unwrap();
            ti.scale_to_frame = true;
            p.sequence_mut(b.seqs[0]).unwrap().video_tracks[1].items.push(ti);
        }
        let (hidden, seen) = (b.key(b.clips[0]), b.key(b.clips[1]));
        assert!(filmcraft_render::vfx::stabilizer_clips(&b.p, None).iter().any(|c| c.key == hidden && c.hidden));
        // a frame under the playhead that went without the hidden clip's analysis only
        let frame = super::FrameKey { target: Target::Sequence(b.seqs[0]), frame: 5, size: 1000, revision: 1, draft: false };
        super::provisional(&b.server.shared, &job(frame, &b.p), vec![hidden]);
        assert!(b.server.is_provisional(&frame), "rendered again once it is analysed");
        assert!(!b.server.waits_for_shown_analysis(&frame), "but nothing it shows is waiting");
        b.show(0, 5);
        assert!(b.until(120, |b| b.settled(hidden) && b.settled(seen)), "{:?}", b.started());
        assert_eq!(b.started()[..2], [seen, hidden], "the clip that can be seen first");
    }
    /// No analysis runs while playing, not even the one under the playhead; it goes on after.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn playback_pauses_every_analysis() {
        let _turn = one_at_a_time();
        let b = background(&["s"], &[(0, 0, 0, 120)], Some(std::time::Duration::from_millis(20)));
        let clip = b.key(b.clips[0]);
        b.show(0, 10);
        assert!(b.until(30, |b| b.running() == Some(clip)));
        let r = filmcraft_time::FrameRate::FPS_24;
        b.server.set_view(&b.p, 1, Some(b.seqs[0]), r.tick_of(12), true);
        assert!(b.until(10, |b| b.running().is_none()), "stopped for playback");
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(b.running().is_none() && b.started().len() == 1, "nothing started while playing: {:?}", b.started());
        b.server.set_view(&b.p, 1, Some(b.seqs[0]), r.tick_of(30), false);
        assert!(b.until(30, |b| b.started().len() == 2), "it goes on once playback stops");
        assert!(b.until(60, |b| b.settled(clip)));
    }

    /// A clip analysed before (kept on disk, or by a render) is settled by looking, not in its
    /// turn, and frames fetched ahead don't change what is wanted now.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_analysed_clip_takes_no_turn() {
        let _turn = one_at_a_time();
        let b = background(&["s"], &[(0, 0, 0, 12), (0, 24, 40, 12)], None);
        let (done, other) = (b.key(b.clips[0]), b.key(b.clips[1]));
        let provider = b.session.media.provider(b.p.clone(), b.session.services.clone());
        let clips = filmcraft_render::vfx::stabilizer_clips(&b.p, None);
        let first = clips.iter().find(|c| c.key == done).unwrap();
        assert_eq!(filmcraft_render::vfx::analyse_stabilizer(&b.p, first, &provider), filmcraft_render::vfx::AnalysisRun::Settled);
        // the app shows its view first (each UI tick), the playhead past both clips
        b.show(0, 1000);
        // a frame fetched ahead that went without the other clip's analysis
        let frame = super::FrameKey { target: Target::Sequence(b.seqs[0]), frame: 26, size: 1000, revision: 1, draft: false };
        let mut ahead = job(frame, &b.p);
        ahead.prefetch = true;
        ahead.prio = 1;
        super::provisional(&b.server.shared, &ahead, vec![other]);
        assert!(b.server.shared.analyses.lock().unwrap().current.is_empty(), "not what the screen shows");
        // while its analysis runs (or once it has), the view still doesn't want it now: it isn't stopped
        assert!(b.until(60, |b| b.running() == Some(other) || b.settled(other)), "{:?}", b.started());
        b.show(0, 1000);
        assert!(b.until(60, |b| b.settled(done) && b.settled(other)), "{:?}", b.started());
        assert_eq!(b.started(), vec![other], "only the clip that needed it was analysed");
    }
    /// A render of a project of its own (the eyedropper's, under a revision of its own) doesn't
    /// become the view: the app's next views are still taken.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_auxiliary_render_does_not_replace_the_view() {
        let _turn = one_at_a_time();
        let b = background(&["s"], &[(0, 0, 0, 12)], None);
        b.show(0, 1000);
        let own = Arc::new((*b.p).clone());
        let frame = super::FrameKey { target: Target::Sequence(b.seqs[0]), frame: 3, size: 100, revision: 1 ^ 0x5eed_d70b_0000_0000, draft: false };
        super::provisional(&b.server.shared, &job(frame, &own), vec![b.key(b.clips[0])]);
        let view = |b: &Background| b.server.shared.analyses.lock().unwrap().view.as_ref().map(|v| (v.revision, Arc::ptr_eq(&v.project, &b.p)));
        assert_eq!(view(&b), Some((1, true)), "the app's view stays");
        let r = filmcraft_time::FrameRate::FPS_24;
        b.server.set_view(&b.p, 2, Some(b.seqs[0]), r.tick_of(5), false);
        assert_eq!(view(&b), Some((2, true)), "and the next one is taken");
    }

    /// A source that can't be read without panicking.
    struct Panics(filmcraft_media::MediaInfo);

    impl filmcraft_media::MediaSource for Panics {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.0
        }
        fn video_frame(&self, _: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            panic!("a decoder bug")
        }
        fn audio(&self, _: i64, _: usize, _: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            panic!("a decoder bug")
        }
    }

    /// An analysis that fails (here its decoder panics) is not asked for again and again by the
    /// frames that go without it, and those frames are final as they are.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_failed_analysis_is_not_run_again() {
        use filmcraft_media::MediaSource;
        let _turn = one_at_a_time();
        let b = background(&["s"], &[(0, 0, 0, 12)], None);
        let media = b.p.sequence(b.seqs[0]).unwrap().video_tracks[0].items[0].item;
        let info = filmcraft_media::generators::GeneratorSource::demo(filmcraft_media::DemoScene::OceanSunset).info().clone();
        b.session.media.insert(media, Arc::new(Panics(info)));
        let key = b.key(b.clips[0]);
        b.show(0, 1000);
        assert!(b.until(60, |b| b.settled(key) && b.running().is_none()));
        for f in 0..5 {
            let frame = super::FrameKey { target: Target::Sequence(b.seqs[0]), frame: f, size: 100, revision: 1, draft: false };
            super::provisional(&b.server.shared, &job(frame, &b.p), vec![key]);
            assert!(!b.server.is_provisional(&frame), "nothing to wait for");
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(b.started(), vec![key], "analysed once");
    }

    /// Provisional frames the caches let go of are forgotten, not scanned again and again.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn evicted_provisional_frames_are_forgotten() {
        let _turn = one_at_a_time();
        let b = background(&["s"], &[(0, 0, 0, 12)], None);
        let key = b.key(b.clips[0]);
        for f in 0..200 {
            let frame = super::FrameKey { target: Target::Sequence(b.seqs[0]), frame: f, size: 100, revision: 1, draft: false };
            super::provisional(&b.server.shared, &job(frame, &b.p), vec![key ^ 1]);
        }
        let n = b.server.shared.provisional.lock().unwrap().len();
        assert!(n <= 64, "{n} provisional frames kept for 200 rendered and none cached");
    }

    /// A frame dropped once its analyses are settled is announced, once.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn settled_frames_are_announced() {
        let _turn = one_at_a_time();
        let b = background(&["s"], &[(0, 0, 0, 12)], None);
        let key = b.key(b.clips[0]);
        let frame = super::FrameKey { target: Target::Sequence(b.seqs[0]), frame: 3, size: 100, revision: 1, draft: false };
        super::provisional(&b.server.shared, &job(frame, &b.p), vec![key]);
        b.server.shared.done.lock().unwrap().insert(frame, Arc::new(super::Rgba { w: 1, h: 1, px: vec![0; 4] }));
        let plan = filmcraft_render::plan::FramePlan::Layers { width: 1, height: 1, layers: Vec::new() };
        let prepared = filmcraft_gpu::prepare(&plan);
        b.server.shared.plans.lock().unwrap().insert(frame, super::GpuPlan { plan, prepared });
        let (seen, none, _) = b.server.settled_frames(0);
        assert!(none.is_empty());
        b.server.shared.analyses.lock().unwrap().settled.insert(key);
        assert!(super::drop_provisional(&b.server.shared));
        let (seen2, keys, overflowed) = b.server.settled_frames(seen);
        assert_eq!((keys, overflowed), (vec![frame], false));
        assert!(b.server.get(&frame).is_none() && b.server.get_plan(&frame).is_none(), "out of both caches");
        assert!(!b.server.shared.settled_frames.lock().unwrap().announced_cached, "and out of them when it was announced");
        assert_eq!(b.server.settled_frames(seen2).1, Vec::<super::FrameKey>::new(), "once");
        // more than are kept for the app to read: it hears that some were let go of
        let many: Vec<super::FrameKey> = (0..super::MAX_SETTLED as i64 + 10).map(|f| super::FrameKey { frame: f, ..frame }).collect();
        b.server.announce_settled_for_test(many);
        let (_, kept, overflowed) = b.server.settled_frames(seen2);
        assert_eq!((kept.len(), overflowed), (super::MAX_SETTLED, true));
    }

    /// Two clips of the same frames of a source share an analysis: it is a hidden one only when
    /// every clip that uses it is hidden.
    #[test]
    fn an_analysis_one_visible_clip_uses_is_not_hidden() {
        use filmcraft_render::vfx::StabilizerClip;
        let seq = filmcraft_project::ItemId(1);
        let clip = |id: u64, hidden: bool, start: i64| StabilizerClip {
            key: 0xAB,
            sequence: seq,
            clip: filmcraft_project::ClipId(id),
            effect: 2,
            start: filmcraft_time::Tick(start),
            end: filmcraft_time::Tick(start + 100),
            hidden,
        };
        let mut a = super::Analyses { clips_for: Some((1, Some(seq))), ..Default::default() };
        a.set_clips(vec![clip(1, true, 0), clip(2, false, 500)]);
        a.current = vec![0xAB];
        assert!(!a.hidden(0xAB), "the visible clip needs it");
        assert_eq!(a.foreground(), vec![0xAB]);
        a.set_clips(vec![clip(1, true, 0), clip(2, true, 500)]);
        assert!(a.hidden(0xAB), "all its clips hidden");
        assert!(a.foreground().is_empty());
        assert!(!a.hidden(0xCD), "a key no clip uses isn't hidden");
    }

    /// The queue lists each analysis once: what the view wants, then visible clips', then hidden
    /// ones' in timeline order; a key shared with a visible clip is a visible one.
    #[test]
    fn the_analysis_queue_lists_each_key_once_hidden_last() {
        use filmcraft_render::vfx::StabilizerClip;
        let seq = filmcraft_project::ItemId(1);
        let clip = |id: u64, key: u64, hidden: bool, start: i64| StabilizerClip {
            key,
            sequence: seq,
            clip: filmcraft_project::ClipId(id),
            effect: 2,
            start: filmcraft_time::Tick(start),
            end: filmcraft_time::Tick(start + 100),
            hidden,
        };
        let project = Arc::new(filmcraft_project::Project::new("p"));
        let view = super::View { revision: 1, project, sequence: Some(seq), playhead: filmcraft_time::Tick(650), playing: false };
        let mut a = super::Analyses { clips_for: Some((1, Some(seq))), view: Some(view), background: true, ..Default::default() };
        a.set_clips(vec![
            clip(1, 0xA, true, 0),
            clip(2, 0xB, true, 100),
            clip(3, 0xC, false, 200),
            clip(4, 0xA, false, 300),
            clip(5, 0xD, false, 400),
            clip(6, 0xE, true, 600),
            clip(7, 0xD, false, 600),
        ]);
        a.current = vec![0xC, 0xC];
        a.settled.insert(0xB);
        // 0xD and 0xE are under the playhead (650), but 0xE is hidden
        assert_eq!(a.foreground(), vec![0xC, 0xD]);
        assert_eq!(a.order(), vec![0xC, 0xD, 0xA, 0xE]);
        a.background = false;
        assert_eq!(a.order(), vec![0xC, 0xD], "without background work only the view's");
    }

    /// A final frame on screen releases what the frame before it wanted: the clip it left is a
    /// background analysis again (it waits for quiet monitors and gives way), not the view's.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_final_frame_releases_what_the_last_one_wanted() {
        let _turn = one_at_a_time();
        let b = background(&["s"], &[(0, 0, 0, 12), (0, 24, 40, 12)], None);
        let (left, here) = (b.key(b.clips[0]), b.key(b.clips[1]));
        let provider = b.session.media.provider(b.p.clone(), b.session.services.clone());
        let clips = filmcraft_render::vfx::stabilizer_clips(&b.p, None);
        filmcraft_render::vfx::analyse_stabilizer(&b.p, clips.iter().find(|c| c.key == here).unwrap(), &provider);
        // the view, playing so nothing runs meanwhile; then a frame of the first clip shown unstabilised
        let r = filmcraft_time::FrameRate::FPS_24;
        b.server.set_view(&b.p, 1, Some(b.seqs[0]), r.tick_of(100), true);
        let frame = |f: i64| super::FrameKey { target: Target::Sequence(b.seqs[0]), frame: f, size: 1000, revision: 1, draft: false };
        b.server.shared.done.lock().unwrap().insert(frame(3), Arc::new(super::Rgba { w: 1, h: 1, px: vec![0; 4] }));
        super::provisional(&b.server.shared, &job(frame(3), &b.p), vec![left]);
        assert_eq!(b.server.shared.analyses.lock().unwrap().foreground(), vec![left]);
        // the playhead on the second clip, analysed: its frame is final
        super::run_job(&b.server.shared, &job(frame(30), &b.p), &b.server.pool, &b.server.services, &b.server.previews);
        assert!(!b.server.is_provisional(&frame(30)));
        assert!(b.server.shared.analyses.lock().unwrap().foreground().is_empty(), "the first clip's analysis is no longer the view's");
        // back on the first clip's cached frame: wanted again; then on the final one: released
        b.server.request(frame(3), r.tick_of(3), 1.0, &b.p, 0);
        assert_eq!(b.server.shared.analyses.lock().unwrap().current, vec![left]);
        b.server.request(frame(30), r.tick_of(30), 1.0, &b.p, 0);
        assert!(b.server.shared.analyses.lock().unwrap().current.is_empty());
        // an auxiliary frame (another revision) changes nothing
        super::provisional(&b.server.shared, &job(frame(3), &b.p), vec![left]);
        let aux = super::FrameKey { revision: 99, ..frame(30) };
        b.server.shared.done.lock().unwrap().insert(aux, Arc::new(super::Rgba { w: 1, h: 1, px: vec![0; 4] }));
        b.server.request(aux, r.tick_of(30), 1.0, &b.p, 0);
        assert_eq!(b.server.shared.analyses.lock().unwrap().current, vec![left], "not the view's frame");
    }

    /// A foreground analysis the view no longer wants stops (to go on later as a background one,
    /// which gives way to renders); a background one goes on while the view wants nothing else.
    #[test]
    fn an_analysis_the_view_no_longer_wants_stops() {
        // the background check reads how many renders wait for an analysis, process-wide
        let _turn = one_at_a_time();
        use filmcraft_render::vfx::StabilizerClip;
        use std::sync::atomic::{AtomicBool, Ordering};
        let seq = filmcraft_project::ItemId(1);
        let clip = StabilizerClip {
            key: 0xA1,
            sequence: seq,
            clip: filmcraft_project::ClipId(1),
            effect: 2,
            start: filmcraft_time::Tick(0),
            end: filmcraft_time::Tick(100),
            hidden: false,
        };
        let project = Arc::new(filmcraft_project::Project::new("p"));
        let view = super::View { revision: 1, project, sequence: Some(seq), playhead: filmcraft_time::Tick(500), playing: false };
        let mut a = super::Analyses { clips_for: Some((1, Some(seq))), view: Some(view), background: true, ..Default::default() };
        a.set_clips(vec![clip]);
        let run = |a: &mut super::Analyses, background: bool| {
            let stop = Arc::new(AtomicBool::new(false));
            a.running = Some((0xA1, background, stop.clone()));
            a.preempt();
            stop.load(Ordering::SeqCst)
        };
        a.current = vec![0xA1];
        assert!(!run(&mut a, false), "wanted: it goes on");
        a.current.clear();
        assert!(run(&mut a, false), "released by a final frame: it stops");
        assert!(!run(&mut a, true), "as a background analysis it goes on");
    }
}
