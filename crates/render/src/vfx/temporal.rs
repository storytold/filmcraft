//! Effects that look at other frames: Posterize Time, Echo, Auto Reframe and Warp Stabilizer.
//!
//! Warp Stabilizer is a 2-D (similarity / translation) stabilizer: the Stabilize button analyses the
//! clip — every frame decoded small, Shi–Tomasi features tracked frame to frame with pyramidal
//! Lucas–Kanade and a RANSAC similarity fit (the mask tracker in [`crate::track`]) — and caches
//! the per-frame steps in memory; rendering only reads that cache (it never analyses on its own).
//! Rendering smooths the accumulated camera path with a Gaussian
//! (Smoothness) or holds it fixed (No Motion), warps each frame onto the smoothed path and frames
//! the result (crop / auto-scale / synthesise edges). Perspective and Subspace Warp use the
//! similarity model (no per-region warping).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_project::effect::StabilizerAnalysis;
use filmcraft_project::{EffectInstance, TrackMethod};
use rayon::prelude::*;

use super::{Affine, FxCtx, FxEnv, Image, Vec2, affine_warp, bv, chv, fv, luma, offv, over};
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

/// Clean an analysis frame before tracking: 5-tap binomial low-pass (σ ≈ 1 px in analysis
/// pixels) then local contrast normalisation over a 25×25 neighbourhood.
///
/// The decoder's scaled frames carry fine detail and sharpening that make the sub-pixel LK
/// tracking jitter: on a 6K interior clip at 1560 px the per-frame noise of the tracked path was
/// 2.3 px@6K against 0.9 px@6K of real camera shake. The low-pass brings it to 0.7–0.9 px@6K and
/// the local normalisation, which evens out the flat log-gamma interiors, to 0.54 px@6K (and the
/// step estimates stop depending on 8-bit rounding). Smoothing the input does not smooth the
/// camera path: the shake is many pixels per frame; the filter only removes sub-pixel aliasing
/// the tracker would otherwise invent.
pub fn smooth_gray(g: &Gray) -> Gray {
    let (w, h) = (g.w, g.h);
    if w == 0 || h == 0 {
        return g.clone();
    }
    // 5-tap binomial, horizontal then vertical; each output pixel sums in the same order as a
    // plain loop, so the result is identical to the single-threaded reference.
    const K: [f32; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];
    let tmp = binom_rows(&g.px, w, h);
    let mut blurred = vec![0.0f32; w * h];
    blurred.par_chunks_mut(w).enumerate().for_each(|(y, dst)| {
        let mut rows = [0usize; 5];
        for (i, r) in rows.iter_mut().enumerate() {
            *r = (y as isize + i as isize - 2).clamp(0, h as isize - 1) as usize;
        }
        for x in 0..w {
            let mut s = 0.0f32;
            for i in 0..5 {
                s += K[i] * tmp[rows[i] * w + x];
            }
            dst[x] = s;
        }
    });
    // local contrast normalisation: (x − mean) / (std + eps) · gain + offset
    let mean = box_mean(&blurred, w, h, 12);
    let sq: Vec<f32> = blurred.par_iter().map(|v| v * v).collect();
    let mean2 = box_mean(&sq, w, h, 12);
    const GAIN: f32 = 45.0 / 255.0;
    const EPS: f32 = 6.0 / 255.0;
    const OFFSET: f32 = 128.0 / 255.0;
    let px: Vec<f32> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let var = (mean2[i] - mean[i] * mean[i]).max(0.0);
            (OFFSET + GAIN * (blurred[i] - mean[i]) / (var.sqrt() + EPS)).clamp(0.0, 1.0)
        })
        .collect();
    Gray::new(w, h, px)
}

/// Horizontal 5-tap binomial low-pass, rows in parallel.
fn binom_rows(a: &[f32], w: usize, h: usize) -> Vec<f32> {
    const K: [f32; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).zip(a.par_chunks_exact(w)).for_each(|(dst, src)| {
        for x in 0..w {
            let mut s = 0.0f32;
            for (i, k) in K.iter().enumerate() {
                let xx = (x as isize + i as isize - 2).clamp(0, w as isize - 1) as usize;
                s += k * src[xx];
            }
            dst[x] = s;
        }
    });
    out
}

/// Mean over a (2r+1)×(2r+1) window with replicated borders (separable sliding sums: rows in
/// parallel, the column pass done as rows of the transposed image).
fn box_mean(a: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let hor = box_mean_rows(a, w, h, r);
    let t = transpose(&hor, w, h);
    let t2 = box_mean_rows(&t, h, w, r);
    transpose(&t2, h, w)
}

/// Horizontal box mean over a row-major image (sliding sums, replicated borders).
fn box_mean_rows(a: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let win = (2 * r + 1) as f32;
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).zip(a.par_chunks_exact(w)).for_each(|(dst, src)| {
        let mut s = 0.0f32;
        for k in -(r as isize)..=(r as isize) {
            s += src[k.clamp(0, w as isize - 1) as usize];
        }
        dst[0] = s / win;
        for x in 1..w {
            let add = (x + r).min(w - 1);
            let rem = (x as isize - r as isize - 1).clamp(0, w as isize - 1) as usize;
            s += src[add] - src[rem];
            dst[x] = s / win;
        }
    });
    out
}

/// Transpose a `w`×`h` row-major image into `h`×`w`.
fn transpose(a: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(h).enumerate().for_each(|(x, dst)| {
        for y in 0..h {
            dst[y] = a[y * w + x];
        }
    });
    out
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
/// Motion Preset) in a window of the target aspect, which Reframe Zoom narrows. On the sequence's
/// aspect, the layer covers the frame ([`super::reframes_to_sequence`]); one it leaves smaller than
/// the frame (a masked Auto Reframe) zooms inside itself to the frame's size. A chosen aspect
/// expects the clip placed so its centred window of that aspect fills the frame (Fill Frame does it).
pub fn auto_reframe(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let (lw, lh) = (img.w as f64, img.h as f64);
    // the aspect of the window, in layer pixels, and the frame's size there when a masked Auto
    // Reframe's layer is smaller than it (the cover skips those; an unmasked one it declines to
    // scale keeps its own zoom)
    let masked = e.masks.iter().any(|m| m.mode != filmcraft_project::MaskMode::None);
    let (r, frame) = match (chv(e, "aspect"), cx.env) {
        (0, Some(env)) => {
            // the frame's, as the layer sees it: the box around the frame mapped back into the
            // layer, so pixel aspects, a non-uniform Scale and Rotation count (a quarter turn swaps
            // the sides)
            let Some(i) = env.layer_to_output().inverse() else { return };
            let (sw, sh) = env.sequence_size();
            let o = env.output_scale();
            let (sw, sh) = (sw as f64 * o, sh as f64 * o);
            let corners = [(0.0, 0.0), (sw, 0.0), (0.0, sh), (sw, sh)].map(|(x, y)| i.apply(Vec2::new(x, y)));
            let (x0, x1) = corners.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(p.x), b.max(p.x)));
            let (y0, y1) = corners.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(p.y), b.max(p.y)));
            let (fw, fh) = (x1 - x0, y1 - y0);
            // and the part of the layer the frame shows
            let shown = (x0.max(0.0), y0.max(0.0), x1.min(lw), y1.min(lh));
            (fw / fh, (masked && (fw > lw * (1.0 + 1e-6) || fh > lh * (1.0 + 1e-6))).then_some((fw, fh, shown)))
        }
        (0, None) => return,
        (a, _) => ([16.0 / 9.0, 9.0 / 16.0, 1.0, 4.0 / 5.0, 16.0 / 9.0][a.min(4) as usize], None),
    };
    if !(r.is_finite() && r > 0.0) {
        return;
    }
    let target = if lw / lh > r { (lh * r, lh) } else { (lw, lw / r) };
    let zoom = (fv(e, "zoom", cx) as f64 / 100.0).max(1.0);
    // the zoom, the window of the layer the subject moves in, and the layer point it lands on
    let (z, (vw, vh), at) = match frame {
        // a layer smaller than the frame zooms inside itself to the frame's size; the subject
        // moves in what the frame shows of the layer, and lands in its middle
        Some((fw, fh, (x0, y0, x1, y1))) => {
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            let z = zoom * (fw / lw).max(fh / lh);
            (z, ((x1 - x0) / z, (y1 - y0) / z), ((x0 + x1) / 2.0, (y0 + y1) / 2.0))
        }
        None => (zoom, (target.0.min(lw) / zoom, target.1.min(lh) / zoom), (lw / 2.0, lh / 2.0)),
    };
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
    // output(p) = input(subject + (p − at) / z)
    let m = Affine::translate(at.0, at.1).then_apply(&Affine::scale(z, z)).then_apply(&Affine::translate(-sx, -sy));
    if (z - 1.0).abs() < 1e-9 && (sx - at.0).abs() < 1e-6 && (sy - at.1).abs() < 1e-6 {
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

impl StabilizerPath {
    /// The project-storable form of this analysis. `clip` is the [`FxEnv::clip_key`] of the clip it
    /// was taken from; the analysis is only used again while that still matches.
    pub fn to_analysis(&self, clip: u64, method: TrackMethod, detailed: bool) -> filmcraft_project::effect::StabilizerAnalysis {
        let packed: Vec<[f32; 4]> = self.steps.iter().map(|m| decompose(m).map(|v| v as f32)).collect();
        let steps = filmcraft_project::effect::pack_steps(&packed);
        filmcraft_project::effect::StabilizerAnalysis {
            clip,
            fps: self.fps,
            width: self.w.min(u32::MAX as usize) as u32,
            height: self.h.min(u32::MAX as usize) as u32,
            method,
            detailed,
            identity: filmcraft_project::effect::steps_identity(&steps),
            steps,
        }
    }
}

type PathCache = Mutex<HashMap<u64, Arc<StabilizerPath>>>;
fn path_cache() -> &'static PathCache {
    static C: OnceLock<PathCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Forget every cached stabilizer analysis (e.g. after the media changed).
pub fn clear_stabilizer_cache() {
    if let Ok(mut c) = path_cache().lock() {
        c.clear();
    }
    if let Ok(mut c) = stored_cache().lock() {
        c.clear();
    }
}

/// Frames decoded, prepared and tracked together; the analysis holds this many (plus one carried
/// over from the block before) at a time, whatever the clip's length.
pub(super) const ANALYSIS_BLOCK: usize = 64;

/// [`chunked_steps_with`] without the per-frame progress callback: the tests drive the block
/// bookkeeping through it, production analysis wants the callback.
#[cfg(test)]
pub(super) fn chunked_steps<T: Send + Sync>(
    n: usize,
    block: usize,
    decode: impl Fn(usize) -> Option<T> + Sync,
    size: impl Fn(&T) -> (usize, usize) + Sync,
    step: impl Fn(&T, &T, (usize, usize)) -> Affine + Sync,
    cancelled: impl Fn() -> bool + Sync,
) -> Option<(Vec<Affine>, (usize, usize))> {
    chunked_steps_with(n, block, decode, size, step, cancelled, None)
}

/// The step between each pair of consecutive frames of `n`, and the size of the frames. `decode`
/// makes frame `k` (`None` when it can't be read: its steps are the identity), `size` is a frame's
/// (width, height), `step` the motion from one frame to the next given the size of the first frame
/// that could be read. Frames are made `block` at a time, in parallel, and dropped once the steps
/// they take part in are known; only the last frame of a block stays for the next one. `on_frame`
/// hears each frame number as a decoded frame is done. `None` when cancelled or when no frame
/// could be read.
#[allow(clippy::too_many_arguments)]
pub(super) fn chunked_steps_with<T: Send + Sync>(
    n: usize,
    block: usize,
    decode: impl Fn(usize) -> Option<T> + Sync,
    size: impl Fn(&T) -> (usize, usize) + Sync,
    step: impl Fn(&T, &T, (usize, usize)) -> Affine + Sync,
    cancelled: impl Fn() -> bool + Sync,
    on_frame: Option<&(dyn Fn(usize) + Sync)>,
) -> Option<(Vec<Affine>, (usize, usize))> {
    let block = block.max(1);
    let mut steps = Vec::with_capacity(n.saturating_sub(1));
    let mut dims = None;
    let mut carried: Option<Option<T>> = None;
    let mut next = 0;
    while next < n {
        if cancelled() {
            return None;
        }
        let end = (next + block).min(n);
        // The cancellation flag lives on the coordinator's thread: carry it into every pool
        // worker so a seek already running there can stop with the job.
        let context = filmcraft_media::cancel::Context::current();
        let fresh: Vec<Option<T>> = (next..end)
            .into_par_iter()
            .map(|k| {
                let context = context.clone();
                context.run(|| {
                    if cancelled() {
                        return None;
                    }
                    let frame = decode(k);
                    if frame.is_some()
                        && let Some(cb) = on_frame
                    {
                        cb(k);
                    }
                    frame
                })
            })
            .collect();
        if cancelled() {
            return None;
        }
        let mut frames: Vec<Option<T>> = Vec::with_capacity(fresh.len() + 1);
        frames.extend(carried.take());
        frames.extend(fresh);
        if dims.is_none() {
            dims = frames.iter().flatten().next().map(&size);
        }
        let pairs: Vec<Affine> = (0..frames.len().saturating_sub(1))
            .into_par_iter()
            .map(|i| match (&frames[i], &frames[i + 1], dims) {
                (Some(a), Some(b), Some(d)) if size(a).0 == size(b).0 => step(a, b, d),
                _ => Affine::IDENTITY,
            })
            .collect();
        steps.extend(pairs);
        carried = frames.pop();
        next = end;
    }
    Some((steps, dims?))
}

fn path_key(env: &dyn FxEnv, method: TrackMethod, detailed: bool) -> u64 {
    env.clip_key() ^ (method as u64).wrapping_mul(0x9E37) ^ (detailed as u64).wrapping_mul(0x51_7CC1)
}

/// The cached analysis of the clip `env` describes, if it was analysed already. Rendering only
/// reads the cache: applying Warp Stabilizer never starts an analysis on its own.
pub fn cached_stabilizer_path(env: &dyn FxEnv, method: TrackMethod, detailed: bool) -> Option<Arc<StabilizerPath>> {
    path_cache().lock().ok().and_then(|c| c.get(&path_key(env, method, detailed)).cloned())
}

/// Most steps a stored analysis may hold: the live analysis caps its frames at this too.
const MAX_ANALYSIS_FRAMES: usize = 20_000;

/// Longest `steps` text worth decoding: base64 of the most steps an analysis may hold.
const MAX_STEPS_TEXT: usize = (MAX_ANALYSIS_FRAMES * 16).div_ceil(3) * 4 + 8;

/// Frames of a clip `clip_seconds` long at `fps`, as an analysis counts them.
fn analysis_frames(clip_seconds: f64, fps: f64) -> usize {
    ((clip_seconds * fps.max(1.0)).round() as usize).clamp(1, MAX_ANALYSIS_FRAMES)
}

/// The decoded steps of a stored analysis, if it can be used for the clip `clip_key` with this
/// method, at the sequence frame rate `seq_fps`, for a clip `clip_seconds` long. A stored analysis
/// is untrusted (project files, imported timelines): a bad size, count or value is refused.
fn usable_steps(a: &StabilizerAnalysis, clip_key: u64, method: TrackMethod, detailed: bool, seq_fps: f64, clip_seconds: f64) -> Option<Vec<[f32; 4]>> {
    if a.clip != clip_key || a.method != method || a.detailed != detailed {
        return None;
    }
    // The analysis samples at the sequence rate, but never below 1 fps (a 0.5 fps sequence is
    // analysed at 1 fps); validate against the same rule used to produce it.
    let sampling_fps = seq_fps.max(1.0);
    if !a.fps.is_finite() || a.fps <= 0.0 || (a.fps - sampling_fps).abs() > 1e-3 || !(1..=16_384).contains(&a.width) || !(1..=16_384).contains(&a.height) {
        return None;
    }
    if a.steps.len() > MAX_STEPS_TEXT {
        return None;
    }
    let packed = filmcraft_project::effect::unpack_steps(&a.steps)?;
    if packed.len() + 1 > MAX_ANALYSIS_FRAMES || (packed.len() + 1).abs_diff(analysis_frames(clip_seconds, a.fps)) > 1 {
        return None;
    }
    let (maxx, maxy) = (4.0 * a.width as f32, 4.0 * a.height as f32);
    let sane = |p: &[f32; 4]| {
        p.iter().all(|v| v.is_finite()) && p[0].abs() <= maxx && p[1].abs() <= maxy && p[2].abs() <= std::f32::consts::PI && p[3].abs() <= 8f32.ln()
    };
    if !packed.iter().all(sane) {
        return None;
    }
    // A cumulative path must stay finite: individually allowed steps can still overflow when
    // composed, and a non-finite transform would reach the image warp.
    let mut cum = Affine::IDENTITY;
    for p in &packed {
        cum = compose([p[0] as f64, p[1] as f64, p[2] as f64, p[3] as f64]).then_apply(&cum);
        if !(cum.a.is_finite() && cum.b.is_finite() && cum.c.is_finite() && cum.d.is_finite() && cum.e.is_finite() && cum.f.is_finite())
            || decompose(&cum).iter().any(|v| !v.is_finite())
        {
            return None;
        }
    }
    Some(packed)
}

/// Whether `a` is an analysis the renderer will use for the clip `clip_key` (a clip `clip_seconds`
/// long in a sequence at `seq_fps`) with this tracking method: the one test behind the Stabilize
/// flag (the engine) and rendering ([`stored_stabilizer_path`]).
pub fn analysis_usable(a: &StabilizerAnalysis, clip_key: u64, method: TrackMethod, detailed: bool, seq_fps: f64, clip_seconds: f64) -> bool {
    usable_steps(a, clip_key, method, detailed, seq_fps, clip_seconds).is_some()
}

/// Path key, packed-step identity, analysis rate and size, and the sequence rate and clip length
/// that validated it: separate equality-checked fields, not a XOR that can cancel out.
type StoredKey = (u64, u64, u64, u64, u64, u64, u64);
type StoredCache = Mutex<HashMap<StoredKey, Arc<StabilizerPath>>>;

/// Identity of a packed `steps` string, memoised per allocation: a frame lookup does not rehash a
/// long analysis, but a string whose contents were changed after packing still gets a new identity
/// (the cheap prefix/suffix in the key catches it) instead of matching a cached valid path.
type IdentityMemo = Mutex<HashMap<(usize, usize, u64, u64), u64>>;
fn identity_memo() -> &'static IdentityMemo {
    static C: OnceLock<IdentityMemo> = OnceLock::new();
    C.get_or_init(Default::default)
}
fn word(bytes: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    let n = bytes.len().min(8);
    b[..n].copy_from_slice(&bytes[..n]);
    u64::from_le_bytes(b)
}
fn packed_identity(a: &StabilizerAnalysis) -> u64 {
    let steps = &a.steps;
    // Short analyses are cheap to hash outright, and doing so catches a string edited after it was
    // packed (the identity field then no longer describes it). Long ones are memoised: that is
    // where rehashing hundreds of kilobytes per frame was measured.
    if steps.len() <= 8 * 1024 {
        return filmcraft_project::effect::steps_identity(steps);
    }
    let k = (steps.as_ptr() as usize, steps.len(), word(steps.as_bytes()), word(&steps.as_bytes()[steps.len().saturating_sub(8)..]));
    if let Ok(m) = identity_memo().lock()
        && let Some(h) = m.get(&k)
    {
        return *h;
    }
    let h = filmcraft_project::effect::steps_identity(steps);
    if let Ok(mut m) = identity_memo().lock() {
        if m.len() > 128 {
            m.clear();
        }
        m.insert(k, h);
    }
    h
}
fn stored_cache() -> &'static StoredCache {
    static C: OnceLock<StoredCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The analysis saved in the project for `e`, if it still matches the clip `env` describes and the
/// current tracking method. This is what keeps a stabilised clip stabilised after reopening the
/// project (or on another computer) without pressing Stabilize again. The project's analysis is
/// the only one rendering uses (an undone Stabilize renders unstabilized); the decoded path is
/// remembered by the analysis's own content, so it is not decoded again for every frame.
pub fn stored_stabilizer_path(env: &dyn FxEnv, e: &EffectInstance, method: TrackMethod, detailed: bool) -> Option<Arc<StabilizerPath>> {
    let a = e.analysis.as_ref()?;
    let ck = env.clip_key();
    if a.clip != ck || a.method != method || a.detailed != detailed || a.steps.len() > MAX_STEPS_TEXT {
        return None;
    }
    // Memoised per allocation: no rehash on every frame, but a packed string whose contents no
    // longer match what was analysed still gets a different identity.
    let content = packed_identity(a);
    let key: StoredKey =
        (path_key(env, method, detailed), content, a.fps.to_bits(), a.width as u64, a.height as u64, env.frame_rate().to_bits(), env.clip_seconds().to_bits());
    if let Some(p) = stored_cache().lock().ok().and_then(|c| c.get(&key).cloned()) {
        return Some(p);
    }
    let packed = usable_steps(a, ck, method, detailed, env.frame_rate(), env.clip_seconds())?;
    let steps: Vec<Affine> = packed.into_iter().map(|p| compose([p[0] as f64, p[1] as f64, p[2] as f64, p[3] as f64])).collect();
    let path = Arc::new(StabilizerPath { w: a.width as usize, h: a.height as usize, steps, fps: a.fps });
    if let Ok(mut c) = stored_cache().lock() {
        if c.len() > 64 {
            c.clear();
        }
        c.insert(key, path.clone());
    }
    Some(path)
}

/// Analyse the clip `env` describes, or fetch its cached analysis. This is the explicit analysis
/// the Stabilize button runs (in the background); rendering uses [`cached_stabilizer_path`].
/// Resident frame slots live in one ring per frame size shared by the whole process: only one
/// analysis at a time may hold resident handles, or a second analysis of the same grid would wrap
/// the ring under the first one's handles.
#[cfg(not(target_arch = "wasm32"))]
static RESIDENT_ANALYSIS: Mutex<()> = Mutex::new(());

/// Prepare workers of the desktop analysis pipeline: one per eight logical CPUs, at least two and
/// at most four; `FILMCRAFT_STAB_PREPARE=1..=4` overrides it.
#[cfg(not(target_arch = "wasm32"))]
fn prepare_threads() -> usize {
    std::env::var("FILMCRAFT_STAB_PREPARE")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n| (1..=4).contains(n))
        .unwrap_or_else(|| (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2) / 8).clamp(2, 4))
}

/// Desktop analysis pipeline, used when the GPU block stages are installed. One decode thread
/// (outside the pair pool) reads the frames in order and hands them to the prepare workers; the
/// prepared frames land in a map by frame index at most `FILMCRAFT_STAB_AHEAD` blocks (default 2)
/// ahead of the tracking, with backpressure by frame index (the frame the tracking needs next is
/// never held back by later ones). The tracking takes a block when all its frames are ready and
/// runs the pair stages while the next frames are already decoded and prepared. `None` when no
/// frame could be read or the analysis was cancelled. The resident frame ring holds the tracked
/// block (17 frames), two blocks of prepared frames (32) and the prepares in flight (up to 4).
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn pipeline_steps(
    n: usize,
    block: usize,
    decode: impl Fn(usize) -> Option<Image> + Sync,
    prepare: impl Fn(Image) -> Prepared + Sync,
    step: impl Fn(&[(&Prepared, &Prepared)], (usize, usize)) -> Option<Vec<Affine>> + Sync,
    cancelled: impl Fn() -> bool + Sync,
    on_frame: Option<&(dyn Fn(usize) + Sync)>,
) -> Option<(Vec<Affine>, (usize, usize))> {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    let block = block.max(1);
    let ahead: usize = std::env::var("FILMCRAFT_STAB_AHEAD").ok().and_then(|v| v.parse().ok()).filter(|n| (1..=2).contains(n)).unwrap_or(2);
    let max_ready = block * ahead;
    let workers = prepare_threads();
    let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, Option<Image>)>(workers + 2);
    let rx = Mutex::new(rx);
    let ready: Mutex<BTreeMap<usize, Option<Prepared>>> = Mutex::new(BTreeMap::new());
    let space = Condvar::new();
    let got = Condvar::new();
    let stop = AtomicBool::new(false);
    let done = AtomicUsize::new(0);
    let consumed = AtomicUsize::new(0);
    struct StopGuard<'a> {
        stop: &'a AtomicBool,
        space: &'a Condvar,
        got: &'a Condvar,
        ready: &'a Mutex<BTreeMap<usize, Option<Prepared>>>,
    }
    impl Drop for StopGuard<'_> {
        fn drop(&mut self) {
            // set `stop` under the ready lock: a prepare worker checks it while holding that lock
            // and then waits on `space` atomically, so the wake-up cannot be lost
            {
                let _g = self.ready.lock().unwrap_or_else(|e| e.into_inner());
                self.stop.store(true, Ordering::Relaxed);
            }
            self.space.notify_all();
            self.got.notify_all();
        }
    }
    let prep = &prepare;
    let dec = &decode;
    // the cancellation flag lives on the coordinator's thread: carry it into the workers and the
    // decoder, as `chunked_steps_with` does for its pool workers
    let cancel_context = filmcraft_media::cancel::Context::current();
    std::thread::scope(|scope| {
        let _guard = StopGuard { stop: &stop, space: &space, got: &got, ready: &ready };
        for _ in 0..workers {
            scope.spawn(|| {
                let context = cancel_context.clone();
                context.run(|| {
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let msg = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        let Ok((idx, raw)) = msg else { break };
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let prepared = raw.map(prep);
                        let mut g = ready.lock().unwrap_or_else(|e| e.into_inner());
                        while idx >= consumed.load(Ordering::Relaxed) + max_ready && !stop.load(Ordering::Relaxed) {
                            g = space.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        g.insert(idx, prepared);
                        got.notify_all();
                    }
                    // completion is published under the ready lock so the coordinator, which
                    // checks `done` under that lock before waiting on `got`, cannot miss it
                    {
                        let _g = ready.lock().unwrap_or_else(|e| e.into_inner());
                        done.fetch_add(1, Ordering::Relaxed);
                        got.notify_all();
                    }
                });
            });
        }
        // the decode loop: a thread of its own, outside the analysis pool (D1, §7.20): it runs
        // ahead of the tracking and stops only when cancelled, done or the workers are gone
        scope.spawn(|| {
            let context = cancel_context.clone();
            context.run(|| {
                'decode: for k in 0..n {
                    if stop.load(Ordering::Relaxed) || cancelled() {
                        break;
                    }
                    let frame = dec(k);
                    if frame.is_some()
                        && let Some(cb) = on_frame
                    {
                        cb(k);
                    }
                    // never block on a full channel while shutting down: a coordinator that
                    // returns early sets `stop`, and this loop notices it within a millisecond
                    let mut pending = (k, frame);
                    loop {
                        if stop.load(Ordering::Relaxed) || cancelled() {
                            break 'decode;
                        }
                        match tx.try_send(pending) {
                            Ok(()) => break,
                            Err(std::sync::mpsc::TrySendError::Full(msg)) => {
                                pending = msg;
                                std::thread::sleep(std::time::Duration::from_millis(1));
                            }
                            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break 'decode,
                        }
                    }
                }
                drop(tx);
            });
        });
        let mut steps = Vec::with_capacity(n.saturating_sub(1));
        let mut dims = None;
        let mut carried: Option<Option<Prepared>> = None;
        let mut next = 0usize;
        while next < n {
            if cancelled() {
                return None;
            }
            let cnt = block.min(n - next);
            let mut g = ready.lock().unwrap_or_else(|e| e.into_inner());
            let prefix = loop {
                let prefix = (0..cnt).take_while(|i| g.contains_key(&(next + i))).count();
                if prefix == cnt || done.load(Ordering::Relaxed) == workers {
                    break prefix;
                }
                g = got.wait(g).unwrap_or_else(|e| e.into_inner());
            };
            if prefix == 0 {
                return None;
            }
            let short = prefix < cnt;
            let end = next + prefix;
            let mut frames: Vec<Option<Prepared>> = Vec::with_capacity(prefix + 1);
            frames.extend(carried.take());
            for i in 0..prefix {
                frames.push(g.remove(&(next + i)).flatten());
            }
            // the block is being tracked now: the workers may prepare up to `max_ready` frames
            // after it (two blocks ahead: the decoder never waits for the tracking). The store is
            // under the ready lock, so a worker checking the predicate cannot miss it and sleep.
            consumed.store(end, Ordering::Relaxed);
            drop(g);
            space.notify_all();
            if dims.is_none() {
                dims = frames.iter().flatten().next().map(|p| p.size());
            }
            let mut idx: Vec<usize> = Vec::new();
            let mut refs: Vec<(&Prepared, &Prepared)> = Vec::new();
            for i in 0..frames.len().saturating_sub(1) {
                if let (Some(Some(a)), Some(Some(b))) = (frames.get(i), frames.get(i + 1))
                    && a.size() == b.size()
                {
                    idx.push(i);
                    refs.push((a, b));
                }
            }
            let mut out = vec![Affine::IDENTITY; frames.len().saturating_sub(1)];
            if !refs.is_empty() && dims.is_some() {
                let steps = step(&refs, dims.unwrap_or((0, 0)))?;
                for (k, i) in idx.into_iter().enumerate() {
                    if let Some(v) = steps.get(k) {
                        out[i] = *v;
                    }
                }
            }
            steps.extend(out);
            carried = frames.pop();
            next = end;
            if short {
                return None;
            }
        }
        Some((steps, dims?))
    })
}

pub fn stabilizer_path(env: &dyn FxEnv, now: f64, method: TrackMethod, detailed: bool) -> Option<Arc<StabilizerPath>> {
    stabilizer_path_with(env, now, method, detailed, None)
}

/// [`stabilizer_path`], calling `on_frame` with the frame number as each analysed frame is done.
pub fn stabilizer_path_with(
    env: &dyn FxEnv,
    now: f64,
    method: TrackMethod,
    detailed: bool,
    on_frame: Option<&(dyn Fn(usize) + Sync)>,
) -> Option<Arc<StabilizerPath>> {
    // an explicit analysis never reads the cache: the clip may have changed on disk
    let key = path_key(env, method, detailed);
    let fps = env.frame_rate().max(1.0);
    let n = analysis_frames(env.clip_seconds(), fps);
    let src_w = env.source_size().0.max(1) as f32;
    let target_w = if detailed { 960.0 } else { 480.0 };
    let scale = (target_w / src_w).min(1.0);
    // A few frames at a time: holding the pyramid of every frame of a long clip (a 10-minute clip
    // at 30 fps is 18,000 of them) took tens of gigabytes and ended the process (#1381).
    #[cfg(not(target_arch = "wasm32"))]
    let gpu_blocks =
        crate::stab_gpu::get().is_some_and(|g| g.lk_block.is_some() && g.features_block.is_some() && g.refine_block.is_some() && g.resident_frame.is_some());
    #[cfg(not(target_arch = "wasm32"))]
    let piped = gpu_blocks.then(|| {
        // wait for the resident analysis without ignoring cancellation: a cancelled job must
        // return None promptly instead of sleeping behind the holder; poison is recovered as before
        let _resident = loop {
            if filmcraft_media::cancel::cancelled() {
                return None;
            }
            match RESIDENT_ANALYSIS.try_lock() {
                Ok(g) => break g,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        };
        // 16-frame blocks: the GPU block stages hold at most one carried frame plus the block
        // (LK_BLOCK_FRAMES = 18) and three stages share one frame upload per block
        let r = pipeline_steps(
            n,
            16,
            |k| {
                use std::sync::atomic::Ordering::Relaxed;
                let td = crate::track::prof::start();
                let f = env.source_frame(k as f64 / fps - now, scale).filter(|f| f.w > 0 && f.h > 0);
                crate::track::prof::add(&crate::track::prof::DECODE_NS, td);
                if f.is_some() && crate::track::prof::on() {
                    crate::track::prof::FRAMES.fetch_add(1, Relaxed);
                }
                f
            },
            |f: Image| {
                use std::sync::atomic::Ordering::Relaxed;
                let tg = crate::track::prof::start();
                let g = gray_of(&f);
                crate::track::prof::add(&crate::track::prof::GRAY_NS, tg);
                if crate::track::prof::on() {
                    crate::track::prof::GRID.store(((g.w as u64) << 32) | g.h as u64, Relaxed);
                }
                let gpu = crate::stab_gpu::get();
                let t = crate::track::prof::start();
                if let Some(gpu) = gpu
                    && let Some(prep) = gpu.resident_frame
                    && let Some(id) = prep(&g)
                {
                    crate::track::prof::add(&crate::track::prof::PREFILTER_NS, t);
                    return Prepared::resident(id, g.w, g.h);
                }
                let s = gpu.and_then(|gpu| (gpu.smooth_gray)(&g)).unwrap_or_else(|| smooth_gray(&g));
                crate::track::prof::add(&crate::track::prof::PREFILTER_NS, t);
                if gpu.is_some_and(|gpu| gpu.lk_block.is_some()) { Prepared::flat(s) } else { Prepared::new(s) }
            },
            |pairs: &[(&Prepared, &Prepared)], (w, h)| {
                let m = 8.0;
                let region = [Vec2::new(m, m), Vec2::new(w as f64 - m, m), Vec2::new(w as f64 - m, h as f64 - m), Vec2::new(m, h as f64 - m)];
                crate::track::track_block(pairs, &region, method)
            },
            filmcraft_media::cancel::cancelled,
            on_frame,
        );
        // the resident analysis is over (completed, cancelled or refused): drop its handles so
        // the grids become evictable and the id metadata does not accumulate across clips
        if let Some(gpu) = crate::stab_gpu::get()
            && let Some(rel) = gpu.release_resident
        {
            rel();
        }
        r
    });
    #[cfg(not(target_arch = "wasm32"))]
    let pipeline_result = piped.flatten();
    #[cfg(target_arch = "wasm32")]
    let pipeline_result: Option<(Vec<Affine>, (usize, usize))> = None;
    let (steps, (w, h)) = match pipeline_result {
        Some(finished) => finished,
        None => {
            #[cfg(not(target_arch = "wasm32"))]
            if gpu_blocks {
                // the GPU pipeline returns None only when cancelled or no frame could be read
                return None;
            }
            chunked_steps_with(
                n,
                ANALYSIS_BLOCK,
                |k| {
                    env.source_frame(k as f64 / fps - now, scale).filter(|f| f.w > 0 && f.h > 0).map(|f| {
                        let g = gray_of(&f);
                        let s = crate::stab_gpu::get().and_then(|gpu| (gpu.smooth_gray)(&g)).unwrap_or_else(|| smooth_gray(&g));
                        Prepared::new(s)
                    })
                },
                |p: &Prepared| p.size(),
                |a: &Prepared, b: &Prepared, (w, h)| {
                    let m = 8.0;
                    let region = [Vec2::new(m, m), Vec2::new(w as f64 - m, m), Vec2::new(w as f64 - m, h as f64 - m), Vec2::new(m, h as f64 - m)];
                    track_step(a, b, &region, method).map(|s| s.transform).unwrap_or(Affine::IDENTITY)
                },
                filmcraft_media::cancel::cancelled,
                on_frame,
            )?
        }
    };
    // A stop that arrived during the last block still has to win: do not publish its path.
    if filmcraft_media::cancel::cancelled() {
        return None;
    }
    let path = Arc::new(StabilizerPath { w, h, steps, fps });
    if let Ok(mut c) = path_cache().lock() {
        if c.len() > 64 {
            c.clear();
        }
        c.insert(key, path.clone());
    }
    Some(path)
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
    // Local linear regression (LOESS) with a Gaussian kernel: the weighted average alone is
    // biased where the window is cut short at a clip's first and last frames, which made the
    // correction ramp sharply over the opening frames (a visible kick / swing). Fitting a
    // line to the window instead of a constant removes that edge bias while leaving the
    // interior of a smooth path practically as before.
    let loess = |sig: f64| -> Vec<[f64; 4]> {
        let r = (sig * 3.0).ceil() as isize;
        let inv2s2 = 1.0 / (2.0 * sig * sig);
        (0..n as isize)
            .map(|k| {
                let lo = (k - r).max(0);
                let hi = (k + r).min(n as isize - 1);
                let (mut s0, mut s1, mut s2) = (0.0f64, 0.0f64, 0.0f64);
                let mut t0 = [0.0f64; 4];
                let mut t1 = [0.0f64; 4];
                for i in lo..=hi {
                    let j = (i - k) as f64;
                    let w = (-(j * j) * inv2s2).exp();
                    let pp = params[i as usize];
                    s0 += w;
                    s1 += w * j;
                    s2 += w * j * j;
                    for c in 0..4 {
                        t0[c] += w * pp[c];
                        t1[c] += w * j * pp[c];
                    }
                }
                let det = s0 * s2 - s1 * s1;
                let mut out = [0.0f64; 4];
                if det.abs() > 1e-12 * s0 * s0 {
                    for c in 0..4 {
                        out[c] = (s2 * t0[c] - s1 * t1[c]) / det;
                    }
                } else {
                    for c in 0..4 {
                        out[c] = t0[c] / s0;
                    }
                }
                out
            })
            .collect()
    };
    let smoothed: Vec<[f64; 4]> = if no_motion {
        let mean = params.iter().fold([0.0; 4], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2], a[3] + p[3]]).map(|v| v / n as f64);
        vec![mean; n]
    } else {
        // the loop below runs 6 sigma + 1 times per frame: a project-supplied radius must not size it
        // a NaN smoothness falls back to the minimum (`clamp` would pass the NaN on)
        let sigma = if smooth_frames.is_nan() { 0.01 } else { smooth_frames.clamp(0.01, MAX_SMOOTH_SIGMA) };
        loess(sigma)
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

/// Warp Stabilizer: see the module docs.
pub fn warp_stabilizer(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let Some(env) = cx.env else { return };
    // the Stabilize button analyses the clip (and sets this parameter); rendering only uses a
    // cached analysis and a parameter change clears the flag, so nothing is analysed here
    if !bv(e, "stabilize") {
        return;
    }
    let method = if chv(e, "method") == 0 { TrackMethod::Position } else { TrackMethod::PositionScaleRotation };
    let detailed = bv(e, "detailed");
    // only the analysis saved in the project is used (see `stored_stabilizer_path`)
    let Some(path) = stored_stabilizer_path(env, e, method, detailed) else { return };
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod pipeline_tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn img(k: usize) -> Image {
        let mut im = Image::new(8, 8);
        im.px[0] = k as f32;
        im
    }

    /// Out-of-order preparation (later frames finish first) still yields one identity step per
    /// pair, with the frame callbacks in decode order and the grid reported from the first frame.
    #[test]
    fn pipeline_steps_handles_out_of_order_preparation() {
        let n = 24usize;
        let seen = Mutex::new(Vec::new());
        let res = pipeline_steps(
            n,
            4,
            |k| Some(img(k)),
            |im: Image| {
                let k = im.px[0] as usize;
                std::thread::sleep(std::time::Duration::from_millis(((n - k) % 5) as u64));
                Prepared::new(Gray::new(im.w, im.h, vec![k as f32; im.w * im.h]))
            },
            |pairs, _| Some(vec![Affine::IDENTITY; pairs.len()]),
            || false,
            Some(&|k| seen.lock().unwrap().push(k)),
        );
        let (steps, dims) = res.expect("the pipeline completes");
        assert_eq!(steps.len(), n - 1);
        assert_eq!(dims, (8, 8));
        assert_eq!(*seen.lock().unwrap(), (0..n).collect::<Vec<_>>());
    }

    /// Cancellation while the ready map and the decode channel are under backpressure returns
    /// `None` and lets every worker and the decoder terminate (the scope joins before returning).
    #[test]
    fn pipeline_steps_cancels_while_backpressured() {
        let n = 400usize;
        let cancel = AtomicBool::new(false);
        let decoded = AtomicUsize::new(0);
        let started = std::time::Instant::now();
        let res = pipeline_steps(
            n,
            4,
            |_k| {
                let d = decoded.fetch_add(1, Ordering::Relaxed) + 1;
                if d >= 12 {
                    cancel.store(true, Ordering::Relaxed);
                }
                Some(img(0))
            },
            |im: Image| {
                std::thread::sleep(std::time::Duration::from_millis(2));
                Prepared::new(Gray::new(im.w, im.h, vec![0.0; im.w * im.h]))
            },
            |pairs, _| Some(vec![Affine::IDENTITY; pairs.len()]),
            || cancel.load(Ordering::Relaxed),
            None,
        );
        assert!(res.is_none(), "a cancelled pipeline returns None");
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "cancellation must stop the workers promptly");
    }
}
