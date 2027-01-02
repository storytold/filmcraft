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

/// The key of a clip's analyses in the process-wide caches: its place and range ([`FxEnv::clip_key`],
/// project-local) and the media it shows ([`FxEnv::source_key`]), so two projects whose clips share
/// ids and timing don't get each other's results.
fn analysis_key(env: &dyn FxEnv) -> u64 {
    (env.clip_key() ^ env.source_key()).wrapping_mul(0x0100_0000_01b3)
}

type ActiveCache = Mutex<HashMap<u64, [f64; 4]>>;
fn active_cache() -> &'static ActiveCache {
    static C: OnceLock<ActiveCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Frames of a clip looked at to find its black bars. Each one is a seek, slow on long-GOP media.
const BAR_SAMPLES: usize = 4;

/// The whole frame, as an [`active_picture`].
const WHOLE_FRAME: [f64; 4] = [0.0, 0.0, 1.0, 1.0];

/// The active picture of the clip `env` describes: its frame less the black bars of a letterboxed
/// or pillarboxed source, as fractions (x0, y0, x1, y1). Bars are rows (or columns) at both edges,
/// of about the same size, that stay black (below 24 / 255 in sRGB, as video black and its noise
/// are) in every one of a few frames sampled over the clip's media. A dark sky on one side is not
/// a bar. Bars belong to the media, so the frames are spread over the whole media and the result
/// is kept per media: moving, trimming or splitting the clip, or using the media again, doesn't
/// look again. A clip without media of its own (a nested sequence, a graphic) has no bars: nothing
/// would tell the cache that its content changed.
pub(super) fn active_picture(env: &dyn FxEnv) -> [f64; 4] {
    let media = env.source_key();
    if media == 0 {
        return WHOLE_FRAME;
    }
    if let Some(a) = active_cache().lock().ok().and_then(|c| c.get(&media).copied()) {
        return a;
    }
    let scale = (320.0 / env.source_size().0.max(1) as f32).min(1.0);
    let limit = filmcraft_color::srgb_to_linear(24.0 / 255.0);
    // the brightest value of each row and column over the samples
    let (mut rows, mut cols): (Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new());
    let mut all_read = true;
    for k in 0..BAR_SAMPLES {
        if filmcraft_media::cancel::cancelled() {
            all_read = false;
            break;
        }
        let at = (k as f64 + 0.5) / BAR_SAMPLES as f64;
        let Some(f) = env.media_frame(at, scale) else {
            all_read = false;
            continue;
        };
        if f.w == 0 || f.h == 0 || f.px.len() < f.w * f.h * 4 {
            all_read = false;
            continue;
        }
        // the first frame sets the size; an image sequence may hold frames of other sizes
        if rows.is_empty() {
            (rows, cols) = (vec![0.0; f.h], vec![0.0; f.w]);
        }
        let f = super::resize(f, cols.len(), rows.len());
        for (row, line) in rows.iter_mut().zip(f.px.chunks_exact(f.w * 4)) {
            for (col, &[r, g, b, _]) in cols.iter_mut().zip(line.as_chunks::<4>().0) {
                let v = r.max(g).max(b);
                *row = row.max(v);
                *col = col.max(v);
            }
        }
    }
    // A frame job that was cancelled (the preview moved on), or whose media bytes are still
    // loading (web), saw only some of the frames: its answer holds for that frame alone.
    let settled = all_read && !filmcraft_media::cancel::cancelled() && !filmcraft_media::pending::is_set();
    if rows.is_empty() {
        return WHOLE_FRAME;
    }
    // a pair of bars of about one size, each under 40 % of the frame; one more row or column of
    // the picture is left out with them, for the one the analysis size blends with the bar
    let bars = |line: &[f32]| {
        let n = line.len();
        let lead = line.iter().take_while(|v| **v < limit).count();
        let trail = line.iter().rev().take_while(|v| **v < limit).count();
        let (a, b) = (lead.min(trail), lead.max(trail));
        if a == 0 || b - a > 2 + b / 8 || b * 5 > n * 2 || lead + trail + 2 >= n {
            return (0.0, 1.0);
        }
        ((lead + 1) as f64 / n as f64, 1.0 - (trail + 1) as f64 / n as f64)
    };
    let ((x0, x1), (y0, y1)) = (bars(&cols), bars(&rows));
    let a = [x0, y0, x1, y1];
    if !settled {
        return a;
    }
    if let Ok(mut c) = active_cache().lock() {
        if c.len() > 4096 {
            c.clear();
        }
        c.insert(media, a);
    }
    a
}

/// Auto Reframe: keeps the subject (a saliency centroid averaged over a time window set by the
/// Motion Preset) in a window of the target aspect, which Reframe Zoom narrows. On the sequence's
/// aspect, the layer covers the frame ([`super::reframes_to_sequence`]); one it leaves smaller than
/// the frame (a masked Auto Reframe) zooms inside itself to the frame's size. A chosen aspect
/// expects the clip placed so its centred window of that aspect fills the frame (Fill Frame does it).
/// With Crop Black Bars on (the default), the window stays inside the clip's [`active_picture`], so
/// a letterboxed source's bars don't show; off, it looks at no frames for them.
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
    // the window stays inside the active picture, zooming past a letterbox's or pillarbox's bars
    let area = match cx.env {
        Some(env) if bv(e, "crop_bars") => active_picture(env),
        _ => WHOLE_FRAME,
    };
    let (ax0, ay0, ax1, ay1) = (area[0] * lw, area[1] * lh, area[2] * lw, area[3] * lh);
    let (aw, ah) = (ax1 - ax0, ay1 - ay0);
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
            let (vw, vh) = ((x1 - x0) / z, (y1 - y0) / z);
            // and further, for that window to fit in the active picture
            let past = (vw / aw).max(vh / ah).max(1.0);
            (z * past, (vw / past, vh / past), ((x0 + x1) / 2.0, (y0 + y1) / 2.0))
        }
        None => {
            let z = zoom * (target.0 / aw).max(target.1 / ah).max(1.0);
            (z, ((target.0 / z).min(aw), (target.1 / z).min(ah)), (lw / 2.0, lh / 2.0))
        }
    };
    let (half, step) = [(1.0, 0.25), (0.5, 0.125), (0.15, 0.05)][chv(e, "preset").min(2) as usize];
    let subject = match cx.env {
        Some(env) => {
            let key = analysis_key(env);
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
    // `max` then `min`, not `clamp`: the bounds meet, and may cross by a rounding, when the window
    // is as wide as the active picture
    let sx = (subject.0 * lw + off.x).max(ax0 + vw / 2.0).min(ax1 - vw / 2.0);
    let sy = (subject.1 * lh + off.y).max(ay0 + vh / 2.0).min(ay1 - vh / 2.0);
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
    let (steps, (w, h)) = chunked_steps_with(
        n,
        ANALYSIS_BLOCK,
        |k| env.source_frame(k as f64 / fps - now, scale).map(|f| Prepared::new(gray_of(&f))),
        |p: &Prepared| (p.base().w, p.base().h),
        |a: &Prepared, b: &Prepared, (w, h)| {
            let m = 8.0;
            let region = [Vec2::new(m, m), Vec2::new(w as f64 - m, m), Vec2::new(w as f64 - m, h as f64 - m), Vec2::new(m, h as f64 - m)];
            track_step(a, b, &region, method).map(|s| s.transform).unwrap_or(Affine::IDENTITY)
        },
        filmcraft_media::cancel::cancelled,
        on_frame,
    )?;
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
