//! Background frame rendering for the monitors, playback, the multi-camera grid and thumbnails.
//!
//! A few worker threads take prioritised jobs (the frame on screen first, then the frames playback
//! needs next, then thumbnails) and render them to sRGB RGBA8: sequence frames on the GPU (Metal,
//! through `filmcraft-gpu`'s off-screen compositor) when it is available, else on the CPU reference
//! renderer; sequence frames inside a rendered segment come from its render file. Results land in a
//! byte-budgeted cache. Each monitor is a *view*: a newer request in a view replaces its older
//! pending one, and the view keeps the last frame it was given, so a monitor holds the nearest
//! picture while the exact one renders instead of going black.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Instant;

use filmcraft_engine::previews::PreviewStore;
use filmcraft_engine::{MediaPool, Services};
use filmcraft_project::{ItemId, Project};
use filmcraft_time::Tick;

/// What a frame shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// A sequence composited at a timeline time.
    Sequence(ItemId),
    /// One project item at a media time (Source monitor, thumbnails).
    Item(ItemId),
    /// A page of a multi-camera source's angle grid: grid side (0 = automatic) and page.
    MulticamGrid(ItemId, u8, u16),
    /// One angle of a multi-camera source.
    MulticamAngle(ItemId, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameKey {
    pub target: Target,
    /// Frame index (sequences: at the sequence rate; items: the media tick / a fixed step).
    pub frame: i64,
    /// Output width in pixels (thumbnails) or scale × 1000 (monitors).
    pub size: u32,
    /// The project revision the frame was rendered from.
    pub revision: u64,
    /// Draft decoding (reduced-resolution playback only).
    pub draft: bool,
}

/// A rendered frame: opaque sRGB RGBA8 rows (the alpha byte is the picture's alpha over black).
#[derive(Debug)]
pub struct Frame {
    /// Unique per rendered frame, so a view can tell a new picture from the one it shows.
    pub id: u64,
    pub key: FrameKey,
    pub time: Tick,
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
    /// Rendered on the GPU.
    pub gpu: bool,
    /// Taken from a render file.
    pub preview: bool,
}

/// A view whose requests are never replaced by newer ones (thumbnails, playback prefetch).
pub const SHARED_VIEW: u32 = u32::MAX;

/// Priorities: lower runs first.
pub mod prio {
    pub const ON_SCREEN: u32 = 0;
    pub const PLAYBACK_NEXT: u32 = 1;
    pub const PLAYBACK_AHEAD: u32 = 4;
    pub const MULTICAM: u32 = 2;
    pub const THUMBNAIL: u32 = 50;
}

/// One frame asked for.
pub struct Request<'a> {
    pub key: FrameKey,
    /// The time to render (timeline time for sequences, media time for items).
    pub time: Tick,
    /// Output scale (thumbnails: the width over the item's width).
    pub scale: f32,
    pub project: &'a Arc<Project>,
    pub prio: u32,
    pub view: u32,
    /// Playback: frames before this are late, decoders may skip pictures only they need.
    pub catch_up: Option<Tick>,
}

struct Job {
    key: FrameKey,
    time: Tick,
    scale: f32,
    project: Arc<Project>,
    prio: u32,
    order: u64,
    view: u32,
    cancel: Arc<AtomicBool>,
    catch_up: Option<Tick>,
}

#[derive(Default)]
struct Cache {
    map: HashMap<FrameKey, (Arc<Frame>, u64)>,
    bytes: usize,
    clock: u64,
}

/// Counters for `perf` (cumulative).
#[derive(Default)]
pub struct Stats {
    pub rendered: AtomicU64,
    pub gpu: AtomicU64,
    pub cpu: AtomicU64,
    pub previews: AtomicU64,
    pub cancelled: AtomicU64,
    pub replaced: AtomicU64,
    pub panics: AtomicU64,
    /// Total render time (µs) of the frames rendered.
    pub render_us: AtomicU64,
}

struct Shared {
    pool: Mutex<Arc<MediaPool>>,
    services: Arc<dyn Services>,
    previews: Mutex<Arc<PreviewStore>>,
    queue: Mutex<Vec<Job>>,
    wake: Condvar,
    cache: Mutex<Cache>,
    budget: AtomicUsize,
    in_flight: Mutex<Vec<(FrameKey, Arc<AtomicBool>, u32)>>,
    /// The newest frame each view was given.
    latest: Mutex<HashMap<u32, Arc<Frame>>>,
    stop: AtomicBool,
    gpu: AtomicBool,
    next_id: AtomicU64,
    order: AtomicU64,
    stats: Stats,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct FrameServer {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl FrameServer {
    /// A server with `workers` threads and a cache of `budget_mb`, compositing on the GPU when
    /// `gpu` (and the device has one).
    pub fn new(pool: Arc<MediaPool>, services: Arc<dyn Services>, previews: Arc<PreviewStore>, workers: u32, budget_mb: u32, gpu: bool) -> FrameServer {
        let shared = Arc::new(Shared {
            pool: Mutex::new(pool),
            services,
            previews: Mutex::new(previews),
            queue: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            cache: Mutex::new(Cache::default()),
            budget: AtomicUsize::new(budget_mb as usize * (1 << 20)),
            in_flight: Mutex::new(Vec::new()),
            latest: Mutex::new(HashMap::new()),
            stop: AtomicBool::new(false),
            gpu: AtomicBool::new(gpu),
            next_id: AtomicU64::new(1),
            order: AtomicU64::new(0),
            stats: Stats::default(),
        });
        let threads = (0..workers.max(1))
            .filter_map(|i| {
                let sh = shared.clone();
                std::thread::Builder::new().name(format!("filmcraft-frames-{i}")).spawn(move || worker(&sh)).ok()
            })
            .collect();
        FrameServer { shared, threads }
    }

    /// Follow a new media pool and render store (a project was opened or created).
    pub fn rebind(&self, pool: Arc<MediaPool>, previews: Arc<PreviewStore>) {
        *lock(&self.shared.pool) = pool;
        *lock(&self.shared.previews) = previews;
        self.clear();
    }

    /// Whether sequence frames go to the GPU first.
    pub fn gpu_enabled(&self) -> bool {
        self.shared.gpu.load(Ordering::Relaxed)
    }

    pub fn set_gpu(&self, on: bool) {
        self.shared.gpu.store(on, Ordering::Relaxed);
    }

    pub fn set_budget_mb(&self, mb: u32) {
        self.shared.budget.store(mb as usize * (1 << 20), Ordering::Relaxed);
        let mut c = lock(&self.shared.cache);
        let keep = self.kept_keys();
        evict(&mut c, self.shared.budget.load(Ordering::Relaxed), &keep);
    }

    /// The cached frame for `key`, if it is there.
    pub fn get(&self, key: &FrameKey) -> Option<Arc<Frame>> {
        let mut c = lock(&self.shared.cache);
        c.clock += 1;
        let clock = c.clock;
        c.map.get_mut(key).map(|(f, used)| {
            *used = clock;
            f.clone()
        })
    }

    /// The frame for `r.key` when it is cached; otherwise its job is queued (once) and `None`
    /// comes back. A request in a view other than [`SHARED_VIEW`] replaces that view's older
    /// queued one.
    pub fn request(&self, r: Request<'_>) -> Option<Arc<Frame>> {
        let Request { key, time, scale, project, prio, view, catch_up } = r;
        if let Some(f) = self.get(&key) {
            if view != SHARED_VIEW {
                lock(&self.shared.latest).insert(view, f.clone());
            }
            return Some(f);
        }
        let mut q = lock(&self.shared.queue);
        if let Some(j) = q.iter_mut().find(|j| j.key == key) {
            // asked again, maybe more urgently (a prefetched frame playback now waits for)
            if prio < j.prio {
                j.prio = prio;
            }
            if view != SHARED_VIEW {
                j.view = view;
            }
            return None;
        }
        if lock(&self.shared.in_flight).iter().any(|(k, ..)| *k == key) {
            return None;
        }
        if view != SHARED_VIEW {
            let before = q.len();
            q.retain(|j| j.view != view);
            self.shared.stats.replaced.fetch_add((before - q.len()) as u64, Ordering::Relaxed);
        }
        let order = self.shared.order.fetch_add(1, Ordering::Relaxed);
        q.push(Job { key, time, scale, project: project.clone(), prio, order, view, cancel: Arc::new(AtomicBool::new(false)), catch_up });
        drop(q);
        self.shared.wake.notify_one();
        None
    }

    /// The newest frame `view` was given.
    pub fn latest(&self, view: u32) -> Option<Arc<Frame>> {
        lock(&self.shared.latest).get(&view).cloned()
    }

    /// Make `frame` the one `view` shows (playback hands its frames to the Program view).
    pub fn show(&self, view: u32, frame: Arc<Frame>) {
        lock(&self.shared.latest).insert(view, frame);
    }

    /// Whether a job for `key` is queued or running.
    pub fn pending(&self, key: &FrameKey) -> bool {
        lock(&self.shared.queue).iter().any(|j| j.key == *key) || lock(&self.shared.in_flight).iter().any(|(k, ..)| k == key)
    }

    /// Drop the queued jobs of `target` outside `keep` (frames playback has passed, or is no longer
    /// heading for), and cancel running ones that are behind it.
    pub fn retire(&self, target: Target, keep: std::ops::RangeInclusive<i64>) {
        let mut q = lock(&self.shared.queue);
        let before = q.len();
        q.retain(|j| j.key.target != target || keep.contains(&j.key.frame) || j.prio == prio::ON_SCREEN);
        self.shared.stats.cancelled.fetch_add((before - q.len()) as u64, Ordering::Relaxed);
        drop(q);
        for (k, cancel, _) in lock(&self.shared.in_flight).iter() {
            if k.target == target && k.frame < *keep.start() {
                cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Forget every cached frame (a new project, memory pressure).
    pub fn clear(&self) {
        let keep = self.kept_keys();
        let mut c = lock(&self.shared.cache);
        evict(&mut c, 0, &keep);
    }

    /// Drop queued work and cancel running jobs.
    pub fn cancel_all(&self) {
        lock(&self.shared.queue).clear();
        for (_, cancel, _) in lock(&self.shared.in_flight).iter() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Memory pressure: keep only what is on screen.
    pub fn trim(&self) {
        self.cancel_all();
        self.clear();
    }

    pub fn cache_usage(&self) -> (usize, usize) {
        (lock(&self.shared.cache).bytes, self.shared.budget.load(Ordering::Relaxed))
    }

    pub fn queue_len(&self) -> usize {
        lock(&self.shared.queue).len()
    }

    pub fn stats(&self) -> &Stats {
        &self.shared.stats
    }

    /// The keys of the frames the views show: never evicted, so a monitor does not lose its picture.
    fn kept_keys(&self) -> Vec<FrameKey> {
        lock(&self.shared.latest).values().map(|f| f.key).collect()
    }
}

impl Drop for FrameServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.cancel_all();
        self.shared.wake.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Evict least recently used frames until the cache is within `budget`, keeping `keep`.
fn evict(c: &mut Cache, budget: usize, keep: &[FrameKey]) {
    if c.bytes <= budget {
        return;
    }
    let mut order: Vec<(u64, FrameKey, usize)> = c.map.iter().filter(|(k, _)| !keep.contains(k)).map(|(k, (f, used))| (*used, *k, f.px.len())).collect();
    order.sort_unstable_by_key(|(used, ..)| *used);
    for (_, k, bytes) in order {
        if c.bytes <= budget {
            break;
        }
        c.map.remove(&k);
        c.bytes = c.bytes.saturating_sub(bytes);
    }
}

fn take_job(sh: &Shared) -> Option<Job> {
    let mut q = lock(&sh.queue);
    loop {
        if sh.stop.load(Ordering::Relaxed) {
            return None;
        }
        if let Some((i, _)) = q.iter().enumerate().min_by_key(|(_, j)| (j.prio, j.order)) {
            return Some(q.swap_remove(i));
        }
        q = sh.wake.wait(q).unwrap_or_else(|e| e.into_inner());
    }
}

fn worker(sh: &Arc<Shared>) {
    // Each worker composites on its own GPU compositor (they share one device), so frames are
    // decoded and planned in parallel and only the GPU work is serialised, on the device's queue.
    let mut gpu: Option<filmcraft_gpu::ExportRenderer> = None;
    let mut gpu_tried = false;
    while let Some(job) = take_job(sh) {
        lock(&sh.in_flight).push((job.key, job.cancel.clone(), job.view));
        let pool = lock(&sh.pool).clone();
        let previews = lock(&sh.previews).clone();
        let started = Instant::now();
        let want_gpu = sh.gpu.load(Ordering::Relaxed) && matches!(job.key.target, Target::Sequence(_));
        if want_gpu && !gpu_tried {
            gpu_tried = true;
            gpu = filmcraft_gpu::ExportRenderer::new();
            if gpu.is_none() {
                log::info!("no GPU compositor on this device: frames composite on the CPU");
                sh.gpu.store(false, Ordering::Relaxed);
            }
        }
        let renderer = if want_gpu { gpu.as_mut() } else { None };
        let rendered = std::panic::catch_unwind(AssertUnwindSafe(|| {
            filmcraft_media::cancel::with_cancel(&job.cancel, || {
                filmcraft_media::cancel::with_catch_up(job.catch_up, || {
                    filmcraft_media::cancel::with_draft(job.key.draft, || {
                        filmcraft_media::cancel::with_background(job.prio >= prio::THUMBNAIL, || render(&job, &pool, &sh.services, &previews, renderer))
                    })
                })
            })
        }));
        lock(&sh.in_flight).retain(|(k, c, _)| !(*k == job.key && Arc::ptr_eq(c, &job.cancel)));
        let rendered = match rendered {
            Ok(r) => r,
            Err(_) => {
                sh.stats.panics.fetch_add(1, Ordering::Relaxed);
                log::error!("a frame job panicked ({:?} frame {})", job.key.target, job.key.frame);
                None
            }
        };
        if job.cancel.load(Ordering::Relaxed) {
            sh.stats.cancelled.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let Some((w, h, px, on_gpu, preview)) = rendered else { continue };
        sh.stats.rendered.fetch_add(1, Ordering::Relaxed);
        sh.stats.render_us.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        let counter = if preview {
            &sh.stats.previews
        } else if on_gpu {
            &sh.stats.gpu
        } else {
            &sh.stats.cpu
        };
        counter.fetch_add(1, Ordering::Relaxed);
        let frame = Arc::new(Frame { id: sh.next_id.fetch_add(1, Ordering::Relaxed), key: job.key, time: job.time, w, h, px, gpu: on_gpu, preview });
        let keep: Vec<FrameKey> = {
            let mut latest = lock(&sh.latest);
            if job.view != SHARED_VIEW {
                latest.insert(job.view, frame.clone());
            }
            latest.values().map(|f| f.key).collect()
        };
        let mut c = lock(&sh.cache);
        c.clock += 1;
        let clock = c.clock;
        c.bytes += frame.px.len();
        if let Some((old, _)) = c.map.insert(job.key, (frame, clock)) {
            c.bytes = c.bytes.saturating_sub(old.px.len());
        }
        let budget = sh.budget.load(Ordering::Relaxed);
        // the frame just rendered stays even when it alone is over the budget: it is about to be shown
        let mut keep = keep;
        keep.push(job.key);
        evict(&mut c, budget, &keep);
    }
}

/// Render one job: (width, height, RGBA8, on the GPU, from a render file).
fn render(
    job: &Job,
    pool: &Arc<MediaPool>,
    services: &Arc<dyn Services>,
    previews: &PreviewStore,
    gpu: Option<&mut filmcraft_gpu::ExportRenderer>,
) -> Option<(u32, u32, Vec<u8>, bool, bool)> {
    let provider = pool.provider(job.project.clone(), services.clone());
    let dims = |w: usize, h: usize| Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?));
    match job.key.target {
        Target::Sequence(seq) => {
            if let Some(out) = preview_frame(job, seq, pool, previews) {
                return Some(out);
            }
            let opts = filmcraft_render::RenderOptions { scale: job.scale, captions: true, ..Default::default() };
            if let Some(r) = gpu
                && let Some((w, h, px)) = r.render_rgba8(&job.project, seq, job.time, opts, &provider)
            {
                let (w, h) = dims(w, h)?;
                return Some((w, h, px, true, false));
            }
            let (w, h, px) = filmcraft_render::render_sequence_rgba8(&job.project, seq, job.time, opts, &provider);
            let (w, h) = dims(w, h)?;
            Some((w, h, px, false, false))
        }
        Target::Item(item) => {
            let img = filmcraft_render::render_item(&job.project, item, job.time, job.scale, &provider)?;
            let (w, h) = dims(img.w, img.h)?;
            Some((w, h, img.over_black_with_alpha_rgba8(), false, false))
        }
        Target::MulticamGrid(item, side, page) => {
            let side = (side > 0).then_some(side as usize);
            let (img, _) = filmcraft_render::multicam::render_grid_page(&job.project, item, job.time, job.scale, side, page as usize, &provider)?;
            let (w, h) = dims(img.w, img.h)?;
            Some((w, h, img.over_black_with_alpha_rgba8(), false, false))
        }
        Target::MulticamAngle(item, angle) => {
            let img = filmcraft_render::multicam::render_angle_thumbnail(&job.project, item, angle as usize, job.time, job.scale, &provider)?;
            let (w, h) = dims(img.w, img.h)?;
            Some((w, h, img.over_black_with_alpha_rgba8(), false, false))
        }
    }
}

/// A sequence frame inside a rendered segment, from its render file (scaled to the output size,
/// with the captions drawn over it as live frames have them).
fn preview_frame(job: &Job, seq: ItemId, pool: &MediaPool, previews: &PreviewStore) -> Option<(u32, u32, Vec<u8>, bool, bool)> {
    let q = job.project.sequence(seq)?;
    let rate = q.settings.frame_rate;
    let f = previews.frame(pool, &job.project, seq, rate.frame_at(job.time), job.scale)?;
    let (w, h) = filmcraft_render::output_size(q, job.scale);
    let img = filmcraft_render::Image { w: f.width as usize, h: f.height as usize, px: f.to_linear_f32() };
    let mut img = if img.w == w && img.h == h {
        img
    } else {
        img.transformed(w, h, &filmcraft_geom::Affine::scale(w as f64 / img.w.max(1) as f64, h as f64 / img.h.max(1) as f64))
    };
    for o in filmcraft_render::caption_overlays(q, job.time, w, h) {
        o.composite_onto(&mut img.px, w, h);
    }
    Some((u32::try_from(img.w).ok()?, u32::try_from(img.h).ok()?, img.over_black_with_alpha_rgba8(), false, true))
}
