//! Reduce coloured fringes and periodic brightness bands in footage of a screen.

use super::{FxCtx, f};
use crate::image::Image;
use filmcraft_color::{Gamut, luma709};
use filmcraft_project::EffectInstance;
use rayon::prelude::*;

pub(super) fn reduce(img: &mut Image, e: &EffectInstance, cx: &FxCtx, gamut: Gamut) {
    if gamut == Gamut::Bt709 {
        reduce_with_luminance(img, e, cx, luma709);
    } else {
        let [r, g, b] = gamut.luma().map(|weight| weight as f32);
        reduce_with_luminance(img, e, cx, |red, green, blue| r * red + g * green + b * blue);
    }
}

fn reduce_with_luminance(img: &mut Image, e: &EffectInstance, cx: &FxCtx, luminance: impl Fn(f32, f32, f32) -> f32 + Sync) {
    let strength = |id| {
        let v = f(e, id, cx);
        if v.is_finite() { v.clamp(0.0, 100.0) / 100.0 } else { 0.0 }
    };
    let scale = cx.px_scale;
    if !scale.is_finite() || scale <= 0.0 {
        return;
    }
    // Fade the one-pixel chroma kernel as its footprint falls below a preview pixel.
    let chroma = strength("chroma") * scale.min(1.0);
    let spacing = f(e, "period", cx);
    let period = spacing * scale;
    let angle = f(e, "direction", cx);
    // Below two pixels per cycle the preview cannot resolve the requested frequency.
    let resolved = (2.0..=64.0).contains(&spacing) && period.is_finite() && period >= 2.0 && angle.is_finite();
    let luma = if resolved { strength("luma") } else { 0.0 };
    if luma == 0.0 && chroma == 0.0 {
        return;
    }
    let step = if luma > 0.0 {
        let (sin, cos) = angle.clamp(0.0, 180.0).to_radians().sin_cos();
        (period * cos, period * sin)
    } else {
        (0.0, 0.0)
    };
    let mut out = Image::new(img.w, img.h);
    if out.px.is_empty() {
        return;
    }
    out.px.par_chunks_mut(4 * img.w).enumerate().for_each(|(y, row)| {
        for (x, dst) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let p = img.get(x, y);
            *dst = p;
            if p[3] <= 1e-6 {
                continue;
            }
            let dy = if luma > 0.0 {
                let center = luminance(p[0], p[1], p[2]) / p[3];
                luma * notch(img, x, y, center, step, &luminance)
            } else {
                0.0
            };
            if dy != 0.0 {
                for k in 0..3 {
                    let value = p[k] + p[3] * dy;
                    if value.is_finite() {
                        dst[k] = value.max(p[k].min(0.0));
                    }
                }
            }
            if chroma > 0.0 {
                apply_chroma(dst, smooth_chroma(img, x, y, p, &luminance), chroma);
            }
        }
    });
    *img = out;
}

/// Clipping individual channels would turn a zero-luma correction into a brightness change.
/// Limit the whole vector at the first channel to reach zero, leaving HDR highlights uncapped.
fn apply_chroma(dst: &mut [f32; 4], delta: [f32; 3], strength: f32) {
    let mut amount = strength * dst[3];
    for k in 0..3 {
        if delta[k] < 0.0 {
            amount = amount.min(dst[k].max(0.0) / -delta[k]);
        }
    }
    let mut result = *dst;
    for k in 0..3 {
        let value = dst[k] + amount * delta[k];
        if !value.is_finite() {
            return;
        }
        result[k] = value.max(dst[k].min(0.0));
    }
    *dst = result;
}

/// The samples half a period away are in opposite phase to the centre. Averaging their mean
/// with the centre cancels that frequency. A step or an isolated stroke also has contrast,
/// but the two sides disagree or the signal doesn't repeat a full period away.
fn notch(img: &Image, x: usize, y: usize, center: f32, step: (f32, f32), luminance: &impl Fn(f32, f32, f32) -> f32) -> f32 {
    let sample = |t: f32| {
        let p = img.sample_bilinear_clamped(x as f32 + 0.5 + step.0 * t, y as f32 + 0.5 + step.1 * t);
        if p[3] > 1e-6 { luminance(p[0], p[1], p[2]) / p[3] } else { center }
    };
    let (a, b) = (sample(-0.5), sample(0.5));
    let contrast = (a + b) * 0.5 - center;
    let disagreement = (a - b).abs().max((sample(-1.0) - center).abs()).max((sample(1.0) - center).abs());
    0.5 * contrast.signum() * (contrast.abs() - disagreement).max(0.0)
}

/// Smooth only the colour residual (RGB minus luma) with a 3×3 binomial kernel. Reduce
/// a neighbour's weight across brightness edges and where it has little coverage.
fn smooth_chroma(img: &Image, x: usize, y: usize, p: [f32; 4], luminance: &impl Fn(f32, f32, f32) -> f32) -> [f32; 3] {
    let rgb = [p[0] / p[3], p[1] / p[3], p[2] / p[3]];
    let mut sum = [0.0; 3];
    let mut weight = 4.0 * p[3];
    for dy in -1..=1 {
        for dx in -1..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let q = img.get_clamped(x as isize + dx, y as isize + dy);
            if q[3] <= 1e-6 {
                continue;
            }
            let delta = [q[0] / q[3] - rgb[0], q[1] / q[3] - rgb[1], q[2] / q[3] - rgb[2]];
            let brightness = luminance(delta[0], delta[1], delta[2]);
            let spatial = if dx == 0 || dy == 0 { 2.0 } else { 1.0 };
            let w = spatial * q[3] * (1.0 - 4.0 * brightness.abs()).max(0.0);
            for k in 0..3 {
                sum[k] += w * (delta[k] - brightness);
            }
            weight += w;
        }
    }
    sum.map(|v| v / weight)
}
