//! Background frame rendering for monitors, thumbnails and playback prefetch.
//!
//! A small pool of worker threads pulls prioritised jobs (the frame on screen first, then the
//! frames playback will need next, then thumbnails). Results land in a byte-budgeted cache keyed
//! by (target, frame, scale, revision); the UI shows the exact frame when ready and otherwise holds
//! the nearest frame it already has, so scrubbing never flashes black and never blocks the UI.
//! Sequence frames inside a rendered segment come from its render preview instead of the live
//! render (see `filmcraft_engine::previews`).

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
    /// Output width in pixels (thumbnails) or scale Ã—1000 (monitors).
    pub size: u32,
    pub revision: u64,
    /// Draft decoding (reduced-resolution playback with Settings â–¸ Playback â–¸ Draft decoding):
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

/// Whether a monitor may play with draft decoding at all ([`draft_playback`]'s `enabled`): the
/// preference is on, and the monitor renders on the GPU or its CPU preview is not in Accuracy
/// mode. Playback and the paused prefetch of its first frames ask the same, so the frames
/// prefetched are the ones playback asks for.
pub fn draft_allowed(preference: bool, gpu: bool, cpu_accuracy: bool) -> bool {
    preference && (gpu || !cpu_accuracy)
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
    /// While playing forward: the time of the frame playback shows right before this one, so the
    /// source pictures between the two need not be handed out
    /// (`filmcraft_media::cancel::with_playback_previous`).
    previous: Option<Tick>,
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
    /// How busy the decoders were recently ([`source_bound`]).
    pace: Mutex<DecoderPace>,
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
    /// Set while a native worker decodes a background item. The decoder can
    /// itself consume multiple cores. Keep the remaining workers free for monitors.
    #[cfg(not(target_arch = "wasm32"))]
    thumbnail_busy: AtomicBool,
    thumbnail_resume: Mutex<Option<Instant>>,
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

    /// [`Self::bytes`] of the same frame rendered at `area` times this plan's output area. What
    /// the CPU rendered at the output size scales with it: its finished image (a fallback, e.g. a
    /// wide-gamut sequence) with its prepared texels, and its layers (graphics, effects, caption
    /// overlays), which are linear float RGBA ([`PixelData::RgbaF32`], the compositor's working
    /// format). The pictures of sources (Y'CbCr planes, 8-bit RGBA stills) stay at their decoded
    /// size, whatever their dimensions. A float source picture (an EXR still) cannot be told from
    /// a CPU render and keeps its size at any resolution, so a float layer grows with the area
    /// but never shrinks below what it holds: an estimate too large asks for fewer frames, one
    /// too small could ask for more than the cache keeps.
    fn bytes_at(&self, area: f64) -> usize {
        use filmcraft_frame::PixelData;
        use filmcraft_render::plan::{FramePlan, PlanLayer, PlanStep};
        let scaled = |b: usize| (b as f64 * area).ceil() as usize;
        let layers = |ls: &[PlanLayer]| -> usize {
            ls.iter()
                .map(|l| {
                    let b = l.frame.byte_size();
                    if matches!(l.frame.data, PixelData::RgbaF32(_)) { b.max(scaled(b)) } else { b }
                })
                .sum()
        };
        match &self.plan {
            FramePlan::Image(img) => scaled(img.px.len() * size_of::<f32>() + self.prepared.bytes()),
            FramePlan::Layers { layers: ls, .. } => layers(ls) + self.prepared.bytes(),
            FramePlan::Composite { steps, .. } => {
                let frames: usize = steps
                    .iter()
                    .map(|s| match s {
                        PlanStep::Layers(ls) => layers(ls),
                        PlanStep::Transition { inputs, .. } => inputs.iter().map(|ls| layers(ls)).sum(),
                        PlanStep::Adjust { .. } => 0,
                    })
                    .sum();
                frames + self.prepared.bytes()
            }
        }
    }
}

/// Finished plans, bounded by count and bytes (oldest use evicted first).
#[derive(Default)]
struct PlanCache {
    map: HashMap<FrameKey, (Arc<GpuPlan>, u64, usize)>,
    clock: u64,
    bytes: usize,
    /// Plans playback wants kept ([`Self::want`]); 0 until it says.
    wanted: usize,
}

impl PlanCache {
    /// Plans kept at most at ordinary frame rates, besides [`Self::BUDGET`].
    const BASE: usize = 96;
    /// The most plans kept whatever playback wants.
    const CEILING: usize = 512;
    const BUDGET: usize = 1 << 30;

    /// Plans kept at most: [`Self::BASE`], or what playback wants up to [`Self::CEILING`].
    fn max(&self) -> usize {
        self.wanted.clamp(Self::BASE, Self::CEILING)
    }

    /// Keep at least `frames` plans: what playback asks for ahead plus its start buffer. 96 held
    /// a tenth of a second at 960 fps (the start buffer was never complete and frames prefetched
    /// ahead were evicted before they were shown), while a fixed larger count held seconds of
    /// pictures at 30 fps that the decoders then had to make room for.
    fn want(&mut self, frames: usize) {
        self.wanted = frames;
    }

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
        let max = self.max();
        if self.map.len() > max || self.bytes > Self::BUDGET {
            let mut v: Vec<(u64, FrameKey, usize)> = self.map.iter().map(|(k, v)| (v.1, *k, v.2)).collect();
            v.sort_unstable_by_key(|x| x.0);
            for (_, k, b) in v {
                if self.map.len() <= max && self.bytes <= Self::BUDGET {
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
    /// Waiting to start: the frame step to the next of the [`preroll_frames`] playback waits for,
    /// and how many it waits for.
    preroll: Option<(i64, i64)>,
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
    /// While playing: the newest at or behind the playhead and the nearest [`PLAYING_KEPT`] âˆ’ 1 ahead of it. A value
    /// dragged during playback makes every frame's revision an older one by the time it is
    /// rendered, and the monitor shows those ([`FrameServer::recent`]): they take the places frames
    /// of the revision due leave free.
    fn kept<'a>(&self, keys: impl Iterator<Item = &'a FrameKey>) -> Vec<FrameKey> {
        if let Some((step, count)) = self.preroll {
            return keys.filter(|k| self.lag(k) == Some(0) && preroll_frames(self.at.frame, step, count).any(|f| f == k.frame)).copied().collect();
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
    /// `ahead` frames past it, or waiting to start for `preroll` (step, count) frames; frames it no
    /// longer keeps go back under the budget.
    fn play(&mut self, at: FrameKey, dir: i64, ahead: i64, preroll: Option<(i64, i64)>) {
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
    repaint: Arc<Mutex<Option<egui::Context>>>,
}

struct FrameRequest<'a> {
    key: FrameKey,
    time: Tick,
    scale: f32,
    project: &'a Arc<Project>,
    priority: u32,
    prefetch: bool,
    scrub: bool,
    catch_up: Option<Tick>,
    /// See [`Job::previous`].
    previous: Option<Tick>,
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

/// Seconds of frames ready before playback starts its clock, and decoded ahead of a paused
/// playhead, when that is more than [`PREROLL_FRAMES`] (high frame rates). Six frames are 6 ms
/// at 960 fps, and in the first second after Play a hardware decoder whose GPU is still clocking
/// up from idle made about 810 pictures a second: the picture ran up to 0.15 s behind.
pub const START_BUFFER_S: f64 = 0.2;

/// The most frames [`start_buffer_frames`] asks for.
pub const MAX_START_BUFFER: i64 = 240;

/// Frames [`FrameServer::preroll_ready`] waits for and [`FrameServer::prefetch_paused`] decodes
/// ahead at `fps` shown frames a second: [`START_BUFFER_S`] of them, at least [`PREROLL_FRAMES`],
/// at most [`MAX_START_BUFFER`].
pub fn start_buffer_frames(fps: f64) -> i64 {
    let frames = (fps * START_BUFFER_S).ceil();
    if !frames.is_finite() {
        return PREROLL_FRAMES;
    }
    PREROLL_FRAMES.max(frames.min(MAX_START_BUFFER as f64) as i64)
}

/// [`start_buffer_frames`] for frames of `frame_bytes` in a cache that keeps `budget` bytes: at
/// most what half of it holds (the rest keeps the frames shown and asked for ahead), at least
/// [`PREROLL_FRAMES`]. A start buffer the cache cannot hold at once is never complete: its first
/// frames are evicted while the last decode, and every start waited for the preroll timeout.
pub fn start_frames_within(fps: f64, frame_bytes: usize, budget: usize) -> i64 {
    let want = start_buffer_frames(fps);
    if frame_bytes == 0 {
        return want;
    }
    want.min(i64::try_from(budget / 2 / frame_bytes).unwrap_or(i64::MAX)).max(PREROLL_FRAMES)
}

/// What [`FrameServer::request_ahead`] asks for: from `key` (a sequence at `rate`, rendered at
/// `scale`), the frames `lead + i * stride` frames away, `step` timeline frames each, in direction
/// `dir` (`spacing`); `ahead` of them that are not ready, scanning at most `scan`. `grace`: the
/// look-back before the playhead within which pictures are not late, when catching up applies
/// (forward play with the clock running).
struct Ahead<'a> {
    key: FrameKey,
    rate: filmcraft_time::FrameRate,
    scale: f32,
    project: &'a Arc<Project>,
    spacing: (i64, i64, i64, i64),
    grace: Option<Tick>,
    ahead: i64,
    scan: i64,
}

/// Queue priority of the frames decoded ahead of a paused playhead: after anything the monitors
/// or playback ask for.
const PAUSED_PREFETCH_PRIORITY: u32 = 1000;

/// Frames from one of the [`preroll_frames`] to the next at `speed`, negative in reverse: the
/// frames playback shows.
fn preroll_step(speed: f64) -> i64 {
    (speed.abs().max(1.0) as i64) * if speed < 0.0 { -1 } else { 1 }
}

/// The frames playback from `frame` waits for: `count` of them ([`FrameServer::start_frames`]),
/// `step` apart.
fn preroll_frames(frame: i64, step: i64, count: i64) -> impl Iterator<Item = i64> {
    (0..count).map(move |i| frame + i * step)
}

/// Seconds of media behind the requested frame that a seek keeps decoding as it catches up, and
/// the point further back than which frames are skipped while seeking. Keeping the same nearby
/// pictures on forward and reverse scrubs matters because a drag can reverse before the previous
/// seek is displayed. The previous request alone does not establish which frames the user will
/// need on release.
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
/// The decoder is the serialized stage, so the queue *is* the latency of every picture â€” and of a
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
/// the newest picture the source has ([`FrameServer::plan_lookback`]) â€” dropping frames instead of
/// freezing (#2696).
pub fn source_cannot_keep_up(source_cost: f64, fps: f64) -> bool {
    source_cost * fps > 1.0
}

/// Whether playback is bound by its source ([`SOURCE_BOUND_AHEAD`]): a job waits longer for its
/// source picture than a frame lasts (`job_cost`, see [`FrameServer::source_estimate`]) *and* how
/// busy the decoders were over the last moments of decoding (`busy`, the share of the time spent
/// decoding, [`DecoderPace`]) does not say they keep up.
///
/// A job's wait is not the decoder's pace: a sequential or pipelined decoder (a long-GOP stream at
/// 960 fps, the Windows hardware decoder's readback ring) answers one request only after decoding
/// the pictures before it, which the next jobs then find decoded. Treating that wait as the cost of
/// a frame put a decoder that keeps up into the short source-bound queue, whose jobs then all came
/// in late. Decoders that keep up idle part of the time; busy all of it, they are what playback
/// waits for, however many samples each frame takes (a 960 fps source on a 30 fps timeline decodes
/// 32 a frame). Decoding for other sources only makes them busier, so it can only leave the job
/// cost's verdict standing. Without a measured pace (`None`) the job cost decides alone.
pub fn source_bound(job_cost: f64, busy: Option<f64>, fps: f64) -> bool {
    // the decoders must keep up with a margin: at the limit, any hiccup is never caught up
    const MARGIN: f64 = 1.05;
    source_cannot_keep_up(job_cost, fps) && !busy.is_some_and(|b| b * MARGIN < 1.0)
}

/// Seconds of frames playback keeps asked for beyond one picture's latency while the source keeps
/// up: a hiccup (another process, a slow read) uses them up instead of putting the decoder behind
/// the playhead. Matters at high frame rates, where the decoder has little spare capacity to
/// catch up with, and a stream of reference pictures has nothing it could skip.
pub const PLAYBACK_BUFFER_S: f64 = 0.06;

/// The most frames playback asks for ahead of the playhead.
pub const MAX_AHEAD: i64 = 120;

/// Frames queued ahead of the playhead while playing and not source-bound: the fixed
/// [`prefetch_depth`], or a picture's `latency` (s) plus [`PLAYBACK_BUFFER_S`] in frames at `fps`
/// when that is more (high frame rates), at most [`MAX_AHEAD`].
pub fn playback_ahead(speed: f64, fps: f64, latency: Option<f64>) -> i64 {
    let base = prefetch_depth(speed);
    let frames = (latency.unwrap_or(0.0).max(0.0) + PLAYBACK_BUFFER_S) * fps;
    if !frames.is_finite() {
        return base;
    }
    base.max(frames.ceil().min(MAX_AHEAD as f64) as i64)
}

/// The share of a recent window the decoders spent decoding ([`DecoderPace::update`]).
#[derive(Default)]
struct DecoderPace {
    /// Start of the window: when, and the decode counters then (samples, ns).
    since: Option<(Instant, (u64, u64))>,
    /// The last window's result and when it ended.
    last: Option<(Instant, f64)>,
}

impl DecoderPace {
    /// Shortest window measured.
    const WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
    /// A result older than this says nothing about the playback now (another clip, idle time).
    const FRESH: std::time::Duration = std::time::Duration::from_secs(1);
    /// Fewest samples a window needs for a result.
    const MIN_SAMPLES: u64 = 8;

    /// Advance the window with the counters `now` (samples decoded, ns spent decoding:
    /// [`filmcraft_engine::perf::decoder_time`]); the share of the window the decoders spent
    /// decoding, if fresh (above 1 when several decode at once).
    /// A window longer than [`Self::FRESH`] spans a pause (nothing updated it): it starts over
    /// without a result, so samples decoded before the pause do not pass for the pace now.
    fn update(&mut self, at: Instant, now: (u64, u64)) -> Option<f64> {
        match self.since {
            Some((t0, _)) if at.duration_since(t0) > Self::FRESH => self.since = Some((at, now)),
            Some((t0, s0)) if at.duration_since(t0) >= Self::WINDOW => {
                let (samples, ns) = (now.0.saturating_sub(s0.0), now.1.saturating_sub(s0.1));
                if samples >= Self::MIN_SAMPLES {
                    self.last = Some((at, ns as f64 / 1e9 / at.duration_since(t0).as_secs_f64()));
                }
                self.since = Some((at, now));
            }
            Some(_) => {}
            None => self.since = Some((at, now)),
        }
        self.last.filter(|(t, _)| at.duration_since(*t) <= Self::FRESH).map(|(_, c)| c)
    }
}

/// The most frames [`FrameServer::plan_lookback`] reaches back: a second of frames up to 1000 fps
/// (960 fps footage on its own timeline: at 240 a decoder a quarter of a second behind left the
/// monitor nothing to show, and the picture froze until the next keyframe). The monitors probe
/// each frame in that range, so a hostile frame rate (zero frame duration: infinite fps) must not
/// turn it into an endless loop.
pub const MAX_LOOKBACK: i64 = 1000;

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

/// How far behind the playhead a *playing* monitor shows a picture, in frames: a second at `fps`
/// (at most [`MAX_LOOKBACK`]). Not the measured latency ([`lookback_frames`]): at the start of
/// playback there are hardly any measurements, and a source that falls behind (a decoder warming
/// up, a stretch it cannot decode in real time) outran the few frames the estimate gave, so every
/// picture it finished was too old to show and the picture froze until the next keyframe. With a
/// second the picture keeps moving a little behind the playhead instead; a source that keeps up
/// is not affected (the exact frame is ready).
pub fn playback_lookback(fps: f64) -> i64 {
    let fps = if fps.is_finite() { fps.clamp(2.0, MAX_LOOKBACK as f64) } else { MAX_LOOKBACK as f64 };
    fps.ceil() as i64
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
    /// Let pending tile decodes wait for a stable view. Already-running work
    /// can complete, so moving back and forth cannot repeatedly restart it.
    pub(crate) fn defer_thumbnails(&self) {
        *self.shared.thumbnail_resume.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now() + Duration::from_millis(180));
    }

    pub(crate) fn thumbnail_wait(&self) -> Option<Duration> {
        thumbnail_wait(&self.shared)
    }

    /// Settings â–¸ Memory â–¸ frame cache budget (bytes); evicts down to it right away.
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
            pace: Mutex::new(DecoderPace::default()),
            workers: workers.max(1),
            stats: Mutex::new(FrameStats::default()),
            raw16: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            taken: AtomicUsize::new(0),
            #[cfg(not(target_arch = "wasm32"))]
            thumbnail_busy: AtomicBool::new(false),
            thumbnail_resume: Mutex::new(None),
        });
        let repaint: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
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
            *g = Some(ctx.clone());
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

    /// Queue a job unless it is cached, queued or in flight. A frame on screen (`prio` 0) that
    /// is cached or already coming still replaces its view's older request: waiting jobs of the
    /// view are dropped and running ones for other frames are cancelled, so the newest position
    /// wins (a shared job, asked for by two views, is left alone).
    ///
    /// A frame on screen (`prio` 0) allows the decoder to skip disposable
    /// pictures on the way from a keyframe, keeping more while scrubbing back.
    pub fn request(&self, key: FrameKey, time: Tick, scale: f32, project: &Arc<Project>, prio: u32) {
        self.request_job(FrameRequest {
            key,
            time,
            scale,
            project,
            priority: prio,
            prefetch: false,
            scrub: prio == 0,
            catch_up: None,
            previous: None,
            view: 0,
            shown: prio == 0,
        });
    }

    /// [`FrameServer::request`] for a picture shown next to the frame on screen at a lower `prio`
    /// (the Program Monitor's comparison reference, the Reference monitor): the cache keeps it
    /// like the frame on screen. It is independent of foreground replacement,
    /// even when the primary monitor re-requests a cached frame.
    pub fn request_shown(&self, key: FrameKey, time: Tick, scale: f32, project: &Arc<Project>, prio: u32) {
        self.request_job(FrameRequest {
            key,
            time,
            scale,
            project,
            priority: prio,
            prefetch: false,
            scrub: false,
            catch_up: None,
            previous: None,
            view: SHARED_VIEW,
            shown: true,
        });
    }

    /// [`FrameServer::request`] at `prio` 0 for one of several pictures of the same target and
    /// size shown at once: `view` names the picture (0 is [`FrameServer::request`]'s). A frame
    /// on screen replaces only the one asked for before in its own view, so the Trim Monitor's
    /// outgoing and incoming pictures at a cut inside one take, and the Slip Monitor's In and Out
    /// frames (one item, one size), don't cancel each other's decode on every refresh while each
    /// still drops the positions a trim or a slip drag has left behind.
    pub fn request_in_view(&self, key: FrameKey, time: Tick, scale: f32, project: &Arc<Project>, view: u32) {
        let view = view.min(SHARED_VIEW - 1);
        self.request_job(FrameRequest {
            key,
            time,
            scale,
            project,
            priority: 0,
            prefetch: false,
            scrub: true,
            catch_up: None,
            previous: None,
            view,
            shown: true,
        });
    }

    fn request_job(&self, request: FrameRequest<'_>) {
        let FrameRequest { key, time, scale, project, priority: prio, prefetch, scrub, mut catch_up, previous, view, shown } = request;
        let hit = || self.shared.stats.lock().unwrap_or_else(PoisonError::into_inner).request_hits += 1;
        let cached = {
            let mut c = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
            c.drop_stopped(Instant::now());
            if scrub {
                catch_up = Some(Tick::from_seconds_f64(SCRUB_KEEP_S));
            }
            if shown && !prefetch {
                c.show(key);
            }
            c.map.contains_key(&key)
        };
        let cached = cached || self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner).map.contains_key(&key);
        if cached && !scrub {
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
        // Queue before in-flight, as in the workers. Even a cache hit on a
        // reverse scrub must supersede the seek we just moved away from.
        let mut q = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let mut running = self.shared.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
        let running_hit = running.iter_mut().find(|(k, c, ..)| *k == key && !c.load(Ordering::Relaxed));
        let in_progress = running_hit.is_some();
        if let Some((_, _, running_prefetch, v)) = running_hit {
            // A prefetch asked for by a monitor is now a foreground frame.
            *running_prefetch &= prefetch;
            share(v);
            if !scrub {
                hit();
                return;
            }
        }
        if prio == 0 && !prefetch && (scrub || !q.iter().any(|j| j.key == key)) {
            // A new frame on screen for this view replaces the one asked for before: scrubbing
            // asks for one per refresh, and without this the oldest position would decode
            // first (or keep a decoder busy seeking to it) while the newest waits.
            //
            // A job already running for the same frame at an older revision (a value being
            // dragged asks for a new revision per refresh) is left to finish: it needs the same
            // source frames, so it holds no decoder back, and when frames take longer than a
            // refresh, cancelling each one for the next would show nothing until the mouse rests.
            let waiting = q.len();
            q.retain(|j| !(j.key != key && j.prio == 0 && !j.prefetch && same_view((&key, view), (&j.key, j.view))));
            self.shared.stats.lock().unwrap_or_else(PoisonError::into_inner).replaced += waiting.saturating_sub(q.len()) as u64;
            for (k, c, prefetch, v) in running.iter() {
                if !prefetch && same_view((&key, view), (k, *v)) && k.frame != key.frame {
                    c.store(true, Ordering::Relaxed);
                }
            }
        }
        if cached || in_progress {
            hit();
            return;
        }
        drop(running);
        if let Some(j) = q.iter_mut().find(|j| j.key == key) {
            share(&mut j.view);
            let was_background = is_background(j);
            j.prio = j.prio.min(prio);
            if was_background && !is_background(j) {
                // A monitor can promote a queued thumbnail while other workers sleep.
                self.shared.cv.notify_one();
            }
            j.prefetch &= prefetch;
            // the playhead only moves on: the newest (smallest) margin
            j.catch_up = match (j.catch_up, catch_up) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            // pictures are only kept back when every request for the frame agrees they are not
            // shown: the nearer previous frame of the two, none when one is not playback
            j.previous = j.previous.zip(previous).map(|(a, b)| a.max(b));
            drop(q);
            hit();
            return;
        }
        self.shared.stats.lock().unwrap_or_else(PoisonError::into_inner).request_misses += 1;
        q.push_back(Job {
            key,
            queued: Instant::now(),
            cancel: Default::default(),
            prefetch,
            catch_up,
            time,
            previous,
            scale,
            project: project.clone(),
            prio,
            view,
        });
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
        // the frame shown right before frame `f` while playing forward: the plan's spacing back
        // (the source pictures in between are not shown; reverse play decodes forward to each frame
        // anyway, so it says nothing)
        let previous = |f: i64| (dir > 0).then(|| f - stride * step).filter(|p| *p >= 0).map(|p| rate.tick_of(p));
        // How far behind the playhead a picture is still worth showing: the monitor's look-back. A
        // decoder that falls behind (a stream it cannot decode in real time, or the first moments of
        // playback) reads back and finishes the pictures within it, so the monitor keeps moving a
        // little behind the playhead instead of freezing on the last picture until the decoder is
        // ahead again. Older pictures are late: they are decoded but not read back.
        let look = playback_lookback(rate.as_f64());
        let grace = rate.tick_of(look.max(0)) - rate.tick_of(0);
        if lead <= 1 {
            // the frame due now; once the clock runs, the frames before the look-back are late
            self.request_job(FrameRequest {
                key,
                time: rate.tick_of(key.frame),
                scale,
                project,
                priority: 0,
                prefetch: false,
                scrub: false,
                catch_up: (!preroll && dir > 0).then_some(grace),
                previous: previous(key.frame),
                view: 0,
                shown: true,
            });
        }
        // During preroll the clock has not started: only the frames that gate start, not a
        // prefetch run that walks the rest of a LongGOP and evicts the playhead pictures.
        // the frames the monitor shows per second: below 1x that is fewer than the frame rate
        let shown_fps = rate.as_f64() * speed.abs() / step as f64;
        let estimate = self.source_estimate_now(key.target);
        let busy = self.shared.pace.lock().unwrap_or_else(PoisonError::into_inner).update(Instant::now(), filmcraft_engine::perf::decoder_time());
        let source_bound = !preroll && source_bound(estimate.map_or(0.0, |(cost, _)| cost), busy, shown_fps);
        let buffer = self.start_frames(&key, shown_fps);
        let ahead = if preroll {
            (buffer - 1).max(0)
        } else if source_bound {
            SOURCE_BOUND_AHEAD
        } else {
            playback_ahead(speed, shown_fps, estimate.map(|(_, latency)| latency))
        };
        if matches!(key.target, Target::SequencePlan(..)) {
            self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner).want(usize::try_from(ahead.saturating_add(buffer.saturating_mul(2))).unwrap_or(0));
        }
        let furthest = self.request_ahead(Ahead {
            key,
            rate,
            scale,
            project,
            spacing: (lead, stride, step, dir),
            grace: (!preroll && dir > 0).then_some(grace),
            ahead,
            // preroll asks only for the frames it waits for; once the clock runs, the scan goes past
            // ready frames to keep the decoder busy
            scan: if preroll { ahead } else { ahead.saturating_add(buffer) },
        });
        let (target, rev, cur) = (key.target, key.revision, key.frame);
        // the jobs kept reach as far as the frames asked for
        let span = playback_span(lead, ahead, stride, step, source_bound).max(furthest.saturating_add(1));
        // A running job whose frame the playhead passed finishes while within the look-back (its
        // picture is the newest the monitor can show), unless rendering is what cannot keep up
        // (CPU effects: finishing it would delay the frames to come).
        let late_ok = source_bound || (!preroll && (lead, stride) == (1, 1));
        let behind = if late_ok { look } else { 0 };
        // Frames rendered ahead stay cached until the playhead reaches them, even past the budget
        // (a frame larger than it, #5670): with `lead` > 1 none of them was asked for as shown.
        // Preroll keeps exactly the frames `preroll_ready` waits for, or it could never be ready.
        let waiting = preroll.then_some((preroll_step(speed), buffer));
        self.shared.done.lock().unwrap_or_else(PoisonError::into_inner).play(key, dir, span, waiting);
        let wanted = |k: &FrameKey, behind| keeps_playback_job(k.frame - cur, dir, span, behind);
        // Queued jobs of an older revision are dropped, but one already rendering a frame still
        // ahead is left to finish (#1673): a value dragged during playback asks for a new
        // revision on every pass, and cancelling those jobs each time left nothing ever ready.
        // A resolution or draft change invalidates the old prefetch run. A frame a
        // foreground view has claimed is no longer speculative and may still be needed.
        let compatible = |k: &FrameKey, prefetch: bool| !prefetch || (k.size == key.size && k.draft == key.draft);
        self.retain_requests(
            |k, prefetch| k.target != target || (compatible(k, prefetch) && k.revision == rev && wanted(k, 0)),
            |k, prefetch| {
                k.target != target
                    || (compatible(k, prefetch) && k.revision.saturating_add(PLAYING_REVISION_LAG) >= rev && k.revision <= rev && wanted(k, behind))
            },
        );
    }

    /// Ask for the frames playback wants ahead of `a.key`, `a.ahead` of them, skipping the ones
    /// already ready (the start buffer, frames decoded ahead): the decoder is asked for the next
    /// ones it has not made, so it works from the first moment of playback instead of idling
    /// until the playhead nears the end of what is ready (and then starting with its GPU clocked
    /// down). The scan reaches at most `a.scan` frames: at 30 fps the frames ahead are always ready,
    /// and an unbounded one ran seconds ahead of the playhead. Returns how far ahead (in frames) the
    /// furthest frame asked for is.
    fn request_ahead(&self, a: Ahead<'_>) -> i64 {
        let (lead, stride, step, dir) = a.spacing;
        let (mut asked, mut furthest, mut i) = (0i64, 0i64, 0i64);
        while asked < a.ahead && i < a.scan {
            let off = lead + i * stride;
            let f = a.key.frame + off * dir * step;
            if f < 0 {
                break;
            }
            let k = FrameKey { frame: f, ..a.key };
            if !self.is_ready(&k) {
                // forward play: frames before the playhead's look-back are late (reverse play skips
                // nothing), and the frame shown before `f` is the plan's spacing back
                let late = a.grace.map(|g| a.rate.tick_of(f) - a.rate.tick_of(a.key.frame) + g);
                let previous = (dir > 0).then(|| f - stride * step).filter(|p| *p >= 0).map(|p| a.rate.tick_of(p));
                self.request_job(FrameRequest {
                    key: k,
                    time: a.rate.tick_of(f),
                    scale: a.scale,
                    project: a.project,
                    priority: i as u32 + 1,
                    prefetch: true,
                    scrub: false,
                    catch_up: late,
                    previous,
                    view: 0,
                    shown: false,
                });
                asked += 1;
                furthest = off * step;
            }
            i += 1;
        }
        furthest
    }

    /// The start buffer for frames like `key` at `fps` shown frames a second
    /// ([`start_frames_within`] its cache), sized by `key`'s own frame once that is cached;
    /// [`PREROLL_FRAMES`] until then. [`Self::preroll_ready`], [`Self::prefetch_paused`] and
    /// preroll's requests all use it, so the frames prefetched are the frames waited for.
    fn start_frames(&self, key: &FrameKey, fps: f64) -> i64 {
        self.cached_bytes(key).map_or(PREROLL_FRAMES, |(bytes, budget)| start_frames_within(fps, bytes, budget))
    }

    /// The bytes `key`'s cached frame takes, and the budget of the cache it is in; `None` while it
    /// is not cached.
    fn cached_bytes(&self, key: &FrameKey) -> Option<(usize, usize)> {
        match key.target {
            Target::SequencePlan(..) => self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner).map.get(key).map(|(_, _, b)| (*b, PlanCache::BUDGET)),
            _ => {
                let c = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
                // the image cache evicts down to 80 % of its budget once over it
                c.map.get(key).map(|(v, _)| (v.px.len(), c.budget / 10 * 8))
            }
        }
    }

    /// How many of playback's first frames (`key`, at `fps`) a paused monitor showing `shown`
    /// decodes ahead: [`start_buffer_frames`], at most what half the cache holds and possibly
    /// none. Its frames are not protected from eviction, so a count that does not fit would be
    /// evicted as it is decoded and asked for again on every refresh. Until `key`'s frame is
    /// cached, its size is estimated from `shown`'s: a CPU image is rendered at the output size,
    /// so it scales with the resolution; a GPU plan scales only its output-sized parts
    /// ([`GpuPlan::bytes_at`]): it keeps its sources' pictures at their decoded size whatever
    /// the resolution (only draft playback shrinks them, and the paused plan is not a draft).
    fn paused_prefetch_frames(&self, shown: &FrameKey, key: &FrameKey, fps: f64) -> i64 {
        let ratio = f64::from(key.size) / f64::from(shown.size.max(1));
        let area = ratio * ratio;
        let sized = self.cached_bytes(key).or_else(|| match key.target {
            Target::SequencePlan(..) => {
                let g = self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner);
                g.map.get(shown).map(|(p, _, _)| (p.bytes_at(area), PlanCache::BUDGET))
            }
            _ => {
                let (bytes, budget) = self.cached_bytes(shown)?;
                Some(((bytes as f64 * area).ceil() as usize, budget))
            }
        });
        let Some((bytes, budget)) = sized else { return 0 };
        start_buffer_frames(fps).min(i64::try_from(budget / 2 / bytes.max(1)).unwrap_or(i64::MAX))
    }

    /// Whether playback can start at `key` (a sequence at `rate`): the next
    /// [`Self::start_frames`] frames (up to `last`) are ready. The count comes from `key`'s own
    /// frame and the frames are checked in one look at its cache: read apart, a worker caching
    /// `key` in between made six frames (the count while it is not cached) pass for the buffer.
    pub fn preroll_ready(&self, key: FrameKey, rate: filmcraft_time::FrameRate, speed: f64, last: i64) -> bool {
        let step = preroll_step(speed);
        let fps = rate.as_f64() * speed.abs() / step.abs() as f64;
        let ready = |bytes: Option<usize>, budget: usize, has: &dyn Fn(&FrameKey) -> bool| {
            // not cached yet: the buffer's size is not known, so it is not ready either
            let Some(bytes) = bytes else { return false };
            preroll_frames(key.frame, step, start_frames_within(fps, bytes, budget))
                .filter(|f| *f >= 0 && *f <= last)
                .all(|f| has(&FrameKey { frame: f, ..key }))
        };
        match key.target {
            Target::SequencePlan(..) => {
                let g = self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner);
                ready(g.map.get(&key).map(|(_, _, b)| *b), PlanCache::BUDGET, &|k| g.map.contains_key(k))
            }
            _ => {
                let c = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
                // the image cache evicts down to 80 % of its budget once over it
                ready(c.map.get(&key).map(|(v, _)| v.px.len()), c.budget / 10 * 8, &|k| c.map.contains_key(k))
            }
        }
    }

    /// While paused on `shown` (a sequence at `rate`), once its frame is ready: decode the first
    /// [`Self::paused_prefetch_frames`] frames playback will ask for (`key`: the same frame at the
    /// playback resolution, `scale`) at low priority, so Play starts on decoded frames (and the GPU
    /// has clocked up) instead of on a decoder starting cold. Queued frames of this view outside
    /// that range (the playhead moved) are dropped. Nothing at ordinary frame rates, whose start
    /// buffer is [`PREROLL_FRAMES`].
    pub fn prefetch_paused(&self, shown: FrameKey, key: FrameKey, rate: filmcraft_time::FrameRate, scale: f32, project: &Arc<Project>) {
        if start_buffer_frames(rate.as_f64()) <= PREROLL_FRAMES || !self.is_ready(&shown) {
            return;
        }
        let n = self.paused_prefetch_frames(&shown, &key, rate.as_f64());
        if matches!(key.target, Target::SequencePlan(..)) {
            // only GPU plans count against the plan cache: a CPU monitor's prefetch must not
            // lower what a playing GPU monitor keeps
            self.shared.plans.lock().unwrap_or_else(PoisonError::into_inner).want(usize::try_from(n.saturating_mul(2)).unwrap_or(0));
        }
        for i in 0..n {
            let frame = key.frame.saturating_add(i);
            self.request_job(FrameRequest {
                key: FrameKey { frame, ..key },
                time: rate.tick_of(frame),
                scale,
                project,
                priority: PAUSED_PREFETCH_PRIORITY.saturating_add(i as u32),
                prefetch: true,
                scrub: false,
                catch_up: None,
                previous: None,
                view: 0,
                shown: false,
            });
        }
        self.drop_paused_prefetch(key, n);
    }

    /// Drop the queued jobs of [`Self::prefetch_paused`] for `key`'s target other than the `n`
    /// frames from `key`, at its resolution, revision and draft setting: the playhead moved,
    /// Playback Resolution or draft decoding changed, or the project did. Only its own jobs: one
    /// another request shares (a monitor's frame, a comparison view's reference) took that
    /// request's priority and is not prefetch any more.
    fn drop_paused_prefetch(&self, key: FrameKey, n: i64) {
        let keep = key.frame..key.frame.saturating_add(n);
        let current = |k: &FrameKey| k.size == key.size && k.revision == key.revision && k.draft == key.draft && keep.contains(&k.frame);
        self.shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|j| !(j.prefetch && j.prio >= PAUSED_PREFETCH_PRIORITY && j.key.target == key.target) || current(&j.key));
    }

    /// The estimate playback paces on, from the recent frame jobs' source phase (ms, oldest
    /// first): `(cost, latency)`, both in seconds.
    ///
    /// `cost` is the decoder's own time for one picture, taken as a low quantile: the job that
    /// waited least for its turn is the one not queued behind others, so waiting does not feed back
    /// into the plan (a deep queue would otherwise keep raising the estimate). `latency` is the
    /// median, which *is* what a picture waits when the source is behind â€” what the monitor's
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
        // `.get` per AGENTS Â§0.4: a quantile of a sorted non-empty vector, never an index panic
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

    /// How far behind the playhead a plan may be and still be worth showing, in frames: the measured
    /// latency of a picture, bounded to a second of frames.
    ///
    /// A second is deliberate: seeking in a long-GOP stream decodes from the previous keyframe
    /// (0.96 s in the reporter's clip), so showing that keyframe while the exact frame decodes is
    /// what makes a scrub feel immediate â€” while anything older is a different shot. It also covers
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
        self.retain_requests(|k, _| keep_queued(k), |k, _| keep_running(k));
    }

    fn retain_requests(&self, keep_queued: impl Fn(&FrameKey, bool) -> bool, keep_running: impl Fn(&FrameKey, bool) -> bool) {
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).retain(|j| keep_queued(&j.key, j.prefetch));
        for (k, c, prefetch, _) in self.shared.in_flight.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            if !keep_running(k, *prefetch) {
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

    /// On the web only the UI pass drains the queue. Sleep until the thumbnail
    /// deadline if every queued job is deferred, but keep polling loading media.
    pub(crate) fn pump_delay(&self) -> Option<Duration> {
        let q = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if q.is_empty() {
            return None;
        }
        if q.iter().all(is_background)
            && let Some(delay) = self.thumbnail_wait()
        {
            return Some(delay);
        }
        Some(Duration::from_millis(16))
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
                let Some(job) = take_ready_job(&mut q, None, self.thumbnail_wait().is_some()) else { break };
                job
            };
            claim_job(&self.shared, &job);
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
    }
}

/// Counts shown and dropped frames while playing.
///
/// A frame of the timeline is *shown* when its exact picture was on screen at some refresh while
/// it was the frame due, and *dropped* otherwise â€” including frames the playhead skipped because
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
    adaptive_reduced: bool,
}

impl PlaybackMeter {
    /// Hold a step down for this run. Frames shown at the cheaper scale
    /// should not trigger another expensive refill at full resolution.
    pub(crate) fn adaptive_pressure(&mut self) -> bool {
        let (shown, dropped) = self.counts();
        self.adaptive_reduced |= dropped >= 3 && dropped > shown / 4;
        self.adaptive_reduced
    }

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

fn thumbnail_wait(sh: &Shared) -> Option<Duration> {
    let deadline = *sh.thumbnail_resume.lock().unwrap_or_else(PoisonError::into_inner);
    deadline?.checked_duration_since(Instant::now()).filter(|wait| !wait.is_zero())
}

/// All removals take place under the queue lock. Filter before choosing the
/// highest priority job so an occupied thumbnail slot never hides playback.
fn take_ready_job(queue: &mut VecDeque<Job>, busy: Option<&AtomicBool>, defer: bool) -> Option<Job> {
    let occupied = defer || busy.is_some_and(|slot| slot.load(Ordering::Acquire));
    let (index, _) = queue.iter().enumerate().filter(|(_, job)| !occupied || !is_background(job)).min_by_key(|(index, job)| (job.prio, *index))?;
    let job = queue.remove(index)?;
    if let Some(busy) = busy
        && is_background(&job)
    {
        busy.store(true, Ordering::Release);
    }
    Some(job)
}

#[cfg(not(target_arch = "wasm32"))]
fn worker(sh: Arc<Shared>, pool: Arc<MediaPool>, services: Arc<dyn Services>, previews: Arc<PreviewStore>, repaint: Arc<Mutex<Option<egui::Context>>>) {
    loop {
        let job = {
            let mut q = sh.queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if sh.stop.load(Ordering::Relaxed) {
                    return;
                }
                let wait = if q.is_empty() { None } else { thumbnail_wait(&sh) };
                if let Some(job) = take_ready_job(&mut q, Some(&sh.thumbnail_busy), wait.is_some()) {
                    claim_job(&sh, &job);
                    sh.taken.fetch_add(1, Ordering::AcqRel);
                    break job;
                }
                q = if let Some(delay) = wait {
                    sh.cv.wait_timeout(q, delay).unwrap_or_else(PoisonError::into_inner).0
                } else {
                    sh.cv.wait(q).unwrap_or_else(PoisonError::into_inner)
                };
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
        if is_background(&job) {
            // The completing worker rechecks the queue on the next iteration,
            // including on failure or cancellation.
            sh.thumbnail_busy.store(false, Ordering::Release);
        }
        sh.taken.fetch_sub(1, Ordering::AcqRel);
        let ctx = repaint.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(ctx) = ctx {
            if job.prio >= 50 {
                ctx.request_repaint_after(craft_preview_policy::BACKGROUND_REPAINT);
            } else {
                ctx.request_repaint();
            }
        }
    }
}

/// Native workers publish the job while still holding the queue lock.
/// Otherwise a seek can miss it between dequeue and registration.
fn claim_job(sh: &Shared, job: &Job) {
    let mut in_flight = sh.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
    if sh.stop.load(Ordering::Relaxed) {
        job.cancel.store(true, Ordering::Relaxed);
    }
    in_flight.push((job.key, job.cancel.clone(), job.prefetch, job.view));
}

/// Run one job and cache its result. Returns false when the job's media was still loading (an
/// asynchronous web read): nothing was cached and the job should be retried.
fn run_job(sh: &Shared, job: &Job, pool: &Arc<MediaPool>, services: &Arc<dyn Services>, previews: &PreviewStore) -> bool {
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
    let preview = filmcraft_media::cancel::with_cancel(&job.cancel, || {
        filmcraft_media::cancel::with_playback_previous(job.previous.map(|p| (job.time, p)), || {
            filmcraft_media::cancel::with_catch_up(job.catch_up, || {
                filmcraft_media::cancel::with_draft(job.key.draft, || {
                    filmcraft_media::cancel::with_background(is_background(job), || {
                        if job.cancel.load(Ordering::Relaxed) {
                            return false;
                        }
                        if let Target::SequencePlan(seq, caps) = job.key.target {
                            let (plan, pv) = plan_job(job, seq, caps, pool, services, previews);
                            loading = filmcraft_media::pending::take();
                            if !job.cancel.load(Ordering::Relaxed) && !loading {
                                // Convert texels for upload here, not on the UI thread when the frame is shown.
                                let prepared = filmcraft_gpu::prepare_with(&plan, sh.raw16.load(Ordering::Relaxed));
                                if !job.cancel.load(Ordering::Relaxed) {
                                    sh.plans.lock().unwrap_or_else(PoisonError::into_inner).insert(job.key, GpuPlan { plan, prepared });
                                }
                            }
                            pv
                        } else {
                            let result = render_job(job, pool, services, previews);
                            loading = filmcraft_media::pending::take();
                            let Some((img, pv)) = result else { return false };
                            if !job.cancel.load(Ordering::Relaxed) && !loading {
                                sh.done.lock().unwrap_or_else(PoisonError::into_inner).insert(job.key, Arc::new(img));
                            }
                            pv
                        }
                    })
                })
            })
        })
    });
    let cancelled = job.cancel.load(Ordering::Relaxed);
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
fn render_job(job: &Job, pool: &Arc<MediaPool>, services: &Arc<dyn Services>, previews: &PreviewStore) -> Option<(Rgba, bool)> {
    if let Target::Sequence(seq) | Target::SequencePlan(seq, _) = job.key.target
        && let Some(f) = preview_frame(job, seq, pool, previews)
        && let Some(q) = job.project.sequence(seq)
    {
        let (w, h) = filmcraft_render::output_size(q, job.scale);
        if job.cancel.load(Ordering::Relaxed) {
            return None;
        }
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
        return (!job.cancel.load(Ordering::Relaxed)).then(|| (Rgba { w: img.w, h: img.h, px: img.over_black_with_alpha_rgba8() }, true));
    }
    let provider = provider(job, pool, services);
    let opts = filmcraft_render::RenderOptions { scale: job.scale, captions: true, ..Default::default() };
    let img = match job.key.target {
        Target::Sequence(seq) | Target::SequencePlan(seq, _) | Target::SequenceLive(seq) => {
            let (w, h, px) = filmcraft_render::try_monitor_rgba8(&job.project, seq, job.time, opts, &provider)?;
            return Some((Rgba { w, h, px }, false));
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
    if job.cancel.load(Ordering::Relaxed) {
        return None;
    }
    let rgba = match img {
        Some(img) => Rgba { w: img.w, h: img.h, px: img.over_black_with_alpha_rgba8() },
        None => Rgba { w: 1, h: 1, px: vec![0, 0, 0, 255] },
    };
    Some((rgba, false))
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

        // Settings â–¸ Memory at its smallest, and frames as large as a paused Full frame of an 8K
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
    fn primary_cache_hit_does_not_cancel_comparison_reference() {
        use super::{FrameServer, Rgba};
        use filmcraft_time::Tick;
        use std::sync::{Arc, atomic::Ordering};
        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        let key = |frame| FrameKey { target: Target::Item(ItemId(1)), frame, size: 1000, revision: 0, draft: false };
        fs.request_shown(key(10), Tick::ZERO, 1.0, &s.project, 1);
        let reference = fs.shared.queue.lock().unwrap().pop_front().unwrap();
        super::claim_job(&fs.shared, &reference);
        fs.shared.done.lock().unwrap().insert(key(30), Arc::new(Rgba { w: 1, h: 1, px: vec![0; 4] }));
        fs.request(key(30), Tick::ZERO, 1.0, &s.project, 0);
        assert!(!reference.cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn web_pump_waits_for_deferred_thumbnails_but_serves_foreground_jobs() {
        use super::{FrameServer, take_ready_job};
        use filmcraft_time::Tick;
        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        let key = |frame| FrameKey { target: Target::Item(ItemId(1)), frame, size: 1000, revision: 0, draft: false };
        assert!(fs.pump_delay().is_none());
        fs.request(key(1), Tick::ZERO, 1.0, &s.project, 50);
        fs.defer_thumbnails();
        assert!(fs.pump_delay().is_some());
        let next = |defer| take_ready_job(&mut fs.shared.queue.lock().unwrap(), None, defer).map(|job| job.key);
        assert!(next(true).is_none());
        fs.request(key(2), Tick::ZERO, 1.0, &s.project, 0);
        assert_eq!(next(true), Some(key(2)));
        assert_eq!(next(false), Some(key(1)));
        assert!(fs.pump_delay().is_none());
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
            assert!(
                fs.preroll_ready(key(100), FrameRate::FPS_24, speed, 1000),
                "at {speed}x, preroll's frames were evicted as they were cached, so playback never became ready"
            );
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
    fn a_scrub_back_to_a_cached_picture_supersedes_running_and_queued_seeks() {
        use super::{FrameServer, Rgba};
        use filmcraft_time::Tick;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        let key = |frame| FrameKey { target: Target::Sequence(ItemId(1)), frame, size: 1000, revision: 1, draft: false };
        let request = |frame| fs.request(key(frame), Tick(frame), 1.0, &s.project, 0);
        let ready = Arc::new(Rgba { w: 1, h: 1, px: vec![20, 10, 0, 255] });
        fs.shared.done.lock().unwrap().insert(key(20), ready.clone());
        request(30);
        let cancel = Arc::new(AtomicBool::new(false));
        fs.shared.in_flight.lock().unwrap().push((key(28), cancel.clone(), false, 0));
        request(20);
        assert!(cancel.load(Ordering::Relaxed));
        assert_eq!(fs.queue_len(), 0);
        assert_eq!(fs.stats().replaced, 1);
        assert!(Arc::ptr_eq(&fs.get(&key(20)).unwrap(), &ready));
        assert!(fs.get(&key(30)).is_none());
    }

    #[test]
    fn scrub_coalesces_to_the_exact_target_and_keeps_two_seconds_across_reversals() {
        use super::FrameServer;
        use filmcraft_time::{FrameRate, Tick};

        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        let rate = FrameRate::FPS_24;
        let key = |frame| FrameKey { target: Target::Sequence(ItemId(1)), frame, size: 1000, revision: 1, draft: false };
        for frame in [1, 100, 101, 100, 100, 5] {
            fs.request(key(frame), rate.tick_of(frame), 1.0, &s.project, 0);
            let queue = fs.shared.queue.lock().unwrap();
            assert_eq!(queue.len(), 1);
            let job = queue.front().unwrap();
            assert_eq!(job.key, key(frame));
            assert_eq!(job.time, rate.tick_of(frame));
            assert_eq!(job.catch_up, Some(Tick::from_seconds_f64(super::SCRUB_KEEP_S)));
        }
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
    fn adaptive_playback_keeps_the_lower_scale_until_the_next_start() {
        let mut meter = PlaybackMeter::default();
        meter.start(1.0);
        meter.refresh(0, true);
        meter.refresh(3, true);
        assert!(!meter.adaptive_pressure());
        meter.refresh(5, true);
        assert!(meter.adaptive_pressure());
        for frame in 6..32 {
            meter.refresh(frame, true);
        }
        assert!(meter.adaptive_pressure());
        meter.start(1.0);
        assert!(!meter.adaptive_pressure());
    }

    #[test]
    fn switching_preview_quality_replaces_prefetch_but_keeps_claimed_frames() {
        use super::FrameServer;
        use filmcraft_time::{FrameRate, Tick};
        use std::sync::atomic::Ordering;

        let s = filmcraft_engine::Session::default();
        let fs = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        let full = FrameKey { target: Target::Sequence(ItemId(1)), frame: 20, size: 1000, revision: 1, draft: false };
        let schedule = |key: FrameKey| fs.schedule_playback(key, FrameRate::FPS_24, key.size as f32 / 1000.0, &s.project, 1.0, true);
        schedule(full);
        let claimed = FrameKey { frame: 21, ..full };
        fs.request_in_view(claimed, Tick::ZERO, 1.0, &s.project, 2);
        let running = fs.shared.queue.lock().unwrap().pop_back().unwrap();
        assert!(running.prefetch);
        let cancel = running.cancel.clone();
        fs.shared.in_flight.lock().unwrap().push((running.key, running.cancel, running.prefetch, running.view));
        let half = FrameKey { size: 500, ..full };
        schedule(half);
        assert!(cancel.load(Ordering::Relaxed));
        assert!(fs.shared.queue.lock().unwrap().iter().all(|j| !j.prefetch || j.key.size == half.size));
        schedule(FrameKey { draft: true, ..half });
        let queue = fs.shared.queue.lock().unwrap();
        assert!(queue.iter().any(|j| j.key == claimed && !j.prefetch));
        assert!(queue.iter().any(|j| j.prefetch && j.key.draft));
        assert!(queue.iter().all(|j| !j.prefetch || j.key.draft));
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
    fn a_decoder_that_keeps_up_is_not_source_bound_however_long_a_job_waits() {
        use super::source_bound;
        // 960 fps: a job waits 4 ms for its picture (the decoder hands it out after the pictures
        // before it), but the decoders are busy 82 % of the time (0.85 ms a sample): they keep up
        assert!(!source_bound(0.004, Some(0.82), 960.0));
        // within 5 % of the limit (busy 96 % of the time) there is no margin left: source-bound
        assert!(source_bound(0.004, Some(0.96), 960.0));
        // no measured pace: the job cost decides, as before
        assert!(source_bound(0.004, None, 960.0));
        // a decoder busy all the time at an ordinary rate stays source-bound, a fast one never was
        assert!(source_bound(0.030, Some(1.0), 50.0));
        assert!(!source_bound(0.012, None, 50.0));
    }

    #[test]
    fn decoders_decoding_more_samples_than_frames_shown_do_not_pass_for_keeping_up() {
        use super::{DecoderPace, source_bound};
        use std::time::{Duration, Instant};
        // A 960 fps source on a 30 fps timeline: 32 samples decoded per frame shown, 2 ms each, so
        // 64 ms of decoding per 33 ms frame. Per sample that looks fast (2 ms x 30 fps), but the
        // decoders cannot keep up: the measure is how busy they are, whatever a frame needs.
        let t0 = Instant::now();
        let mut p = DecoderPace::default();
        p.update(t0, (0, 0));
        let (samples, ms) = (288u64, 576u64); // 0.3 s of 960 samples a second, 2 ms each
        let busy = p.update(t0 + Duration::from_millis(300), (samples, ms * 1_000_000)).expect("a measurement");
        assert!(busy > 1.0, "{busy}");
        assert!(source_bound(0.040, Some(busy), 30.0), "the job cost's verdict stands");
    }

    #[test]
    fn playback_asks_ahead_by_latency_at_high_frame_rates() {
        use super::{MAX_AHEAD, playback_ahead};
        // ordinary rates keep the fixed depth: nothing changes there
        assert_eq!(playback_ahead(1.0, 30.0, Some(0.010)), prefetch_depth(1.0));
        assert_eq!(playback_ahead(1.0, 60.0, None), prefetch_depth(1.0));
        // a high rate asks further ahead, and further still when a picture takes longer
        let at_960 = playback_ahead(1.0, 960.0, Some(0.010));
        assert!(at_960 > prefetch_depth(1.0));
        assert!(playback_ahead(1.0, 960.0, Some(0.020)) > at_960);
        // bounded, also for absurd rates and latencies
        for (fps, latency) in [(960.0, Some(5.0)), (f64::INFINITY, Some(0.01)), (1e9, None), (960.0, Some(f64::INFINITY))] {
            assert!((prefetch_depth(1.0)..=MAX_AHEAD).contains(&playback_ahead(1.0, fps, latency)), "{fps} {latency:?}");
        }
        // an unusable latency counts as none
        for latency in [f64::NAN, -1.0] {
            assert_eq!(playback_ahead(1.0, 960.0, Some(latency)), playback_ahead(1.0, 960.0, None));
        }
    }

    #[test]
    fn decoder_pace_is_measured_over_a_window_and_goes_stale() {
        use super::DecoderPace;
        use std::time::{Duration, Instant};
        let at = |decoded: u64, ms: u64| (decoded, ms * 1_000_000);
        let t0 = Instant::now();
        let mut p = DecoderPace::default();
        assert_eq!(p.update(t0, at(0, 0)), None);
        // too short a window: nothing yet
        assert_eq!(p.update(t0 + Duration::from_millis(100), at(100, 90)), None);
        // 270 ms of decoding (300 samples) in a 300 ms window: busy 90 % of the time
        let c = p.update(t0 + Duration::from_millis(300), at(300, 270)).expect("a measurement");
        assert!((c - 0.9).abs() < 1e-9, "{c}");
        // a window with too few samples keeps the last result while it is fresh
        assert_eq!(p.update(t0 + Duration::from_millis(600), at(302, 272)), Some(c));
        // and drops it once it is old
        assert_eq!(p.update(t0 + Duration::from_millis(1500), at(303, 273)), None);
    }

    #[test]
    fn a_paused_prefetch_drops_only_its_own_jobs() {
        use super::{FrameKey, FrameRequest, FrameServer, PAUSED_PREFETCH_PRIORITY};
        use std::sync::Arc;
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        // the worker stops before taking a job: it checks this under the queue lock, which every
        // request below takes after it is set, so the jobs stay queued
        server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let project = Arc::new(filmcraft_project::Project::new("Frames"));
        let target = Target::Sequence(ItemId(7));
        let ask = |frame: i64, priority: u32, prefetch: bool, view: u32| {
            server.request_job(FrameRequest {
                key: FrameKey { target, frame, size: 500, revision: 0, draft: false },
                time: filmcraft_time::Tick::ZERO,
                scale: 0.5,
                project: &project,
                priority,
                prefetch,
                scrub: false,
                catch_up: None,
                previous: None,
                view,
                shown: false,
            });
        };
        // the paused prefetch's frames from 400, then a comparison view's reference frame 100 of
        // the same sequence, and frame 410 asked for by both
        for f in 400..420 {
            ask(f, PAUSED_PREFETCH_PRIORITY + (f - 400) as u32, true, 0);
        }
        ask(100, 0, false, 1);
        ask(410, 0, false, 1);
        // the playhead moved to 500: the prefetch's frames before it go
        server.drop_paused_prefetch(FrameKey { target, frame: 500, size: 500, revision: 0, draft: false }, 20);
        let queued: Vec<i64> = server.shared.queue.lock().unwrap().iter().map(|j| j.key.frame).collect();
        assert!(queued.contains(&100), "another request's frame stays: {queued:?}");
        assert!(queued.contains(&410), "a frame another request shares stays: {queued:?}");
        assert_eq!(queued.len(), 2, "the prefetch's own frames go: {queued:?}");
    }

    #[test]
    fn the_start_buffer_fits_half_its_cache() {
        use super::{PREROLL_FRAMES, start_buffer_frames, start_frames_within};
        let budget = 768 << 20;
        // small frames: the whole start buffer
        assert_eq!(start_frames_within(960.0, 1 << 20, budget), start_buffer_frames(960.0));
        // 1080p RGBA: fewer frames, and those fit in half the cache
        let hd = 1920 * 1080 * 4;
        let n = start_frames_within(960.0, hd, budget);
        assert!(n < start_buffer_frames(960.0) && n as usize * hd <= budget / 2, "{n}");
        // larger frames never get more; frames too large for the buffer keep the preroll frames
        assert!(start_frames_within(960.0, hd * 2, budget) <= n);
        assert_eq!(start_frames_within(960.0, budget, budget), PREROLL_FRAMES);
        // ordinary rates are unchanged
        assert_eq!(start_frames_within(30.0, hd, budget), start_buffer_frames(30.0));
    }

    #[test]
    fn the_paused_prefetch_decodes_the_frames_preroll_waits_for_and_they_fit() {
        use super::{FrameKey, FrameServer, Rgba, start_buffer_frames, start_frames_within};
        use std::sync::Arc;
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        // the jobs stay queued (see a_paused_prefetch_drops_only_its_own_jobs)
        server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let budget = 16 << 20;
        server.set_cache_budget(budget);
        let project = Arc::new(filmcraft_project::Project::new("Frames"));
        let rate = filmcraft_time::FrameRate { num: 960, den: 1 };
        let target = Target::Sequence(ItemId(7));
        let shown = FrameKey { target, frame: 500, size: 250, revision: 0, draft: false };
        let key = FrameKey { size: 500, ..shown };
        let bytes = 256 << 10;
        let put = |k: FrameKey, len: usize| server.shared.done.lock().unwrap().insert(k, Arc::new(Rgba { w: 1, h: len / 4, px: vec![0; len] }));
        // paused: the monitor's frame and the playback-resolution frame at the playhead are cached
        put(shown, 4);
        put(key, bytes);
        server.prefetch_paused(shown, key, rate, 0.5, &project);
        let n = start_frames_within(960.0, bytes, budget / 10 * 8);
        assert!(n < start_buffer_frames(960.0), "this frame size limits the buffer: {n}");
        let mut queued: Vec<i64> = server.shared.queue.lock().unwrap().iter().map(|j| j.key.frame).collect();
        queued.sort_unstable();
        assert_eq!(queued, (501..500 + n).collect::<Vec<_>>(), "the prefetch asks for the start buffer that fits");
        assert!(!server.preroll_ready(key, rate, 1.0, i64::MAX));
        // once they are decoded, preroll has every frame it waits for: none was evicted
        for f in queued {
            put(FrameKey { frame: f, ..key }, bytes);
        }
        assert!(server.preroll_ready(key, rate, 1.0, i64::MAX), "playback starts on the prefetched frames");
    }

    #[test]
    fn a_paused_prefetch_asks_only_for_frames_its_cache_can_keep() {
        use super::{FrameKey, FrameServer, Rgba};
        use std::sync::Arc;
        let rate = filmcraft_time::FrameRate { num: 960, den: 1 };
        let target = Target::Sequence(ItemId(7));
        // paused at a quarter of the playback resolution: a playback frame is 16 times the shown one
        let shown = FrameKey { target, frame: 500, size: 250, revision: 0, draft: false };
        let key = FrameKey { size: 1000, ..shown };
        let queued = |shown_bytes: usize| {
            let s = filmcraft_engine::Session::default();
            let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
            server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            server.set_cache_budget(16 << 20);
            let project = Arc::new(filmcraft_project::Project::new("Frames"));
            server.shared.done.lock().unwrap().insert(shown, Arc::new(Rgba { w: 1, h: shown_bytes / 4, px: vec![0; shown_bytes] }));
            server.prefetch_paused(shown, key, rate, 1.0, &project);
            let n = server.shared.queue.lock().unwrap().len();
            drop(server);
            n
        };
        // 1 MiB shown, 16 MiB a playback frame: not one fits half the cache, so none is asked for
        // (it would be evicted as it is decoded, and asked for again on every refresh)
        assert_eq!(queued(1 << 20), 0);
        // 64 KiB shown, 1 MiB a playback frame: as many as half the cache (12.8 MiB of 16) holds
        let n = queued(64 << 10);
        assert!(n > 0 && n << 20 <= (16 << 20) / 10 * 8 / 2, "{n}");
    }

    #[test]
    fn a_gpu_plans_size_does_not_scale_with_the_output_resolution() {
        use super::{FrameKey, FrameServer, GpuPlan};
        use filmcraft_render::plan::{DeviceCaps, FramePlan, PlanLayer};
        use std::sync::Arc;
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let project = Arc::new(filmcraft_project::Project::new("Frames"));
        // paused at Quarter resolution, playback at Full: a plan keeps its source's full-size
        // picture either way (40 MiB here), only its layer's matrix scales
        let target = Target::SequencePlan(ItemId(7), DeviceCaps::NONE);
        let shown = FrameKey { target, frame: 500, size: 250, revision: 0, draft: false };
        let key = FrameKey { size: 1000, ..shown };
        let frame = Arc::new(filmcraft_frame::VideoFrame::rgba8(2560, 4096, vec![0; 2560 * 4096 * 4]));
        let layer = PlanLayer::new(frame, filmcraft_geom::Affine::IDENTITY, 1.0, filmcraft_render::Blend::Normal);
        let plan = GpuPlan { plan: FramePlan::Layers { width: 640, height: 1024, layers: vec![layer] }, prepared: Default::default() };
        server.shared.plans.lock().unwrap().insert(shown, plan);
        server.prefetch_paused(shown, key, filmcraft_time::FrameRate { num: 960, den: 1 }, 1.0, &project);
        // a dozen such plans fit half the plan cache; scaled by the resolution (16 times) none would
        let n = server.shared.queue.lock().unwrap().len();
        assert!(n > 0 && n * (40 << 20) <= super::PlanCache::BUDGET / 2, "{n}");
    }

    #[test]
    fn a_gpu_plans_output_sized_image_scales_with_the_output_resolution() {
        use super::{FrameKey, FrameServer, GpuPlan};
        use filmcraft_render::plan::{DeviceCaps, FramePlan};
        use std::sync::Arc;
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let project = Arc::new(filmcraft_project::Project::new("Frames"));
        // A wide-gamut sequence's plan is the CPU's finished image, rendered at the output size:
        // 40 MiB at Quarter is 640 MiB at Full, more than half the plan cache holds
        let target = Target::SequencePlan(ItemId(7), DeviceCaps::NONE);
        let shown = FrameKey { target, frame: 500, size: 250, revision: 0, draft: false };
        let key = FrameKey { size: 1000, ..shown };
        let (w, h) = (1024, 2560);
        let image = filmcraft_render::Image { w, h, px: vec![0.0; w * h * 4] };
        server.shared.plans.lock().unwrap().insert(shown, GpuPlan { plan: FramePlan::Image(image), prepared: Default::default() });
        server.prefetch_paused(shown, key, filmcraft_time::FrameRate { num: 960, den: 1 }, 1.0, &project);
        assert_eq!(server.shared.queue.lock().unwrap().len(), 0, "a plan that does not fit is not prefetched (it would evict itself)");
    }

    #[test]
    fn a_decoded_picture_the_size_of_the_output_does_not_scale_with_it() {
        use super::{FrameKey, FrameServer, GpuPlan, PlanCache, start_buffer_frames};
        use filmcraft_render::plan::{DeviceCaps, FramePlan, PlanLayer};
        use std::sync::Arc;
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let project = Arc::new(filmcraft_project::Project::new("Frames"));
        // an 8192x8192 sequence paused at Quarter (2048x2048) showing a decoded 2048x2048
        // picture: the same picture at Full playback, so its plan keeps its size
        let target = Target::SequencePlan(ItemId(7), DeviceCaps::NONE);
        let shown = FrameKey { target, frame: 500, size: 250, revision: 0, draft: false };
        let key = FrameKey { size: 1000, ..shown };
        let bytes = 2048 * 2048 * 4;
        let frame = Arc::new(filmcraft_frame::VideoFrame::rgba8(2048, 2048, vec![0; bytes]));
        let layer = PlanLayer::new(frame, filmcraft_geom::Affine::IDENTITY, 1.0, filmcraft_render::Blend::Normal);
        let plan = GpuPlan { plan: FramePlan::Layers { width: 2048, height: 2048, layers: vec![layer] }, prepared: Default::default() };
        server.shared.plans.lock().unwrap().insert(shown, plan);
        server.prefetch_paused(shown, key, filmcraft_time::FrameRate { num: 960, den: 1 }, 1.0, &project);
        let n = server.shared.queue.lock().unwrap().len() as i64;
        assert_eq!(n, start_buffer_frames(960.0).min((PlanCache::BUDGET / 2 / bytes) as i64), "sized as the plan is");
    }

    #[test]
    fn a_float_source_picture_is_not_estimated_below_its_size() {
        use super::{FrameKey, FrameServer, GpuPlan, PlanCache, start_buffer_frames};
        use filmcraft_render::plan::{DeviceCaps, FramePlan, PlanLayer};
        use std::sync::Arc;
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let project = Arc::new(filmcraft_project::Project::new("Frames"));
        // paused at Full, playback at Half: a float EXR still keeps its decoded size (64 MiB) at
        // any resolution, so the estimate must not shrink it to a quarter
        let target = Target::SequencePlan(ItemId(7), DeviceCaps::NONE);
        let shown = FrameKey { target, frame: 500, size: 1000, revision: 0, draft: false };
        let key = FrameKey { size: 500, ..shown };
        let (w, h) = (2048u32, 2048u32);
        let frame = Arc::new(filmcraft_frame::VideoFrame::rgba_f32(w, h, vec![0.0; (w * h * 4) as usize]));
        let bytes = frame.byte_size();
        let layer = PlanLayer::new(frame, filmcraft_geom::Affine::IDENTITY, 1.0, filmcraft_render::Blend::Normal);
        let plan = GpuPlan { plan: FramePlan::Layers { width: 4096, height: 4096, layers: vec![layer] }, prepared: Default::default() };
        server.shared.plans.lock().unwrap().insert(shown, plan);
        server.prefetch_paused(shown, key, filmcraft_time::FrameRate { num: 960, den: 1 }, 0.5, &project);
        let n = server.shared.queue.lock().unwrap().len() as i64;
        assert_eq!(n, start_buffer_frames(960.0).min((PlanCache::BUDGET / 2 / bytes) as i64), "no more frames than fit at the picture's own size");
    }

    #[test]
    fn preroll_asks_only_for_the_frames_it_waits_for() {
        use super::{FrameKey, FrameServer, Rgba, start_frames_within};
        use std::sync::Arc;
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let project = Arc::new(filmcraft_project::Project::new("Frames"));
        let rate = filmcraft_time::FrameRate { num: 960, den: 1 };
        let key = FrameKey { target: Target::Sequence(ItemId(7)), frame: 500, size: 500, revision: 0, draft: false };
        // the paused prefetch already decoded the start buffer
        let (bytes, budget) = (4, server.cache_usage().1);
        let n = start_frames_within(960.0, bytes, budget / 10 * 8);
        for f in 500..500 + n {
            server.shared.done.lock().unwrap().insert(FrameKey { frame: f, ..key }, Arc::new(Rgba { w: 1, h: 1, px: vec![0; bytes] }));
        }
        server.schedule_playback(key, rate, 0.5, &project, 1.0, true);
        let queued: Vec<i64> = server.shared.queue.lock().unwrap().iter().map(|j| j.key.frame).collect();
        assert!(queued.iter().all(|f| (500..500 + n).contains(f)), "preroll waits for frames 500..{}, asked for {queued:?}", 500 + n);
    }

    #[test]
    fn a_paused_prefetch_drops_its_jobs_for_another_resolution() {
        use super::{FrameKey, FrameServer, Rgba};
        use std::sync::Arc;
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let project = Arc::new(filmcraft_project::Project::new("Frames"));
        let rate = filmcraft_time::FrameRate { num: 960, den: 1 };
        let shown = FrameKey { target: Target::Sequence(ItemId(7)), frame: 500, size: 250, revision: 0, draft: false };
        server.shared.done.lock().unwrap().insert(shown, Arc::new(Rgba { w: 1, h: 1, px: vec![0; 4] }));
        // paused on the same frame: the prefetch at Half, then at Full after Playback Resolution
        // changed (the playhead did not move)
        let half = FrameKey { size: 500, ..shown };
        let full = FrameKey { size: 1000, ..shown };
        server.prefetch_paused(shown, half, rate, 0.5, &project);
        assert!(server.shared.queue.lock().unwrap().iter().any(|j| j.key.size == 500));
        server.prefetch_paused(shown, full, rate, 1.0, &project);
        let sizes: Vec<u32> = server.shared.queue.lock().unwrap().iter().map(|j| j.key.size).collect();
        assert!(!sizes.is_empty() && sizes.iter().all(|&s| s == 1000), "only the current resolution's jobs stay: {sizes:?}");
    }

    #[test]
    fn a_cpu_monitor_in_accuracy_mode_plays_without_draft_decoding() {
        use super::{draft_allowed, draft_playback};
        // the preference on, playing at Half: GPU and CPU Performance mode play with drafts
        assert!(draft_playback(true, 0.5, draft_allowed(true, true, true)));
        assert!(draft_playback(true, 0.5, draft_allowed(true, false, false)));
        // a CPU monitor in Accuracy mode does not, so its paused prefetch must not ask for drafts
        assert!(!draft_playback(true, 0.5, draft_allowed(true, false, true)));
        // and nothing does with the preference off
        assert!(!draft_allowed(false, true, false));
    }

    #[test]
    fn a_cpu_monitors_paused_prefetch_leaves_the_gpu_plan_count_alone() {
        use super::{FrameKey, FrameServer, Rgba};
        use std::sync::Arc;
        let s = filmcraft_engine::Session::default();
        let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 1);
        server.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let project = Arc::new(filmcraft_project::Project::new("Frames"));
        // a GPU monitor playing at 960 fps wants many plans
        server.shared.plans.lock().unwrap().want(450);
        // a paused CPU monitor at 60 fps prefetches its own frames
        let shown = FrameKey { target: Target::Item(ItemId(3)), frame: 10, size: 500, revision: 0, draft: false };
        server.shared.done.lock().unwrap().insert(shown, Arc::new(Rgba { w: 1, h: 1, px: vec![0; 4] }));
        server.prefetch_paused(shown, shown, filmcraft_time::FrameRate { num: 60, den: 1 }, 0.5, &project);
        assert!(!server.shared.queue.lock().unwrap().is_empty(), "the CPU monitor's prefetch ran");
        assert_eq!(server.shared.plans.lock().unwrap().wanted, 450, "the GPU plan count stays the playing monitor's");
    }

    #[test]
    fn a_decoder_pace_window_across_a_pause_is_not_a_measurement() {
        use super::DecoderPace;
        use std::time::{Duration, Instant};
        let at = |decoded: u64, ms: u64| (decoded, ms * 1_000_000);
        let t0 = Instant::now();
        let mut p = DecoderPace::default();
        assert_eq!(p.update(t0, at(0, 0)), None);
        // samples decoded just after the window began, then ten seconds without an update (paused)
        let resumed = t0 + Duration::from_secs(10);
        assert_eq!(p.update(resumed, at(50, 500)), None, "the samples before the pause are not the pace now");
        // the window started over at the resume: the playback after it is measured
        let c = p.update(resumed + Duration::from_millis(300), at(350, 770)).expect("a measurement");
        assert!((c - 0.9).abs() < 1e-9, "{c}");
    }

    #[test]
    fn the_start_buffer_grows_with_the_frame_rate_and_stays_bounded() {
        use super::{MAX_START_BUFFER, PREROLL_FRAMES, start_buffer_frames};
        // ordinary rates keep the six preroll frames: nothing changes there
        for fps in [23.976, 30.0] {
            assert_eq!(start_buffer_frames(fps), PREROLL_FRAMES, "{fps}");
        }
        // a high rate buffers more frames than that
        assert!(start_buffer_frames(960.0) > PREROLL_FRAMES);
        for fps in [f64::INFINITY, f64::NAN, -5.0, 0.0, 1e9] {
            assert!((PREROLL_FRAMES..=MAX_START_BUFFER).contains(&start_buffer_frames(fps)), "{fps}");
        }
    }

    #[test]
    fn a_playing_monitor_looks_back_a_second_at_any_frame_rate() {
        use super::{MAX_LOOKBACK, playback_lookback};
        // a second of frames: more frames at a higher rate, whatever the measured latency
        assert!(playback_lookback(960.0) > playback_lookback(30.0));
        assert!(playback_lookback(960.0) > 240, "more than the old 240-frame cap at 960 fps");
        for fps in [f64::INFINITY, f64::NAN, -5.0, 0.0, 1e9] {
            assert!((2..=MAX_LOOKBACK).contains(&playback_lookback(fps)), "{fps}");
        }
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
        // 24 fps on a 60 Hz display: each frame is due for 2â€“3 refreshes.
        let mut m = PlaybackMeter::default();
        m.start(1.0);
        for (f, exact) in [(0, true), (0, true), (0, true), (1, false), (1, true), (2, false), (2, false), (3, true)] {
            m.refresh(f, exact);
        }
        m.finish();
        // frame 1 arrived late but was on screen while due â†’ shown; frame 2 never â†’ dropped.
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
        m.start(2.0); // 2Ã— steps over every other frame on purpose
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

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn thumbnail_slot_is_serial_and_never_blocks_a_monitor() {
        use super::{FrameKey, Job, take_ready_job};
        use std::{
            collections::VecDeque,
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
        };
        let make = |n, prio| Job {
            key: FrameKey { target: Target::Item(ItemId(n)), frame: 0, size: 32, revision: 0, draft: false },
            queued: web_time::Instant::now(),
            cancel: Default::default(),
            prefetch: false,
            catch_up: None,
            time: filmcraft_time::Tick::ZERO,
            previous: None,
            scale: 0.1,
            project: Arc::new(filmcraft_project::Project::new("Tiles")),
            prio,
            view: 0,
        };
        let busy = AtomicBool::new(false);
        let mut q = VecDeque::from([make(1, 50), make(2, 50)]);
        assert!(take_ready_job(&mut q, Some(&busy), true).is_none());
        q.push_back(make(4, 0));
        assert_eq!(take_ready_job(&mut q, Some(&busy), true).unwrap().key.target, Target::Item(ItemId(4)));
        assert_eq!(take_ready_job(&mut q, Some(&busy), false).unwrap().key.target, Target::Item(ItemId(1)));
        assert!(take_ready_job(&mut q, Some(&busy), false).is_none());
        q.push_back(make(3, 0));
        assert_eq!(take_ready_job(&mut q, Some(&busy), false).unwrap().key.target, Target::Item(ItemId(3)));
        assert!(take_ready_job(&mut q, Some(&busy), false).is_none());
        busy.store(false, Ordering::Release);
        assert_eq!(take_ready_job(&mut q, Some(&busy), false).unwrap().key.target, Target::Item(ItemId(2)));
        assert!(q.is_empty());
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
            previous: None,
            scale: 0.1,
            project: Arc::new(filmcraft_project::Project::new("Frames")),
            prio: 0,
            view: 0,
        };
        // what `Drop` sets before it cancels the jobs in flight
        server.shared.stop.store(true, Ordering::Relaxed);
        super::claim_job(&server.shared, &job);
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
}
