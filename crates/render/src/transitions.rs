//! Video transitions: combine the outgoing (A) and incoming (B) layers at progress `p` ∈ `[0,1]`.
//!
//! Every transition is procedural maths written for FilmCraft (no third-party artwork, no masks
//! or textures from other products). The folders follow Premiere 26's Effects panel (see
//! `filmcraft_project::vtransition`). Shared building blocks:
//!
//! - `Tx`: the inputs plus typed parameter access (defaults come from the definition, so older
//!   projects that lack a newer parameter still render).
//! - `paint`: evaluate a per-pixel function in parallel.
//! - `wipe::field_wipe`: shape wipes from a scalar field (iris, clock, star, linear…) with
//!   feather, border width/colour and anti-aliasing.
//! - [`cards`]: textured 3D quads under a perspective camera (flips, spins, cubes, folds).
//!
//! Contract (tested for every transition): `p = 0` is exactly the outgoing frame, `p = 1` exactly
//! the incoming frame, the output is finite and deterministic, and it changes continuously near
//! both ends. Push and Halftone Wipe also run in the GPU compositor's two-input stage. The
//! planner chooses the path for each frame (see `plan.rs`).
//!
//! Immersive (VR) transitions are flat approximations on the equirectangular frame: sampling wraps
//! horizontally and the iris uses great-circle distance, but there is no sphere re-projection.
//! Morph Cut morphs with dense optical flow ([`crate::flow`]) but has no face tracking, and the
//! Smart Tools / Text transitions are procedural stand-ins (no content analysis, no typed text).

use std::ops::RangeInclusive;

use filmcraft_project::{EffectInstance, ParamValue};
use filmcraft_time::Tick;
use rayon::prelude::*;

use crate::image::Image;

pub mod cards;
mod dissolve;
mod grunge;
mod legacy;
mod lights;
mod mosaic;
mod motion;
mod special;
pub mod wipe;

#[cfg(test)]
mod tests;

/// Sample the seeded pattern at the first frame of each hold. The two
/// moving sources are still decoded at the actual playhead time.
pub(crate) fn flicker_progress(tr: &filmcraft_project::Transition, t: Tick, frame: Tick) -> f32 {
    let hold = tr.effect.f64_at("hold_frames", Tick::ZERO).round().clamp(1.0, 10.0) as i64;
    let elapsed = (t - tr.start).0;
    if hold <= 1 || frame.0 <= 0 || elapsed <= 0 || elapsed >= tr.duration.0 {
        return tr.progress(t) as f32;
    }
    let block = frame.0.saturating_mul(hold);
    tr.progress(tr.start + Tick(elapsed - elapsed % block)) as f32
}

/// Only the seeded pattern holds. Endpoints and envelopes follow live time. The transition's length in frames of
/// `frame` is its motion blur's shutter (see [`apply_framed`]).
pub(crate) fn apply_timed(tr: &filmcraft_project::Transition, a: &Image, b: &Image, t: Tick, frame: Tick, scale: f32) -> Image {
    let p = tr.progress(t) as f32;
    let pattern = (tr.effect.effect == "flicker").then(|| flicker_progress(tr, t, frame));
    let frames = (frame.0 > 0 && tr.duration.0 > 0).then_some((tr.duration.0 as f64 / frame.0 as f64) as f32);
    // Play both clocks backwards and swap inputs so the cut still goes from A to B.
    if tr.reverse {
        apply_with_pattern(&tr.effect, b, a, 1.0 - p, pattern.map(|v| 1.0 - v), scale, frames)
    } else {
        apply_with_pattern(&tr.effect, a, b, p, pattern, scale, frames)
    }
}

/// Render transition `e` at progress `p` (full-resolution parameters).
pub fn apply(e: &EffectInstance, a: &Image, b: &Image, p: f32) -> Image {
    apply_scaled(e, a, b, p, 1.0)
}

/// Render transition `e` at progress `p`; `scale` converts pixel parameters (border width, blur
/// length, centre) from sequence pixels to working-image pixels (½ for half-resolution playback).
pub fn apply_scaled(e: &EffectInstance, a: &Image, b: &Image, p: f32, scale: f32) -> Image {
    apply_with_pattern(e, a, b, p, None, scale, None)
}

/// Most motion-blur samples one frame takes.
pub const MAX_BLUR_SAMPLES: usize = 192;

/// Motion-blur samples for a move of `pixels` while the shutter is open: one a pixel, so the
/// samples read as one smear and not as copies of the picture.
pub(crate) fn samples_for(pixels: f32) -> usize {
    if !pixels.is_finite() {
        return MAX_BLUR_SAMPLES;
    }
    (pixels.max(0.0).ceil() as usize).saturating_add(1).clamp(2, MAX_BLUR_SAMPLES)
}

/// Spread each pixel of `img`, the mean of a move's samples, over the way the picture goes between two of them:
/// `gap(x, y)`, in pixels at that pixel's centre. Where the samples are capped and land over a pixel apart, this fills
/// the space between them, so a fine pattern averages out and a thin line leaves no gaps, at a cost of one tap a pixel
/// of the gap. It is a box of that length (the trapezoid rule over taps at most a pixel apart). A gap of a pixel or
/// less is left alone.
pub fn smear(img: &Image, gap: impl Fn(f32, f32) -> (f32, f32) + Sync) -> Image {
    let mut out = img.clone();
    // a 0 x 0 picture (one that could not be made) has no rows, and rows of no width cannot be asked for
    out.px.par_chunks_mut(img.w.max(1) * 4).enumerate().for_each(|(y, row)| {
        for (x, px) in row.chunks_mut(4).enumerate() {
            let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
            let (gx, gy) = gap(cx, cy);
            let length = gx.hypot(gy);
            if !length.is_finite() || length <= 1.0 {
                continue;
            }
            let pieces = (length.ceil() as usize).min(MAX_BLUR_SAMPLES);
            let mut sum = [0.0f32; 4];
            for j in 0..=pieces {
                let k = j as f32 / pieces as f32 - 0.5;
                let weight = if j == 0 || j == pieces { 0.5 } else { 1.0 };
                let v = img.sample_bilinear_clamped(cx + gx * k, cy + gy * k);
                for c in 0..4 {
                    sum[c] += v[c] * weight;
                }
            }
            for c in 0..4 {
                px[c] = sum[c] / pieces as f32;
            }
        }
    });
    out
}

/// The pieces a shutter is cut into to find how fast the picture moves in it.
pub(crate) const SHUTTER_PIECES: usize = 8;

/// The pixels a move covers over a whole shutter at the speed of its fastest piece. The samples are spread evenly
/// over time, so it is this, not the path's length, that keeps them a pixel apart where the speed changes. `at`
/// gives the positions of the same points at a share of the shutter, 0 (open) to 1 (close); `None` where they
/// cannot be compared.
pub(crate) fn peak_travel(at: impl Fn(f32) -> Option<Vec<(f32, f32)>>) -> Option<f32> {
    let mut from = at(0.0)?;
    let mut fastest = 0.0f32;
    for i in 1..=SHUTTER_PIECES {
        let to = at(i as f32 / SHUTTER_PIECES as f32)?;
        if to.len() != from.len() {
            return None;
        }
        fastest = from.iter().zip(&to).map(|(a, b)| (b.0 - a.0).hypot(b.1 - a.1)).fold(fastest, f32::max);
        from = to;
    }
    Some(fastest * SHUTTER_PIECES as f32)
}

/// Render transition `e` at progress `p`, as [`apply_scaled`]. `frames` is the transition's length
/// in sequence frames: with it, Motion Blur is a shutter angle (50 % = 180°, half a frame) and
/// the samples follow the distance moved; without it, a share of the transition as before.
pub fn apply_framed(e: &EffectInstance, a: &Image, b: &Image, p: f32, scale: f32, frames: Option<f32>) -> Image {
    apply_with_pattern(e, a, b, p, None, scale, frames)
}

fn apply_with_pattern(e: &EffectInstance, a: &Image, b: &Image, p: f32, pattern: Option<f32>, scale: f32, frames: Option<f32>) -> Image {
    let p = if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 };
    if a.w == 0 || a.h == 0 || (a.w, a.h) != (b.w, b.h) {
        return if p < 0.5 { a.clone() } else { b.clone() };
    }
    let mut t = Tx::new(e, a, b, p, scale, frames);
    // A partial Clock sweep can start or end with both shots in view.
    if e.effect == "clock_wipe_legacy" {
        let start = t.frac("start").clamp(0.0, 1.0);
        let end = t.frac("end").clamp(0.0, 1.0);
        t.p = start + p * (end - start);
    }
    if t.p <= 0.0 {
        return a.clone();
    }
    if t.p >= 1.0 {
        return b.clone();
    }
    if let Some(img) = legacy::apply(&t) {
        return img;
    }
    let id = e.effect.as_str();
    dissolve::apply(id, &t)
        .or_else(|| wipe::apply(id, &t))
        .or_else(|| motion::apply(id, &t))
        .or_else(|| lights::apply(id, &t))
        .or_else(|| grunge::apply(id, &t, pattern.unwrap_or(p)))
        .or_else(|| special::apply(id, &t))
        .unwrap_or_else(|| paint(t.w, t.h, |x, y| mix(t.sa(x, y), t.sb(x, y), p)))
}

/// Motion blur for a transition that moves the points `at` tracks (their positions in pixels at a
/// progress): a real shutter with one sample a pixel of their fastest move where the length is
/// known, the share `max` of the transition as before where it is not.
pub(crate) fn shutter_along(t: &Tx, max: f32, at: impl Fn(f32) -> Vec<(f32, f32)>) -> (f32, usize) {
    let mb = t.frac("motion_blur").clamp(0.0, 1.0);
    if mb <= 0.0 {
        return (0.0, 1);
    }
    let Some(frames) = t.frames else {
        return untimed_shutter(mb, max);
    };
    let sh = shutter_time(mb, frames);
    let travel = peak_travel(|k| Some(at((t.p + (k - 0.5) * sh).clamp(0.0, 1.0))));
    (sh, samples_for(travel.unwrap_or(0.0)))
}

/// The motion blur a transition takes at `t`: (shutter in progress units, samples).
pub(crate) fn blur_at(t: &Tx) -> (f32, usize) {
    match t.e.effect.as_str() {
        "push" => push_shutter(t.e, t.p, t.frames, t.wf, t.hf),
        "film_roll" => motion::film_roll_blur(t),
        // one picture blurred along the roll, not a shutter
        "roll_3d" => (0.0, 1),
        "plateau_wipe" if !(filmcraft_project::vtransition::plateau_lift(t.e) && t.flag("blur_enabled")) => (0.0, 1),
        "slice" => motion::slice_blur(t),
        "earthquake" => grunge::earthquake_blur(t),
        "block_motion" => motion::block_motion_blur(t),
        "motion_camera" => motion::motion_camera_blur(t),
        _ if t.e.def().is_some_and(|d| d.param("motion_blur").is_some()) => shutter(t, 0.1),
        _ => (0.0, 1),
    }
}

/// The most motion-blur samples a transition of `frames` takes in a `w` × `h` frame, for cost
/// estimates.
pub fn peak_blur_samples(e: &EffectInstance, frames: Option<f32>, w: usize, h: usize) -> usize {
    let blank = Image::new(0, 0);
    let at = |p: f32| blur_at(&Tx { w, h, wf: w as f32, hf: h as f32, ..Tx::new(e, &blank, &blank, p, 1.0, frames) }).1;
    [0.1, 0.3, 0.5, 0.7, 0.9].into_iter().map(at).max().unwrap_or(1)
}

/// Audio crossfade gains (out, in) for progress p.
pub fn audio_gains(kind: &str, p: f32) -> (f32, f32) {
    match kind {
        "constant_gain" => (1.0 - p, p),
        "exponential_fade" => ((1.0 - p).powi(3), 1.0 - (1.0 - p).powi(3)),
        _ => ((p * std::f32::consts::FRAC_PI_2).cos(), (p * std::f32::consts::FRAC_PI_2).sin()),
    }
}

// ---------------------------------------------------------------------------------------------
// Inputs and parameters

/// One transition evaluation: the effect, both layers, progress and the pixel scale.
pub(crate) struct Tx<'a> {
    pub e: &'a EffectInstance,
    pub a: &'a Image,
    pub b: &'a Image,
    pub p: f32,
    pub w: usize,
    pub h: usize,
    pub wf: f32,
    pub hf: f32,
    pub scale: f32,
    /// The transition's length in sequence frames, where the caller knows it.
    pub frames: Option<f32>,
}

impl<'a> Tx<'a> {
    pub(crate) fn new(e: &'a EffectInstance, a: &'a Image, b: &'a Image, p: f32, scale: f32, frames: Option<f32>) -> Self {
        Tx {
            e,
            a,
            b,
            p,
            w: a.w,
            h: a.h,
            wf: a.w as f32,
            hf: a.h as f32,
            scale: if scale.is_finite() && scale > 0.0 { scale } else { 1.0 },
            frames: frames.filter(|f| f.is_finite() && *f > 0.0),
        }
    }
}

impl Tx<'_> {
    fn value(&self, id: &str) -> Option<ParamValue> {
        self.e.param(id).map(|p| p.value.clone()).or_else(|| self.e.def().and_then(|d| d.param(id)).map(|p| self.e.missing_value(p).clone()))
    }
    /// A float parameter (definition default if the instance lacks it).
    pub fn num(&self, id: &str) -> f32 {
        let v = self.e.f64_at(id, Tick::ZERO) as f32;
        if v.is_finite() { v } else { 0.0 }
    }
    /// A percentage parameter as 0..1.
    pub fn frac(&self, id: &str) -> f32 {
        self.num(id) / 100.0
    }
    /// A pixel-size parameter in working-image pixels.
    pub fn px(&self, id: &str) -> f32 {
        self.num(id).max(0.0) * self.scale
    }
    pub fn choice(&self, id: &str) -> u32 {
        match self.value(id) {
            Some(ParamValue::Choice(c)) => c,
            _ => 0,
        }
    }
    pub fn flag(&self, id: &str) -> bool {
        matches!(self.value(id), Some(ParamValue::Bool(true)))
    }
    /// A colour parameter as opaque linear-light RGBA (colour params are stored display-encoded).
    pub fn color(&self, id: &str) -> [f32; 4] {
        let c = match self.value(id) {
            Some(ParamValue::Color(c)) => c,
            _ => [1.0; 4],
        };
        let l = |v: f32| filmcraft_color::srgb_to_linear(v.clamp(0.0, 1.0));
        [l(c[0]), l(c[1]), l(c[2]), 1.0]
    }
    /// The `center` point in working pixels. Fall back per axis after conversion
    /// and scaling, since a finite project coordinate can overflow either step.
    pub fn center(&self) -> (f32, f32) {
        let v = match self.value("center") {
            Some(ParamValue::Vec2(v)) => v,
            _ => filmcraft_geom::Vec2::new(f64::NAN, f64::NAN),
        };
        let axis = |value: f64, extent: f32| {
            let px = value as f32 * self.scale;
            if px.is_finite() { px } else { extent / 2.0 }
        };
        (axis(v.x, self.wf), axis(v.y, self.hf))
    }
    pub fn seed(&self) -> u32 {
        self.num("seed").max(0.0) as u32
    }
    /// Unit motion vector of the `direction` param: the incoming clip enters *from* that side, so
    /// "From West" moves left → right (+x).
    pub fn dir(&self) -> (f32, f32) {
        match self.choice("direction") {
            0 => (0.0, 1.0),
            1 => (-1.0, 0.0),
            2 => (0.0, -1.0),
            _ => (1.0, 0.0),
        }
    }
    /// Frame extent along the direction of travel.
    pub fn travel(&self) -> f32 {
        let (dx, dy) = self.dir();
        (dx.abs() * self.wf + dy.abs() * self.hf).max(1.0)
    }
    /// Reference size for resolution-independent defaults (1 at 1080p height).
    pub fn unit(&self) -> f32 {
        self.hf / 1080.0
    }
    #[inline]
    pub fn sa(&self, x: f32, y: f32) -> [f32; 4] {
        self.a.sample_bilinear(x, y)
    }
    #[inline]
    pub fn sb(&self, x: f32, y: f32) -> [f32; 4] {
        self.b.sample_bilinear(x, y)
    }
    #[inline]
    pub fn sac(&self, x: f32, y: f32) -> [f32; 4] {
        self.a.sample_bilinear_clamped(x, y)
    }
    #[inline]
    pub fn sbc(&self, x: f32, y: f32) -> [f32; 4] {
        self.b.sample_bilinear_clamped(x, y)
    }
    /// Pixel of A / B at integer coordinates (fast path for unwarped reads).
    #[inline]
    pub fn pa(&self, x: f32, y: f32) -> [f32; 4] {
        self.a.get_clamped(x as isize, y as isize)
    }
    #[inline]
    pub fn pb(&self, x: f32, y: f32) -> [f32; 4] {
        self.b.get_clamped(x as isize, y as isize)
    }
}

// ---------------------------------------------------------------------------------------------
// Pixel helpers

/// Evaluate `f(x, y)` at every pixel centre (x, y in pixels, +0.5 centres), in parallel.
pub(crate) fn paint(w: usize, h: usize, f: impl Fn(f32, f32) -> [f32; 4] + Sync) -> Image {
    let mut out = Image::new(w, h);
    out.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        let fy = y as f32 + 0.5;
        for x in 0..w {
            let c = f(x as f32 + 0.5, fy);
            row[x * 4..x * 4 + 4].copy_from_slice(&c);
        }
    });
    out
}

#[inline]
pub(crate) fn mix(a: [f32; 4], b: [f32; 4], k: f32) -> [f32; 4] {
    [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k, a[3] + (b[3] - a[3]) * k]
}
/// Premultiplied `src` over `dst`.
#[inline]
pub(crate) fn over(dst: [f32; 4], src: [f32; 4]) -> [f32; 4] {
    let k = 1.0 - src[3];
    [src[0] + dst[0] * k, src[1] + dst[1] * k, src[2] + dst[2] * k, src[3] + dst[3] * k]
}
#[inline]
pub(crate) fn scale4(c: [f32; 4], k: f32) -> [f32; 4] {
    [c[0] * k, c[1] * k, c[2] * k, c[3] * k]
}
/// Add light `rgb × k` (keeps alpha at least as opaque as the light).
#[inline]
pub(crate) fn add_light(c: [f32; 4], rgb: [f32; 4], k: f32) -> [f32; 4] {
    [c[0] + rgb[0] * k, c[1] + rgb[1] * k, c[2] + rgb[2] * k, (c[3] + k.max(0.0)).min(1.0)]
}
#[inline]
pub(crate) fn luma(c: [f32; 4]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}
#[inline]
pub(crate) fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if e1 <= e0 {
        return if x < e0 { 0.0 } else { 1.0 };
    }
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
/// 0 at both ends, 1 at the midpoint (smooth).
#[inline]
pub(crate) fn bell(p: f32) -> f32 {
    let t = 4.0 * p * (1.0 - p);
    t * t * (3.0 - 2.0 * t)
}
/// The A→B mix weight for "distort out, distort in" transitions: switches around the midpoint.
#[inline]
pub(crate) fn mid_mix(p: f32) -> f32 {
    smoothstep(0.3, 0.7, p)
}
#[inline]
pub(crate) fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}
#[inline]
pub(crate) fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}
#[inline]
pub(crate) fn ease_in(t: f32) -> f32 {
    t.clamp(0.0, 1.0).powi(3)
}

/// Integer hash → [0, 1).
#[inline]
pub(crate) fn hash(x: i32, y: i32, s: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8DA6_B343) ^ (y as u32).wrapping_mul(0xD816_3841) ^ s.wrapping_mul(0xCB1A_B31F) ^ 0x9E37_79B9;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^= h >> 15;
    (h >> 8) as f32 / (1u32 << 24) as f32
}
/// Smooth value noise in [0, 1) with unit cell size.
pub(crate) fn vnoise(x: f32, y: f32, s: u32) -> f32 {
    let (xi, yi) = (x.floor(), y.floor());
    let (fx, fy) = (x - xi, y - yi);
    let (ux, uy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (i, j) = (xi as i32, yi as i32);
    let a = hash(i, j, s);
    let b = hash(i + 1, j, s);
    let c = hash(i, j + 1, s);
    let d = hash(i + 1, j + 1, s);
    let top = a + (b - a) * ux;
    let bot = c + (d - c) * ux;
    top + (bot - top) * uy
}
/// Fractal (4-octave) value noise in ~[0, 1).
pub(crate) fn fbm(x: f32, y: f32, s: u32) -> f32 {
    let (mut v, mut amp, mut f, mut norm) = (0.0, 0.5, 1.0, 0.0);
    for o in 0..4 {
        v += vnoise(x * f, y * f, s.wrapping_add(o * 101)) * amp;
        norm += amp;
        amp *= 0.5;
        f *= 2.03;
    }
    v / norm
}

/// Average of `n` samples of `img` along the segment centred on (x, y) with half-extent (dx, dy).
pub(crate) fn line_blur(img: &Image, x: f32, y: f32, dx: f32, dy: f32, n: usize) -> [f32; 4] {
    if n <= 1 || (dx.abs() + dy.abs()) < 0.5 {
        return img.sample_bilinear_clamped(x, y);
    }
    let mut acc = [0.0; 4];
    for i in 0..n {
        let t = i as f32 / (n - 1) as f32 * 2.0 - 1.0;
        let s = img.sample_bilinear_clamped(x + dx * t, y + dy * t);
        for k in 0..4 {
            acc[k] += s[k];
        }
    }
    scale4(acc, 1.0 / n as f32)
}
/// Zoom (radial streak) blur towards (cx, cy): samples between the pixel and `k` of the way to
/// the centre.
pub(crate) fn zoom_blur(img: &Image, x: f32, y: f32, cx: f32, cy: f32, k: f32, n: usize) -> [f32; 4] {
    let (dx, dy) = ((x - cx) * k * 0.5, (y - cy) * k * 0.5);
    line_blur(img, x - dx, y - dy, dx, dy, n)
}
/// Spin blur about (cx, cy) over `ang` radians (centred on the pixel).
pub(crate) fn spin_blur(img: &Image, x: f32, y: f32, cx: f32, cy: f32, ang: f32, n: usize) -> [f32; 4] {
    if n <= 1 || ang.abs() < 1e-4 {
        return img.sample_bilinear_clamped(x, y);
    }
    let (rx, ry) = (x - cx, y - cy);
    let mut acc = [0.0; 4];
    for i in 0..n {
        let a = (i as f32 / (n - 1) as f32 - 0.5) * ang;
        let (s, c) = a.sin_cos();
        let p = img.sample_bilinear_clamped(cx + rx * c - ry * s, cy + rx * s + ry * c);
        for k in 0..4 {
            acc[k] += p[k];
        }
    }
    scale4(acc, 1.0 / n as f32)
}
/// The sample offsets of a disc (bokeh-like) blur of radius `r` with `n` golden-angle samples
/// (empty: no blur), for [`disc_blur_with`]. They depend
/// only on `r` and `n`, so a frame works them out once instead of for every pixel (#1871: the
/// square root, sine and cosine of every sample of every pixel were most of a Lens Blur frame).
pub(crate) fn disc_offsets(r: f32, n: usize) -> Vec<(f32, f32)> {
    if r < 0.5 || n <= 1 {
        return Vec::new();
    }
    (0..n)
        .map(|i| {
            let rr = r * ((i as f32 + 0.5) / n as f32).sqrt();
            let a = i as f32 * 2.399_963;
            (rr * a.cos(), rr * a.sin())
        })
        .collect()
}

/// Disc (bokeh-like) blur at `(x, y)` with `n` golden-angle samples, their offsets from
/// [`disc_offsets`].
pub(crate) fn disc_blur_with(img: &Image, x: f32, y: f32, offsets: &[(f32, f32)]) -> [f32; 4] {
    if offsets.is_empty() {
        return img.sample_bilinear_clamped(x, y);
    }
    let mut acc = [0.0; 4];
    for &(dx, dy) in offsets {
        let p = img.sample_bilinear_clamped(x + dx, y + dy);
        for k in 0..4 {
            acc[k] += p[k];
        }
    }
    scale4(acc, 1.0 / offsets.len() as f32)
}
/// Sample count for a blur of extent `len` pixels: about one sample per 2 px, not capped. The
/// `*_frame` blurs take a count above [`MAX_TAPS`] as the sign to sample in two passes.
#[inline]
pub(crate) fn taps(len: f32) -> usize {
    ((len.abs() * 0.5).ceil() as usize).max(1)
}

/// Most samples one pixel of a blur transition takes in one pass. More taps than this would
/// cost too much per pixel, and capping the count spread the samples so far apart on a long blur
/// that thin detail repeated in stripes (#6334), so a longer blur samples the frame twice: a
/// sparse blur over the whole streak first, then a short dense one over that result, together
/// about one sample per pixel.
const MAX_TAPS: usize = 40;
/// Most samples each of the two passes takes, which bounds the cost of extreme settings.
const MAX_PASS_TAPS: usize = 64;

/// Split a blur of about `n` evenly spaced samples into two passes: `s` dense samples one step
/// apart and `m` sparse samples `s` steps apart, which together take `s × m` evenly spaced
/// samples. Returns `(s, m, step)`, `step` being the fraction of the whole extent between
/// neighbouring samples.
fn passes(n: f32) -> (usize, usize, f32) {
    let cap = (MAX_PASS_TAPS * MAX_PASS_TAPS) as f32;
    let n = if n.is_finite() { n.clamp(2.0, cap) } else { 2.0 };
    let s = (n.sqrt().ceil() as usize).clamp(1, MAX_PASS_TAPS);
    let m = ((n / s as f32).ceil() as usize).clamp(1, MAX_PASS_TAPS);
    (s, m, 1.0 / (s * m).saturating_sub(1).max(1) as f32)
}

/// Distance from (cx, cy) to the frame corner farthest from it.
fn farthest_corner(img: &Image, cx: f32, cy: f32) -> f32 {
    let (w, h) = (img.w as f32, img.h as f32);
    cx.abs().max((w - cx).abs()).hypot(cy.abs().max((h - cy).abs()))
}

/// The sparse first pass of a two-pass blur, kept over the frame plus a border as wide as the
/// dense second pass reaches. The first pass reads the source through the caller's whole sample
/// mapping and clamps only there, so near an edge the second pass reads first-pass values worked
/// out from the source rather than the already blurred edge pixels.
struct FirstPass<F> {
    img: Image,
    pad: f32,
    direct: F,
}

impl<F: Fn(f32, f32) -> [f32; 4] + Sync> FirstPass<F> {
    /// Work `direct` (the first pass at a point in frame pixels) out over a `w` × `h` frame plus
    /// `reach` pixels on each side.
    fn new(w: usize, h: usize, reach: f32, direct: F) -> Self {
        // one more pixel for the bilinear read; a border wider than the frame is worked out
        // directly where it is read instead of being stored
        let reach = if reach.is_finite() { reach.max(0.0) } else { 0.0 };
        let pad = (reach.ceil() + 1.0).min(w.max(h) as f32);
        let p = pad as usize;
        let img = paint(w + 2 * p, h + 2 * p, |x, y| direct(x - pad, y - pad));
        Self { img, pad, direct }
    }

    /// The first pass at (x, y) in frame pixels: read from the kept area, or worked out directly
    /// outside it (and everywhere if that area could not be allocated).
    fn at(&self, x: f32, y: f32) -> [f32; 4] {
        let (u, v) = (x + self.pad, y + self.pad);
        let inside = u >= 0.5 && v >= 0.5 && u <= self.img.w as f32 - 0.5 && v <= self.img.h as f32 - 0.5;
        if inside { self.img.sample_bilinear_clamped(u, v) } else { (self.direct)(x, y) }
    }
}

/// [`line_blur`] reading its samples through `sample`.
fn line_taps(x: f32, y: f32, dx: f32, dy: f32, n: usize, sample: impl Fn(f32, f32) -> [f32; 4]) -> [f32; 4] {
    if n <= 1 || (dx.abs() + dy.abs()) < 0.5 {
        return sample(x, y);
    }
    let mut acc = [0.0; 4];
    for i in 0..n {
        let t = i as f32 / (n - 1) as f32 * 2.0 - 1.0;
        let s = sample(x + dx * t, y + dy * t);
        for k in 0..4 {
            acc[k] += s[k];
        }
    }
    scale4(acc, 1.0 / n as f32)
}

/// [`line_blur`] of `img` with half-extent (dx, dy) and `n` samples, centred for each output
/// pixel on `at(x, y)`. Above [`MAX_TAPS`] it blurs in two passes about 1 px apart instead;
/// `at` must then be a shift, so that it commutes with the blur.
pub(crate) fn line_frame(img: &Image, dx: f32, dy: f32, n: usize, at: impl Fn(f32, f32) -> (f32, f32) + Sync) -> Image {
    if img.w == 0 || img.h == 0 {
        return img.clone();
    }
    if n <= MAX_TAPS {
        return paint(img.w, img.h, |x, y| {
            let (u, v) = at(x, y);
            line_blur(img, u, v, dx, dy, n)
        });
    }
    // the whole extent is 2 × the half-extent, at about one sample per pixel
    let (s, m, step) = passes(2.0 * dx.hypot(dy) + 1.0);
    // half-extents of the dense and the sparse pass as fractions of (dx, dy), whose extent is 2
    let (h1, h2) = ((s - 1) as f32 * step, ((m - 1) * s) as f32 * step);
    let first = FirstPass::new(img.w, img.h, dx.hypot(dy) * h1, |x, y| {
        let (u, v) = at(x, y);
        line_blur(img, u, v, dx * h2, dy * h2, m)
    });
    paint(img.w, img.h, |x, y| line_taps(x, y, dx * h1, dy * h1, s, |u, v| first.at(u, v)))
}

/// The (sine, cosine) of each of the `n` sample turns [`spin_blur`] takes over `ang` radians
/// (empty: no blur), for [`spin_taps`].
fn spin_turns(ang: f32, n: usize) -> Vec<(f32, f32)> {
    if n <= 1 || ang.abs() < 1e-4 {
        return Vec::new();
    }
    (0..n).map(|i| ((i as f32 / (n - 1) as f32 - 0.5) * ang).sin_cos()).collect()
}

/// [`spin_blur`] about `c` with its sample turns from [`spin_turns`], reading its samples
/// through `sample`.
fn spin_taps(x: f32, y: f32, c: (f32, f32), turns: &[(f32, f32)], sample: impl Fn(f32, f32) -> [f32; 4]) -> [f32; 4] {
    if turns.is_empty() {
        return sample(x, y);
    }
    let (cx, cy) = c;
    let (rx, ry) = (x - cx, y - cy);
    let mut acc = [0.0; 4];
    for &(s, c) in turns {
        let p = sample(cx + rx * c - ry * s, cy + rx * s + ry * c);
        for k in 0..4 {
            acc[k] += p[k];
        }
    }
    scale4(acc, 1.0 / turns.len() as f32)
}

/// [`spin_blur`] of `img` about (cx, cy) over `ang` radians with `n` samples, at `at(x, y)` for
/// each output pixel. Above [`MAX_TAPS`] it turns in two passes, the samples at most about 1 px
/// apart at the farthest corner; `at` must then be a turn about (cx, cy). Turns about one
/// centre add up, so the passes combine exactly.
pub(crate) fn spin_frame(img: &Image, cx: f32, cy: f32, ang: f32, n: usize, at: impl Fn(f32, f32) -> (f32, f32) + Sync) -> Image {
    if img.w == 0 || img.h == 0 {
        return img.clone();
    }
    if n <= MAX_TAPS {
        return paint(img.w, img.h, |x, y| {
            let (u, v) = at(x, y);
            spin_blur(img, u, v, cx, cy, ang, n)
        });
    }
    let far = farthest_corner(img, cx, cy);
    let (s, m, step) = passes(far * ang.abs() + 1.0);
    let (a1, a2) = ((s - 1) as f32 * step * ang, ((m - 1) * s) as f32 * step * ang);
    // the turn of each sample is the same for every pixel: work its sine and cosine out once
    let (dense, sparse) = (spin_turns(a1, s), spin_turns(a2, m));
    let c = (cx, cy);
    // the dense turns move a pixel at most along an arc of far × a1 / 2
    let first = FirstPass::new(img.w, img.h, far * a1.abs() * 0.5, |x, y| {
        let (u, v) = at(x, y);
        spin_taps(u, v, c, &sparse, |p, q| img.sample_bilinear_clamped(p, q))
    });
    paint(img.w, img.h, |x, y| spin_taps(x, y, c, &dense, |u, v| first.at(u, v)))
}

/// Zoom blur towards `c` with `n` samples at the scales `ratio^i` about it, each weighted by its
/// scale and read through `sample`. Spaced and weighted like this, the samples cover the streak
/// evenly, as the evenly spaced samples of [`zoom_blur`] do, and two of these blurs combine into
/// one.
fn zoom_taps(x: f32, y: f32, c: (f32, f32), ratio: f32, n: usize, sample: impl Fn(f32, f32) -> [f32; 4]) -> [f32; 4] {
    let (cx, cy) = c;
    let (mut acc, mut scale, mut total) = ([0.0; 4], 1.0f32, 0.0f32);
    for _ in 0..n {
        let p = sample(cx + (x - cx) * scale, cy + (y - cy) * scale);
        for k in 0..4 {
            acc[k] += p[k] * scale;
        }
        total += scale;
        scale *= ratio;
    }
    scale4(acc, 1.0 / total.max(f32::MIN_POSITIVE))
}

/// [`zoom_blur`] of `img` towards (cx, cy) by `k` with `n` samples, at `at(x, y)` for each output
/// pixel. Above [`MAX_TAPS`] it zooms in two passes, the samples at most about 1 px apart at the
/// farthest corner; `at` must then be a scale and turn about (cx, cy). Zooms about one centre
/// multiply, so the passes space their samples by a constant ratio (see [`zoom_taps`]) to
/// combine exactly.
pub(crate) fn zoom_frame(img: &Image, cx: f32, cy: f32, k: f32, n: usize, at: impl Fn(f32, f32) -> (f32, f32) + Sync) -> Image {
    if img.w == 0 || img.h == 0 {
        return img.clone();
    }
    // a zoom all the way into the centre (k near 1) has no constant ratio; keep the old sampling
    let geometric = k > 0.0 && k < 0.99;
    if n <= MAX_TAPS || !geometric {
        let n = n.min(MAX_TAPS);
        return paint(img.w, img.h, |x, y| {
            let (u, v) = at(x, y);
            zoom_blur(img, u, v, cx, cy, k, n)
        });
    }
    // the streak runs over the scales 1 down to 1 - k; at the farthest corner neighbouring
    // samples are about far × ln(1 / (1 - k)) / (samples - 1) pixels apart
    let span = -(1.0 - k).ln();
    let far = farthest_corner(img, cx, cy);
    let (s, m, step) = passes(far * span + 1.0);
    let ratio = (1.0 - k).powf(step);
    let powi = |n: usize| ratio.powi(i32::try_from(n).unwrap_or(i32::MAX));
    let c = (cx, cy);
    // the dense scales, 1 down to ratio^(s - 1), move a pixel at most this far towards the centre
    let reach = far * (1.0 - powi(s - 1));
    let first = FirstPass::new(img.w, img.h, reach, |x, y| {
        let (u, v) = at(x, y);
        zoom_taps(u, v, c, powi(s), m, |p, q| img.sample_bilinear_clamped(p, q))
    });
    paint(img.w, img.h, |x, y| zoom_taps(x, y, c, ratio, s, |u, v| first.at(u, v)))
}

/// Mix the A-side and B-side frames by `k`, in A's buffer. A side is missing when it has no
/// weight at this `k` (A at k = 1, B at k = 0), so the other side is the result as it is.
pub(crate) fn mix_frames(w: usize, h: usize, a: Option<Image>, b: Option<Image>, k: f32) -> Image {
    match (a, b) {
        (Some(mut a), Some(b)) => {
            // a failed side allocation comes back empty; fail like a failed single output did
            // instead of returning one side unmixed
            if a.w != b.w || a.h != b.h || a.px.len() != b.px.len() {
                return Image::new(0, 0);
            }
            // the per-channel arithmetic of `mix`, so the pixels match a per-pixel mix exactly
            a.px.par_chunks_mut(4096).zip(b.px.par_chunks(4096)).for_each(|(pa, pb)| {
                for (va, vb) in pa.iter_mut().zip(pb) {
                    *va += (vb - *va) * k;
                }
            });
            a
        }
        (Some(only), None) | (None, Some(only)) => only,
        (None, None) => Image::new(w, h),
    }
}
/// Gaussian-blurred copy (σ in pixels).
pub(crate) fn blurred(img: &Image, sigma: f32) -> Image {
    let mut out = img.clone();
    if sigma > 0.3 {
        crate::effects::gaussian(&mut out, sigma, sigma, true);
    }
    out
}
/// Horizontal-wrap bilinear sample (equirectangular frames).
pub(crate) fn sample_wrap(img: &Image, x: f32, y: f32) -> [f32; 4] {
    let w = img.w as f32;
    let xw = (x - 0.5).rem_euclid(w);
    let x0 = xw.floor();
    let tx = xw - x0;
    let x0 = x0 as usize % img.w;
    let x1 = (x0 + 1) % img.w;
    let fy = (y - 0.5).clamp(0.0, img.h as f32 - 1.0);
    let y0 = fy.floor() as usize;
    let y1 = (y0 + 1).min(img.h - 1);
    let ty = fy - y0 as f32;
    let (a, b, c, d) = (img.get(x0, y0), img.get(x1, y0), img.get(x0, y1), img.get(x1, y1));
    let mut o = [0.0; 4];
    for k in 0..4 {
        let top = a[k] + (b[k] - a[k]) * tx;
        let bot = c[k] + (d[k] - c[k]) * tx;
        o[k] = top + (bot - top) * ty;
    }
    o
}

/// Average a per-pixel scene over `n` time samples spread over `shutter` (in progress units)
/// around `p` (motion blur). `n = 1` or `shutter = 0` evaluates once at `p`.
pub(crate) fn temporal(x: f32, y: f32, p: f32, shutter: f32, n: usize, f: &(impl Fn(f32, f32, f32) -> [f32; 4] + Sync)) -> [f32; 4] {
    if n <= 1 || shutter <= 1e-5 {
        return f(x, y, p);
    }
    let mut acc = [0.0; 4];
    for i in 0..n {
        let q = (p + (i as f32 / (n - 1) as f32 - 0.5) * shutter).clamp(0.0, 1.0);
        let c = f(x, y, q);
        for k in 0..4 {
            acc[k] += c[k];
        }
    }
    scale4(acc, 1.0 / n as f32)
}
/// The times, in progress, of `n` motion-blur samples spread over `shutter` around `p`: the ones [`temporal`] takes.
pub(crate) fn sample_times(p: f32, shutter: f32, n: usize) -> Vec<f32> {
    if n <= 1 || shutter <= 1e-5 {
        return vec![p];
    }
    (0..n).map(|i| (p + (i as f32 / (n - 1) as f32 - 0.5) * shutter).clamp(0.0, 1.0)).collect()
}
/// The mean of `n` capped motion-blur samples, `sample(i, x, y)`, of a picture in a `w` × `h` frame, each few of them
/// spread over the way the picture goes ([`spread_few`]).
pub(crate) fn spread_samples(
    size: (usize, usize),
    n: usize,
    sample: impl Fn(usize, f32, f32) -> [f32; 4] + Sync,
    moved: impl Fn(usize, usize, f32, f32) -> (f32, f32) + Sync,
) -> Image {
    mean_of_few(size, n, |few| spread_few(size, few, &sample, &moved))
}
/// The mean of `n` samples in a `w` × `h` frame, where `few(first..=last)` draws the mean of a few that follow each
/// other: few enough that a move keeps its speed over them.
pub(crate) fn mean_of_few((w, h): (usize, usize), n: usize, few: impl Fn(RangeInclusive<usize>) -> Image) -> Image {
    const FEW: usize = 8;
    let mut mean = Image::new(w, h);
    for first in (0..n).step_by(FEW) {
        let end = (first + FEW).min(n);
        let share = (end - first) as f32 / n as f32;
        let drawn = few(first..=end - 1);
        mean.px.par_iter_mut().zip(drawn.px.par_iter()).for_each(|(m, v)| *m += *v * share);
    }
    mean
}
/// The mean of the samples `few` of one picture. They can land over a pixel apart, so they are spread ([`smear`]) over
/// the way the picture goes from one to the next: `moved(first, last, x, y)` is how far what lies at a pixel goes from
/// sample `first` to `last`.
pub(crate) fn spread_few(
    (w, h): (usize, usize),
    few: RangeInclusive<usize>,
    sample: impl Fn(usize, f32, f32) -> [f32; 4] + Sync,
    moved: impl Fn(usize, usize, f32, f32) -> (f32, f32) + Sync,
) -> Image {
    let (first, last) = (*few.start(), *few.end());
    let mean = paint(w, h, |x, y| {
        let mut acc = [0.0; 4];
        for i in first..=last {
            let c = sample(i, x, y);
            for k in 0..4 {
                acc[k] += c[k];
            }
        }
        scale4(acc, 1.0 / (last - first + 1) as f32)
    });
    let steps = (last - first).max(1) as f32;
    smear(&mean, |x, y| {
        let (mx, my) = moved(first, last, x, y);
        (mx / steps, my / steps)
    })
}
/// Motion-blur settings from the `motion_blur` param: (shutter in progress units, samples).
///
/// With the transition's length known the shutter is real time: 100 % is one frame (360°). The
/// sample count here is for the fastest move the eases make, a frame side at three times the
/// mean speed; a card scene measures its own corners instead (`motion::scene`).
pub(crate) fn shutter(t: &Tx, max: f32) -> (f32, usize) {
    let mb = t.frac("motion_blur").clamp(0.0, 1.0);
    if mb <= 0.0 {
        return (0.0, 1);
    }
    match t.frames {
        Some(frames) => {
            let sh = shutter_time(mb, frames);
            (sh, samples_for(sh * PEAK_SPEED * t.wf.max(t.hf)))
        }
        None => untimed_shutter(mb, max),
    }
}
/// Steepest slope of `ease_in_out`.
const PEAK_SPEED: f32 = 3.0;
/// The share of a transition of `frames` frames that a shutter of `mb` frames is open for.
fn shutter_time(mb: f32, frames: f32) -> f32 {
    (mb / frames).min(1.0)
}
/// Shutter and samples where the transition's length is not known: a share of the transition.
fn untimed_shutter(mb: f32, max: f32) -> (f32, usize) {
    (max * mb, ((mb * 12.0).ceil() as usize).clamp(2, 12))
}
/// Shutter (in progress units) and sample count of Push at progress `p` in a `w`×`h` frame. The
/// GPU stage draws with these, so both renderers take the same samples.
pub fn push_shutter(e: &EffectInstance, p: f32, frames: Option<f32>, w: f32, h: f32) -> (f32, usize) {
    let mb = e.f64_at("motion_blur", Tick::ZERO) as f32;
    let mb = if mb.is_finite() { (mb / 100.0).clamp(0.0, 1.0) } else { 0.0 };
    if mb <= 0.0 {
        return (0.0, 1);
    }
    let Some(frames) = frames.filter(|f| f.is_finite() && *f > 0.0) else {
        return untimed_shutter(mb, 0.12);
    };
    let travel = push_travel(e, w, h);
    let sh = shutter_time(mb, frames);
    let p = if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 };
    let moved = peak_travel(|k| Some(vec![(travel * ease_in_out((p + (k - 0.5) * sh).clamp(0.0, 1.0)), 0.0)]));
    (sh, samples_for(moved.unwrap_or(0.0)))
}

/// The frame side a Push moves along.
fn push_travel(e: &EffectInstance, w: f32, h: f32) -> f32 {
    let direction = e.param("direction").map(|v| v.value.clone()).or_else(|| e.def().and_then(|d| d.param("direction")).map(|v| v.default.clone()));
    match direction {
        Some(ParamValue::Choice(1 | 3)) => w,
        _ => h,
    }
    .max(1.0)
}

/// The most pixels a Push moves between two of its samples ([`push_shutter`]) where they are capped and land over a
/// pixel apart; `None` where they do not. Both renderers [`smear`] the picture over it along the move.
pub fn push_gap(e: &EffectInstance, p: f32, frames: Option<f32>, w: f32, h: f32) -> Option<f32> {
    // at either end the picture is the outgoing or incoming one as it is
    let (sh, n) = push_shutter(e, p, frames, w, h);
    if n < MAX_BLUR_SAMPLES || p.is_nan() || p <= 0.0 || p >= 1.0 {
        return None;
    }
    let travel = push_travel(e, w, h);
    let at = |i: usize| travel * ease_in_out((p + (i as f32 / (n - 1) as f32 - 0.5) * sh).clamp(0.0, 1.0));
    let gap = (1..n).map(|i| (at(i) - at(i - 1)).abs()).fold(0.0, f32::max);
    (gap > 1.0).then_some(gap)
}
