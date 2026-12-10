//! Effects that look at other frames: Posterize Time, Echo, Auto Reframe and Warp Stabilizer.
//!
//! Warp Stabilizer is a 2-D (similarity / translation) stabilizer: on first use it analyses the
//! clip — every frame decoded small, Shi–Tomasi features tracked frame to frame with pyramidal
//! Lucas–Kanade and a RANSAC similarity fit (the mask tracker in [`crate::track`]) — and caches
//! the per-frame steps in memory. Rendering smooths the accumulated camera path with a Gaussian
//! (Smoothness) or holds it fixed (No Motion), warps each frame onto the smoothed path and frames
//! the result (crop / auto-scale / synthesise edges). Perspective and Subspace Warp use the
//! similarity model (no per-region warping).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

use filmcraft_project::{EffectInstance, TrackMethod};
use rayon::prelude::*;

use super::{Affine, FxCtx, FxEnv, Image, Vec2, affine_warp, bv, chv, fv, luma, offv, over};
use crate::analysis::{AnalysisProgress, ProgressSink};
use crate::track::{Gray, Prepared, track_step};

/// Posterize Time: the clip shows a new frame only at the effect's frame rate.
pub fn posterize_time(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let Some(env) = cx.env else { return };
    let rate = fv(e, "rate", cx).max(0.01) as f64;
    let t = cx.seconds;
    let q = (t * rate + 1e-6).floor() / rate;
    let dt = q - t;
    if dt.abs() < 1e-6 {
        return;
    }
    if let Some(f) = env.frame(dt, e) {
        *img = f;
    }
}

/// Echo: composites copies of the clip from earlier (negative Echo Time) or later frames.
pub fn echo(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let Some(env) = cx.env else { return };
    let dt = fv(e, "time", cx) as f64;
    let n = fv(e, "count", cx).clamp(0.0, 30.0) as usize;
    if n == 0 || dt.abs() < 1e-6 {
        return;
    }
    let start = fv(e, "start", cx).clamp(0.0, 1.0);
    let decay = fv(e, "decay", cx).max(0.0);
    let op = chv(e, "operator");
    let mut layers: Vec<(Image, f32)> = vec![(img.clone(), start)];
    for k in 1..=n {
        if let Some(f) = env.frame(dt * k as f64, e) {
            layers.push((f, start * decay.powi(k as i32)));
        }
    }
    *img = combine_echoes(&layers, op);
}

/// Combine echo layers (index 0 = the current frame) with an Echo Operator.
pub(crate) fn combine_echoes(layers: &[(Image, f32)], op: u32) -> Image {
    let (w, h) = (layers[0].0.w, layers[0].0.h);
    let mut out = Image::new(w, h);
    let wsum: f32 = layers.iter().map(|l| l.1).sum::<f32>().max(1e-6);
    out.px.par_chunks_mut(4).enumerate().for_each(|(i, o)| {
        let px = |l: &(Image, f32)| -> [f32; 4] {
            if l.0.w != w || l.0.h != h {
                return [0.0; 4];
            }
            let p = &l.0.px[i * 4..i * 4 + 4];
            [p[0] * l.1, p[1] * l.1, p[2] * l.1, p[3] * l.1]
        };
        let mut acc = match op {
            2 => [f32::INFINITY; 4],
            3 => [1.0; 4],
            _ => [0.0; 4],
        };
        match op {
            4 => {
                // composite in back: the current frame in front, older echoes behind
                for l in layers.iter().rev() {
                    over(&mut acc, px(l));
                }
            }
            5 => {
                // composite in front: echoes over the current frame
                for l in layers {
                    over(&mut acc, px(l));
                }
            }
            _ => {
                for l in layers {
                    let p = px(l);
                    for k in 0..4 {
                        acc[k] = match op {
                            1 => acc[k].max(p[k]),
                            2 => acc[k].min(p[k]),
                            3 => acc[k] * (1.0 - p[k].min(1.0)),
                            6 => acc[k] + p[k] / wsum,
                            _ => acc[k] + p[k],
                        };
                    }
                }
                if op == 3 {
                    acc = acc.map(|v| 1.0 - v);
                }
            }
        }
        if op == 0 {
            acc[3] = acc[3].min(1.0);
        }
        o.copy_from_slice(&acc.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 }));
    });
    out
}

// ------------------------------------------------------------------ analysis helpers

fn gray_of(img: &Image) -> Gray {
    let px = img.px.par_chunks(4).map(|p| filmcraft_color::linear_to_srgb(luma([p[0], p[1], p[2]]).clamp(0.0, 1.0))).collect();
    Gray::new(img.w, img.h, px)
}

/// Saliency centroid (0..1 of the frame): gradient energy weighted, mildly centre-biased.
pub(crate) fn saliency_centroid(img: &Image) -> (f32, f32) {
    let g = gray_of(img);
    let (w, h) = (g.w, g.h);
    let (mut sx, mut sy, mut sw) = (0.0f64, 0.0f64, 0.0f64);
    for y in 1..h.saturating_sub(1) {
        for x in 1..w.saturating_sub(1) {
            let gx = g.px[y * w + x + 1] - g.px[y * w + x - 1];
            let gy = g.px[(y + 1) * w + x] - g.px[(y - 1) * w + x];
            let (u, v) = (x as f32 / w as f32 - 0.5, y as f32 / h as f32 - 0.5);
            let bias = 1.0 - (u * u + v * v) * 0.8;
            let e = ((gx * gx + gy * gy) * bias.max(0.1)) as f64;
            let e = e * e;
            sx += e * x as f64;
            sy += e * y as f64;
            sw += e;
        }
    }
    if sw <= 1e-12 {
        return (0.5, 0.5);
    }
    (((sx / sw + 0.5) / w as f64) as f32, ((sy / sw + 0.5) / h as f64) as f32)
}

type CentroidCache = Mutex<HashMap<(u64, i64), (f32, f32)>>;
fn centroid_cache() -> &'static CentroidCache {
    static C: OnceLock<CentroidCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Auto Reframe: keeps the subject (a saliency centroid averaged over a time window set by the
/// Motion Preset) in frame while zooming the clip to fill the sequence (or a chosen aspect).
pub fn auto_reframe(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let (lw, lh) = (img.w as f64, img.h as f64);
    // the frame the layer must fill, in layer pixels (Motion at its defaults places the layer
    // centred in the sequence 1:1)
    let target = match (chv(e, "aspect"), cx.env) {
        (0, Some(env)) => {
            let (sw, sh) = env.sequence_size();
            let (src_w, _) = env.source_size();
            let k = lw / src_w.max(1) as f64;
            (sw as f64 * k, sh as f64 * k)
        }
        (0, None) => return,
        (a, _) => {
            let r = [16.0 / 9.0, 9.0 / 16.0, 1.0, 4.0 / 5.0, 16.0 / 9.0][a.min(4) as usize];
            if lw / lh > r { (lh * r, lh) } else { (lw, lw / r) }
        }
    };
    let zoom_user = (fv(e, "zoom", cx) as f64 / 100.0).max(1.0);
    let z = (target.0 / lw).max(target.1 / lh).max(1.0) * zoom_user;
    // window of the source that stays visible
    let (vw, vh) = (target.0.min(lw * z) / z, target.1.min(lh * z) / z);
    let (half, step) = [(1.0, 0.25), (0.5, 0.125), (0.15, 0.05)][chv(e, "preset").min(2) as usize];
    let subject = match cx.env {
        Some(env) => {
            let key = env.clip_key();
            let fps = env.frame_rate().max(1.0);
            let mut acc = (0.0f64, 0.0f64, 0.0f64);
            let mut k = -half;
            while k <= half + 1e-9 {
                let t = cx.seconds + k;
                if t >= -1e-9 && t <= env.clip_seconds() + 1e-9 {
                    let id = (t * fps).round() as i64;
                    let cached = centroid_cache().lock().ok().and_then(|c| c.get(&(key, id)).copied());
                    let c = cached.or_else(|| {
                        let f = env.source_frame(id as f64 / fps - cx.seconds, (160.0 / env.source_size().0.max(1) as f32).min(1.0))?;
                        let c = saliency_centroid(&f);
                        if let Ok(mut m) = centroid_cache().lock() {
                            if m.len() > 100_000 {
                                m.clear();
                            }
                            m.insert((key, id), c);
                        }
                        Some(c)
                    });
                    if let Some((u, v)) = c {
                        let wgt = 1.0 - (k / (half + step)).abs();
                        acc = (acc.0 + u as f64 * wgt, acc.1 + v as f64 * wgt, acc.2 + wgt);
                    }
                }
                k += step;
            }
            if acc.2 > 0.0 { (acc.0 / acc.2, acc.1 / acc.2) } else { (0.5, 0.5) }
        }
        None => {
            let (u, v) = saliency_centroid(&img.downsample2());
            (u as f64, v as f64)
        }
    };
    let off = offv(e, "offset", cx);
    let sx = (subject.0 * lw + off.x).clamp(vw / 2.0, lw - vw / 2.0);
    let sy = (subject.1 * lh + off.y).clamp(vh / 2.0, lh - vh / 2.0);
    // output(p) = input(subject + (p − centre) / z)
    let m = Affine::translate(lw / 2.0, lh / 2.0).then_apply(&Affine::scale(z, z)).then_apply(&Affine::translate(-sx, -sy));
    if (z - 1.0).abs() < 1e-9 && (sx - lw / 2.0).abs() < 1e-6 && (sy - lh / 2.0).abs() < 1e-6 {
        return;
    }
    affine_warp(img, &m);
}

// ------------------------------------------------------------------ Warp Stabilizer

/// A clip's analysed camera motion: per-frame steps (frame k → k+1) in analysis pixels.
#[derive(Clone, Debug)]
pub struct StabilizerPath {
    pub w: usize,
    pub h: usize,
    pub steps: Vec<Affine>,
    pub fps: f64,
}

/// One clip's analysis: finished, running on some thread, or stopped part way (its steps so far
/// are kept, so the next request carries on from there instead of starting again).
struct Analysis {
    /// Frames in the clip.
    frames: usize,
    /// Frames read so far (only grows), for the progress of whoever waits.
    read: AtomicUsize,
    slot: Mutex<Slot>,
    changed: Condvar,
}

#[derive(Default)]
struct Slot {
    running: bool,
    done: Option<Arc<StabilizerPath>>,
    partial: Partial,
}

impl Analysis {
    fn fraction(&self) -> f32 {
        (self.read.load(Ordering::Relaxed) as f32 / self.frames.max(1) as f32).min(0.999)
    }
}

type PathCache = Mutex<HashMap<u64, Arc<Analysis>>>;
fn path_cache() -> &'static PathCache {
    static C: OnceLock<PathCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Analyses started (not joined, not served from the cache) since the process started.
static STARTED: AtomicU64 = AtomicU64::new(0);

/// How many stabilizer analyses have started work (a run that carries on from where a cancelled
/// one stopped counts again). Requests that join a running analysis or find a finished one don't.
pub fn stabilizer_analyses_started() -> u64 {
    STARTED.load(Ordering::Relaxed)
}

/// Forget every cached stabilizer analysis (e.g. after the media changed). Analyses running now
/// finish for whoever waits on them but are not kept.
pub fn clear_stabilizer_cache() {
    if let Ok(mut c) = path_cache().lock() {
        c.clear();
    }
}

/// Frames decoded, prepared and tracked together; the analysis holds this many (plus one carried
/// over from the block before) at a time, whatever the clip's length.
pub(super) const ANALYSIS_BLOCK: usize = 64;

/// How often a request waiting for another thread's analysis looks at its own cancellation flag.
const WAIT_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// The steps of a clip worked out so far, and the size of its frames once one could be read.
#[derive(Default)]
pub(super) struct Partial {
    pub(super) steps: Vec<Affine>,
    pub(super) dims: Option<(usize, usize)>,
}

/// [`chunked_steps_from`] from the first frame: the steps and the size of the frames, `None` when
/// cancelled or when no frame could be read.
#[cfg(test)]
pub(super) fn chunked_steps<T: Send + Sync>(
    n: usize,
    block: usize,
    decode: impl Fn(usize) -> Option<T> + Sync,
    size: impl Fn(&T) -> (usize, usize) + Sync,
    step: impl Fn(&T, &T, (usize, usize)) -> Affine + Sync,
    cancelled: impl Fn() -> bool + Sync,
) -> Option<(Vec<Affine>, (usize, usize))> {
    let mut partial = Partial::default();
    if !chunked_steps_from(&mut partial, n, block, decode, size, step, cancelled, |_| {}) {
        return None;
    }
    Some((partial.steps, partial.dims?))
}

/// The step between each pair of consecutive frames of `n`, and the size of the frames, carrying on
/// from `partial` (the steps of the frames before `partial.steps.len()`, from a run that was
/// cancelled), which it extends a block at a time. `decode` makes frame `k` (`None` when it can't
/// be read: its steps are the identity), `size` is a frame's (width, height), `step` the motion
/// from one frame to the next given the size of the first frame that could be read. Frames are
/// read `block` at a time, in order, and tracked in parallel; they are dropped once the steps they
/// take part in are known, only the last frame of a block staying for the next one. `read` is told
/// how many frames have been read so far. True once every step is known; false when cancelled
/// (`partial` then holds every complete block). `cancelled` is asked before every frame, and the
/// thread's cancellation flag and hints reach the threads that track the frames.
#[allow(clippy::too_many_arguments)]
pub(super) fn chunked_steps_from<T: Send + Sync>(
    partial: &mut Partial,
    n: usize,
    block: usize,
    decode: impl Fn(usize) -> Option<T> + Sync,
    size: impl Fn(&T) -> (usize, usize) + Sync,
    step: impl Fn(&T, &T, (usize, usize)) -> Affine + Sync,
    cancelled: impl Fn() -> bool + Sync,
    read: impl Fn(usize) + Sync,
) -> bool {
    let block = block.max(1);
    let ctx = filmcraft_media::cancel::Context::current();
    // the steps of complete blocks only: a cancelled block is read again
    partial.steps.truncate(n.saturating_sub(1));
    let mut carried: Option<Option<T>> = None;
    let mut next = partial.steps.len();
    while next < n {
        if cancelled() {
            return false;
        }
        let end = (next + block).min(n);
        let done = AtomicUsize::new(next);
        // In order, on this thread: a long-GOP decoder then carries on from frame to frame. Read
        // in parallel, every request sought back to its keyframe and decoded forward (a 9.5 s 4K
        // HEVC clip: 4,309 pictures decoded for 285 frames, 48 s; in order: 300, 7.4 s).
        let fresh: Vec<Option<T>> = (next..end)
            .map(|k| {
                if cancelled() {
                    return None;
                }
                let f = decode(k);
                read(done.fetch_add(1, Ordering::Relaxed) + 1);
                f
            })
            .collect();
        if cancelled() {
            return false;
        }
        let mut frames: Vec<Option<T>> = Vec::with_capacity(fresh.len() + 1);
        frames.extend(carried.take());
        frames.extend(fresh);
        if partial.dims.is_none() {
            partial.dims = frames.iter().flatten().next().map(&size);
        }
        let dims = partial.dims;
        let pairs: Vec<Affine> = (0..frames.len().saturating_sub(1))
            .into_par_iter()
            .map(|i| {
                ctx.clone().run(|| match (frames.get(i), frames.get(i + 1), dims) {
                    (Some(Some(a)), Some(Some(b)), Some(d)) if !cancelled() && size(a).0 == size(b).0 => step(a, b, d),
                    _ => Affine::IDENTITY,
                })
            })
            .collect();
        if cancelled() {
            return false;
        }
        partial.steps.extend(pairs);
        carried = frames.pop();
        next = end;
    }
    true
}

/// Releases a run of an [`Analysis`] however it ends (a panic too), so the requests waiting on it
/// don't wait forever: one of them takes over.
struct Running<'a> {
    analysis: &'a Analysis,
    partial: Option<Partial>,
    done: Option<Arc<StabilizerPath>>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut slot = self.analysis.slot.lock().unwrap_or_else(PoisonError::into_inner);
        slot.running = false;
        if let Some(p) = self.done.take() {
            slot.done = Some(p);
        } else if let Some(p) = self.partial.take() {
            slot.partial = p;
        }
        drop(slot);
        self.analysis.changed.notify_all();
    }
}

fn report(sink: &Option<ProgressSink>, fraction: f32) {
    if let Some(s) = sink {
        s(AnalysisProgress { effect: "warp_stabilizer", fraction });
    }
}

/// Analyse (or fetch the cached analysis of) the clip `env` describes.
///
/// One analysis runs per clip at a time: a request for a clip whose analysis is running on another
/// thread waits for it (reporting its progress) instead of analysing the clip again, unless it is
/// on a rayon worker thread. Blocking one of those could deadlock the pool (the running analysis
/// needs the pool, and its own thread may have picked up the waiting request while it waits for
/// its frames), so a request there analyses the clip itself; an export analyses its clips before
/// it renders frames in parallel ([`crate::prepare_analyses`]), so its frames find them done. A
/// request that is cancelled stops waiting, or stops its analysis, at once; what that analysis
/// worked out is kept for the next request. Progress goes to the thread's [`crate::analysis`] sink.
pub fn stabilizer_path(env: &dyn FxEnv, now: f64, method: TrackMethod, detailed: bool) -> Option<Arc<StabilizerPath>> {
    stabilizer_path_with(env, now, method, detailed, rayon::current_thread_index().is_none())
}

/// [`stabilizer_path`], waiting for an analysis running elsewhere only when `may_wait`.
pub(crate) fn stabilizer_path_with(env: &dyn FxEnv, now: f64, method: TrackMethod, detailed: bool, may_wait: bool) -> Option<Arc<StabilizerPath>> {
    let key = env.clip_key() ^ (method as u64).wrapping_mul(0x9E37) ^ (detailed as u64).wrapping_mul(0x51_7CC1);
    let fps = env.frame_rate().max(1.0);
    let n = ((env.clip_seconds() * fps).round() as usize).clamp(1, 20_000);
    let analysis = {
        let mut c = path_cache().lock().unwrap_or_else(PoisonError::into_inner);
        if c.len() > 64 && !c.contains_key(&key) {
            c.retain(|_, a| a.slot.lock().map(|s| s.running).unwrap_or(false));
        }
        c.entry(key).or_insert_with(|| Arc::new(Analysis { frames: n, read: AtomicUsize::new(0), slot: Mutex::default(), changed: Condvar::new() })).clone()
    };
    let sink = crate::analysis::current();
    // what this request analyses: the clip's run (carrying on from a stopped one), or, when it may
    // not wait for the run in progress, a run of its own
    let (own, partial) = {
        let mut slot = analysis.slot.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(p) = &slot.done {
                return Some(p.clone());
            }
            if !slot.running {
                slot.running = true;
                break (false, std::mem::take(&mut slot.partial));
            }
            if !may_wait {
                break (true, Partial::default());
            }
            report(&sink, analysis.fraction());
            if filmcraft_media::cancel::cancelled() {
                return None;
            }
            slot = analysis.changed.wait_timeout(slot, WAIT_POLL).map(|(s, _)| s).unwrap_or_else(|e| e.into_inner().0);
        }
    };
    STARTED.fetch_add(1, Ordering::Relaxed);
    let mut run = (!own).then(|| Running { analysis: &analysis, partial: None, done: None });
    let mut partial = partial;
    let src_w = env.source_size().0.max(1) as f32;
    let target_w = if detailed { 960.0 } else { 480.0 };
    let scale = (target_w / src_w).min(1.0);
    report(&sink, analysis.fraction());
    let read_local = AtomicUsize::new(0);
    // A few frames at a time: holding the pyramid of every frame of a long clip (a 10-minute clip
    // at 30 fps is 18,000 of them) took tens of gigabytes and ended the process (#1381).
    let complete = chunked_steps_from(
        &mut partial,
        analysis.frames,
        ANALYSIS_BLOCK,
        |k| env.source_frame(k as f64 / fps - now, scale).map(|f| Prepared::new(gray_of(&f))),
        |p: &Prepared| (p.base().w, p.base().h),
        |a: &Prepared, b: &Prepared, (w, h)| {
            let m = 8.0;
            let region = [Vec2::new(m, m), Vec2::new(w as f64 - m, m), Vec2::new(w as f64 - m, h as f64 - m), Vec2::new(m, h as f64 - m)];
            track_step(a, b, &region, method).map(|s| s.transform).unwrap_or(Affine::IDENTITY)
        },
        filmcraft_media::cancel::cancelled,
        |read| {
            // a run of its own reports its own progress; the clip's run, the clip's
            let counter = if own { &read_local } else { &analysis.read };
            if read > counter.fetch_max(read, Ordering::Relaxed) {
                let f = (counter.load(Ordering::Relaxed) as f32 / analysis.frames.max(1) as f32).min(0.999);
                report(&sink, f);
            }
        },
    );
    match (complete, partial.dims) {
        (true, Some((w, h))) => {
            let path = Arc::new(StabilizerPath { w, h, steps: partial.steps, fps });
            match run.as_mut() {
                Some(r) => r.done = Some(path.clone()),
                None => {
                    // a run of its own: keep it unless the clip's run finished first
                    let mut slot = analysis.slot.lock().unwrap_or_else(PoisonError::into_inner);
                    slot.done.get_or_insert_with(|| path.clone());
                }
            }
            drop(run);
            report(&sink, 1.0);
            Some(path)
        }
        _ => {
            // cancelled (kept for the next request), or no frame could be read
            if let Some(r) = run.as_mut() {
                r.partial = Some(partial);
            }
            None
        }
    }
}

/// Similarity parameters (tx, ty, angle, log-scale) of an affine.
fn decompose(m: &Affine) -> [f64; 4] {
    let s = (m.a * m.a + m.b * m.b).sqrt().max(1e-9);
    [m.e, m.f, m.b.atan2(m.a), s.ln()]
}
fn compose(p: [f64; 4]) -> Affine {
    let s = p[3].exp();
    let (sn, cs) = p[2].sin_cos();
    Affine { a: s * cs, b: s * sn, c: -s * sn, d: s * cs, e: p[0], f: p[1] }
}

/// Widest smoothing kernel (Gaussian sigma, in frames) Warp Stabilizer applies: 50 s at 60 fps.
const MAX_SMOOTH_SIGMA: f64 = 3_000.0;

/// Per-frame correction transforms (current frame px → stabilised px, analysis pixels).
pub(crate) fn corrections(path: &StabilizerPath, smooth_frames: f64, no_motion: bool, preserve_scale: bool) -> Vec<Affine> {
    let n = path.steps.len() + 1;
    // cumulative: frame 0 → frame k, about the frame centre for stable angle/scale decomposition
    let (cxp, cyp) = (path.w as f64 / 2.0, path.h as f64 / 2.0);
    let to_c = Affine::translate(-cxp, -cyp);
    let from_c = Affine::translate(cxp, cyp);
    let mut cum = vec![Affine::IDENTITY; n];
    for k in 1..n {
        cum[k] = path.steps[k - 1].then_apply(&cum[k - 1]);
    }
    let params: Vec<[f64; 4]> = cum.iter().map(|c| decompose(&to_c.then_apply(c).then_apply(&from_c))).collect();
    // unwrap angles
    let mut params = params;
    for k in 1..n {
        let d = params[k][2] - params[k - 1][2];
        let wrap = (d / std::f64::consts::TAU).round() * std::f64::consts::TAU;
        params[k][2] -= wrap;
    }
    let smoothed: Vec<[f64; 4]> = if no_motion {
        let mean = params.iter().fold([0.0; 4], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2], a[3] + p[3]]).map(|v| v / n as f64);
        vec![mean; n]
    } else {
        // the loop below runs 6 sigma + 1 times per frame: a project-supplied radius must not size it
        // a NaN smoothness falls back to the minimum (`clamp` would pass the NaN on)
        let sigma = if smooth_frames.is_nan() { 0.01 } else { smooth_frames.clamp(0.01, MAX_SMOOTH_SIGMA) };
        let r = (sigma * 3.0).ceil() as isize;
        (0..n as isize)
            .map(|k| {
                let mut acc = [0.0; 4];
                let mut ws = 0.0;
                for j in -r..=r {
                    let i = (k + j).clamp(0, n as isize - 1) as usize;
                    let w = (-(j as f64).powi(2) / (2.0 * sigma * sigma)).exp();
                    for c in 0..4 {
                        acc[c] += params[i][c] * w;
                    }
                    ws += w;
                }
                acc.map(|v| v / ws)
            })
            .collect()
    };
    (0..n)
        .map(|k| {
            let mut sp = smoothed[k];
            if preserve_scale {
                sp[3] = params[k][3];
            }
            // in centred coordinates: smoothed ∘ raw⁻¹
            let raw = compose(params[k]);
            let sm = compose(sp);
            let corr = raw.inverse().map(|ri| sm.then_apply(&ri)).unwrap_or(Affine::IDENTITY);
            from_c.then_apply(&corr).then_apply(&to_c)
        })
        .collect()
}

/// The corrections of one analysed path for one set of Smoothness / Result / Preserve Scale
/// settings, and the zoom that hides the borders of the worst of them (per `max` zoom allowed).
pub(crate) struct Corrected {
    pub(crate) corr: Vec<Affine>,
    /// Keeps the path the corrections came from alive, so its address can't be reused by another.
    _path: Arc<StabilizerPath>,
    worst: Mutex<Vec<(u64, f64)>>,
}

impl Corrected {
    /// The largest [`cover_scale`] of any correction, with at most `max` zoom: what Crop Less
    /// Smooth Motion framing and Auto-scale need, the same for every frame of the clip.
    pub(crate) fn worst_cover(&self, w: f64, h: f64, max: f64) -> f64 {
        let key = max.to_bits();
        if let Some(v) = self.worst.lock().ok().and_then(|l| l.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)) {
            return v;
        }
        let v = self.corr.iter().map(|c| cover_scale(c, w, h, max)).fold(1.0, f64::max);
        if let Ok(mut l) = self.worst.lock() {
            l.push((key, v));
        }
        v
    }
}

type CorrectedKey = (usize, u64, bool, bool);

/// Corrections already worked out, by path and settings.
#[derive(Default)]
pub(crate) struct CorrectedCache(Mutex<HashMap<CorrectedKey, Arc<Corrected>>>);

impl CorrectedCache {
    pub(crate) fn get(&self, path: &Arc<StabilizerPath>, smooth_frames: f64, no_motion: bool, preserve_scale: bool) -> Arc<Corrected> {
        let key = (Arc::as_ptr(path) as usize, smooth_frames.to_bits(), no_motion, preserve_scale);
        if let Some(c) = self.0.lock().ok().and_then(|m| m.get(&key).cloned()) {
            return c;
        }
        let c = Arc::new(Corrected { corr: corrections(path, smooth_frames, no_motion, preserve_scale), _path: path.clone(), worst: Mutex::new(Vec::new()) });
        if let Ok(mut m) = self.0.lock() {
            // a keyframed Smoothness makes a new key for every frame: don't keep them all
            if m.len() >= 16 {
                m.clear();
            }
            m.insert(key, c.clone());
        }
        c
    }
}

/// [`corrections`] for `path`, computed once per set of settings instead of for every rendered
/// frame: smoothing the whole path and finding its worst border took 0.8 ms per frame for a 30 s
/// clip, 7 ms for 2 minutes and 15 ms for 10 minutes, on every frame of playback and export.
pub(crate) fn corrected(path: &Arc<StabilizerPath>, smooth_frames: f64, no_motion: bool, preserve_scale: bool) -> Arc<Corrected> {
    static CACHE: OnceLock<CorrectedCache> = OnceLock::new();
    CACHE.get_or_init(Default::default).get(path, smooth_frames, no_motion, preserve_scale)
}
/// Smallest zoom about the centre (≥ 1) that hides the borders a correction exposes.
pub(crate) fn cover_scale(corr: &Affine, w: f64, h: f64, max: f64) -> f64 {
    let Some(inv) = corr.inverse() else { return 1.0 };
    let (cx, cy) = (w / 2.0, h / 2.0);
    let covered = |z: f64| {
        [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].iter().all(|&(x, y)| {
            let q = inv.apply(Vec2::new(cx + (x - cx) / z, cy + (y - cy) / z));
            q.x >= -0.5 && q.y >= -0.5 && q.x <= w + 0.5 && q.y <= h + 0.5
        })
    };
    if covered(1.0) {
        return 1.0;
    }
    let (mut lo, mut hi) = (1.0, max.max(1.0));
    if !covered(hi) {
        return hi;
    }
    for _ in 0..30 {
        let mid = (lo + hi) / 2.0;
        if covered(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// The analysis a Warp Stabilizer instance needs: its tracking method and whether it is detailed.
pub(crate) fn stabilizer_analysis(e: &EffectInstance) -> (TrackMethod, bool) {
    let method = if chv(e, "method") == 0 { TrackMethod::Position } else { TrackMethod::PositionScaleRotation };
    (method, bv(e, "detailed"))
}

/// Warp Stabilizer: see the module docs.
pub fn warp_stabilizer(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let Some(env) = cx.env else { return };
    let (method, detailed) = stabilizer_analysis(e);
    let Some(path) = stabilizer_path(env, cx.seconds, method, detailed) else { return };
    let n = path.steps.len() + 1;
    let k = ((cx.seconds * path.fps).round().max(0.0) as usize).min(n - 1);
    let smooth = fv(e, "smoothness", cx) as f64 / 100.0 * path.fps;
    let crop_less = fv(e, "crop_less", cx) as f64 / 100.0;
    let corrected = corrected(&path, smooth * (0.5 + crop_less), chv(e, "result") == 1, bv(e, "preserve_scale"));
    let corr = &corrected.corr;
    let framing = chv(e, "framing");
    let (aw, ah) = (path.w as f64, path.h as f64);
    let max_scale = (fv(e, "max_scale", cx) as f64 / 100.0).max(1.0);
    let safe = 1.0 + fv(e, "action_safe", cx) as f64 / 100.0;
    let extra = fv(e, "additional_scale", cx) as f64 / 100.0;
    let zoom = match framing {
        2 => corrected.worst_cover(aw, ah, max_scale) * safe,
        _ => 1.0,
    } * extra;
    // analysis px → layer px
    let s = img.w as f64 / aw;
    let to_layer = Affine::scale(s, s);
    let from_layer = Affine::scale(1.0 / s, 1.0 / s);
    let (lw, lh) = (img.w as f64, img.h as f64);
    let z = Affine::translate(lw / 2.0, lh / 2.0).then_apply(&Affine::scale(zoom, zoom)).then_apply(&Affine::translate(-lw / 2.0, -lh / 2.0));
    let m = z.then_apply(&to_layer).then_apply(&corr[k]).then_apply(&from_layer);
    let src = img.clone();
    affine_warp(img, &m);
    match framing {
        1 => {
            // crop to the area every frame covers
            let worst = corrected.worst_cover(aw, ah, 4.0);
            let (mx, my) = (lw * (1.0 - 1.0 / worst) / 2.0, lh * (1.0 - 1.0 / worst) / 2.0);
            crate::effects::crop(img, (mx / lw) as f32, (my / lh) as f32, (mx / lw) as f32, (my / lh) as f32, 0.0);
        }
        3 => {
            // synthesise edges: fill uncovered pixels from the clamped source
            if let Some(inv) = m.inverse() {
                let w = img.w;
                img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                    for x in 0..w {
                        let p = &mut row[x * 4..x * 4 + 4];
                        if p[3] < 0.999 {
                            let q = inv.apply(Vec2::new(x as f64 + 0.5, y as f64 + 0.5));
                            let fill = src.sample_bilinear_clamped(q.x as f32, q.y as f32);
                            let mut b = fill;
                            over(&mut b, [p[0], p[1], p[2], p[3]]);
                            p.copy_from_slice(&b);
                        }
                    }
                });
            }
        }
        _ => {}
    }
}
