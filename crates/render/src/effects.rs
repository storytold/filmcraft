//! CPU reference implementations of the video effects in `filmcraft_project::effect`.
//!
//! Effects operate in place on a layer [`Image`] (premultiplied linear f32). Spatial parameters are
//! authored in full-resolution clip pixels; `FxCtx::px_scale` converts them to the working image
//! (so ½/¼ playback resolution renders the same look). Colour-grading math runs on display-encoded
//! straight colour where artists expect it (contrast, levels, posterize), linear light elsewhere.

use filmcraft_color::{GradeSpace, hsl_to_rgb, linear_to_srgb, luma709, rgb_to_hsl, srgb_to_linear};
use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::{EffectInstance, ParamValue};
use filmcraft_time::Tick;
use rayon::prelude::*;

use crate::image::Image;

/// Context for evaluating an effect at a time.
pub struct FxCtx<'a> {
    /// Media time used to evaluate keyframes.
    pub t: Tick,
    /// Working-image pixels per full-resolution clip pixel.
    pub px_scale: f32,
    /// [`px_scale`](Self::px_scale) without the cap on effect sizes: mask outlines are placed in the
    /// working image by the true ratio, however far the stored width is off the decoded one.
    pub mask_scale: f32,
    /// Seconds since the clip start (for animated generators such as Noise/Strobe).
    pub seconds: f64,
    /// Formatted sequence timecode (for the Timecode effect).
    pub timecode: &'a str,
    pub clip_name: &'a str,
    /// The project (LUT library for Color Grading); `None` in isolated effect tests.
    pub project: Option<&'a filmcraft_project::Project>,
    /// The clip's surroundings (other frames, other tracks, sequence geometry) for temporal,
    /// track-reading and reframing effects; `None` in isolated tests and adjustment layers.
    pub env: Option<&'a dyn crate::vfx::FxEnv>,
    /// Sequence frame rate (shutter-angle motion blur); also known where `env` is `None`.
    pub frame_rate: f64,
    /// The sequence's working colour space: Color Grading grades HDR (PQ / HLG) working spaces in their
    /// own signal, normalised to HDR White ([`filmcraft_color::GradeSpace`]).
    pub working: filmcraft_color::WorkingSpace,
}

pub(crate) fn f(e: &EffectInstance, id: &str, cx: &FxCtx) -> f32 {
    e.f64_at(id, cx.t) as f32
}
pub(crate) fn b(e: &EffectInstance, id: &str) -> bool {
    e.param(id).and_then(|p| p.value.as_bool()).unwrap_or(false)
}
/// A section switch (missing in older projects = on).
pub(crate) fn on(e: &EffectInstance, id: &str) -> bool {
    e.param(id).and_then(|p| p.value.as_bool()).unwrap_or(true)
}
pub(crate) fn text<'e>(e: &'e EffectInstance, id: &str) -> &'e str {
    match e.param(id).map(|p| &p.value) {
        Some(ParamValue::Text(s)) => s,
        _ => "",
    }
}
pub(crate) fn choice(e: &EffectInstance, id: &str) -> u32 {
    match e.param(id).map(|p| &p.value) {
        Some(ParamValue::Choice(c)) => *c,
        _ => 0,
    }
}
pub(crate) fn color(e: &EffectInstance, id: &str, cx: &FxCtx) -> [f32; 4] {
    e.param(id).and_then(|p| p.value_at(cx.t).as_color()).unwrap_or([1.0; 4])
}
/// A point param in working-image pixels; NaN components default to the image centre.
pub(crate) fn point(e: &EffectInstance, id: &str, cx: &FxCtx, img: &Image) -> Vec2 {
    let v = e.param(id).map(|p| p.vec2_at(cx.t)).unwrap_or(Vec2::new(f64::NAN, f64::NAN));
    Vec2::new(
        if v.x.is_nan() { img.w as f64 / 2.0 } else { v.x * cx.px_scale as f64 },
        if v.y.is_nan() { img.h as f64 / 2.0 } else { v.y * cx.px_scale as f64 },
    )
}

#[inline]
pub(crate) fn enc(c: [f32; 3]) -> [f32; 3] {
    [linear_to_srgb(c[0].max(0.0)), linear_to_srgb(c[1].max(0.0)), linear_to_srgb(c[2].max(0.0))]
}
#[inline]
pub(crate) fn dec(c: [f32; 3]) -> [f32; 3] {
    [srgb_to_linear(c[0].clamp(0.0, 1.0)), srgb_to_linear(c[1].clamp(0.0, 1.0)), srgb_to_linear(c[2].clamp(0.0, 1.0))]
}

/// Stable seed for the *exact* frame timestamp. A fixed 30 Hz quantizer
/// would reuse the same noise field at 60/120 fps and can repeat at 30 fps
/// through floating-point rounding of seconds.
pub(crate) fn noise_frame_seed(cx: &FxCtx) -> u64 {
    cx.t.0 as u64
}

pub(crate) fn hash3(x: usize, y: usize, z: u64) -> f32 {
    let mut h = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ z.wrapping_mul(0x1656_67B1_9E37_79F9);
    h ^= h >> 31;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 29;
    (h >> 40) as f32 / (1u64 << 24) as f32
}

/// Apply one effect. Unknown/unimplemented ids are a no-op (they still round-trip in the project).
/// Largest Median radius in source pixels (the parameter's range).
const MEDIAN_MAX_RADIUS: f32 = 100.0;

/// The Median radius in working-image pixels. Radius is authored in source pixels and `px_scale`
/// converts to the working image (no cap at 4 working pixels: that made Radius > 4 look the same
/// at full resolution). It stays within the parameter's range whatever a project file says, since
/// the filter costs radius² per pixel, and within the image.
fn median_radius(radius: f32, px_scale: f32, longest_side: usize) -> isize {
    let scale = if px_scale.is_finite() { px_scale.max(0.0) } else { 1.0 };
    let r = radius * scale;
    if !(r.is_finite() && r > 0.0) {
        return 0;
    }
    let cap = (MEDIAN_MAX_RADIUS * scale).min(longest_side.max(1) as f32);
    r.round().clamp(0.0, cap) as isize
}

pub fn apply(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    if !e.enabled || img.w == 0 || img.h == 0 {
        return;
    }
    if crate::vfx::apply(img, e, cx) {
        return;
    }
    // effects with a GPU implementation: evaluated parameters + CPU reference (`gpufx`)
    if let Some(op) = crate::gpufx::FxOp::eval(e, cx, img.w, img.h).filter(|op| e.effect != "lumetri" || op.gpu_ok()) {
        op.apply(img);
        return;
    }
    match e.effect.as_str() {
        "lumetri" => lumetri(img, e, cx),
        "median" => {
            let r = median_radius(f(e, "radius", cx), cx.px_scale, img.w.max(img.h));
            if r > 0 {
                median(img, r);
            }
        }
        "compression_artifacts" => {
            let block = compression_artifacts_block_size(f(e, "block_size", cx), cx.px_scale, img.w.max(img.h));
            compression_artifacts(img, block, f(e, "strength", cx));
        }
        "noise" => {
            let amt = f(e, "amount", cx) / 100.0;
            let colored = b(e, "color");
            let clip = b(e, "clip");
            let frame = noise_frame_seed(cx);
            let w = img.w;
            img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                for x in 0..w {
                    let p = &mut row[x * 4..x * 4 + 4];
                    let a = p[3];
                    if a <= 0.0 {
                        continue;
                    }
                    let n0 = hash3(x, y, frame) - 0.5;
                    let ns = if colored { [n0, hash3(x, y, frame + 7777) - 0.5, hash3(x, y, frame + 99_991) - 0.5] } else { [n0; 3] };
                    let c = enc([p[0] / a, p[1] / a, p[2] / a]);
                    let mut o = [c[0] + ns[0] * amt, c[1] + ns[1] * amt, c[2] + ns[2] * amt];
                    if clip {
                        o = o.map(|v| v.clamp(0.0, 1.0));
                    }
                    let o = dec(o);
                    p[0] = o[0] * a;
                    p[1] = o[1] * a;
                    p[2] = o[2] * a;
                }
            });
        }
        "mosaic" => {
            let bx = f(e, "horizontal", cx).max(1.0) as usize;
            let by = f(e, "vertical", cx).max(1.0) as usize;
            mosaic(img, bx, by);
        }
        "find_edges" => {
            let inv = b(e, "invert");
            let blend = f(e, "blend", cx) / 100.0;
            let src = img.clone();
            let w = img.w;
            img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                for x in 0..w {
                    let l = |dx: isize, dy: isize| {
                        let p = src.get_clamped(x as isize + dx, y as isize + dy);
                        luma709(p[0], p[1], p[2])
                    };
                    let gx = l(1, -1) + 2.0 * l(1, 0) + l(1, 1) - l(-1, -1) - 2.0 * l(-1, 0) - l(-1, 1);
                    let gy = l(-1, 1) + 2.0 * l(0, 1) + l(1, 1) - l(-1, -1) - 2.0 * l(0, -1) - l(1, -1);
                    let mut m = (gx * gx + gy * gy).sqrt().min(1.0);
                    if !inv {
                        m = 1.0 - m;
                    }
                    let o = src.get(x, y);
                    let a = o[3];
                    for k in 0..3 {
                        row[x * 4 + k] = m * a * (1.0 - blend) + o[k] * blend;
                    }
                }
            });
        }
        "emboss" => {
            let dir = (f(e, "direction", cx) as f64).to_radians();
            let relief = f(e, "relief", cx) * cx.px_scale.max(0.25);
            let contrast = f(e, "contrast", cx) / 100.0;
            let blend = f(e, "blend", cx) / 100.0;
            let (dx, dy) = ((dir.cos() as f32) * relief, (-dir.sin() as f32) * relief);
            let src = img.clone();
            let w = img.w;
            img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                for x in 0..w {
                    let a = src.sample_bilinear_clamped(x as f32 + 0.5 + dx, y as f32 + 0.5 + dy);
                    let bq = src.sample_bilinear_clamped(x as f32 + 0.5 - dx, y as f32 + 0.5 - dy);
                    let v = srgb_to_linear((0.5 + (luma709(a[0], a[1], a[2]) - luma709(bq[0], bq[1], bq[2])) * contrast * 2.0).clamp(0.0, 1.0));
                    let o = src.get(x, y);
                    for k in 0..3 {
                        row[x * 4 + k] = v * o[3] * (1.0 - blend) + o[k] * blend;
                    }
                }
            });
        }
        "replicate" => {
            let n = f(e, "count", cx).clamp(1.0, 16.0) as usize;
            let src = img.clone();
            let (w, h) = (img.w, img.h);
            img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                for x in 0..w {
                    let u = (x * n) % w;
                    let v = (y * n) % h;
                    let s = src.sample_bilinear_clamped((u as f32 + 0.5) + (n as f32 - 1.0) * 0.5 / n as f32, v as f32 + 0.5);
                    row[x * 4..x * 4 + 4].copy_from_slice(&s);
                }
            });
        }
        "strobe" => {
            let period = f(e, "period", cx).max(0.001) as f64;
            let dur = f(e, "duration", cx) as f64;
            if (cx.seconds % period) < dur {
                let c = color(e, "color", cx);
                let blend = f(e, "blend", cx) / 100.0;
                let lc = dec([c[0], c[1], c[2]]);
                img.map_rgb(|o, _, _| [lc[0] + (o[0] - lc[0]) * blend, lc[1] + (o[1] - lc[1]) * blend, lc[2] + (o[2] - lc[2]) * blend]);
            }
        }
        "twirl" => {
            let c = point(e, "center", cx, img);
            let ang = (f(e, "angle", cx) as f64).to_radians();
            let rad = f(e, "radius", cx) as f64 / 100.0 * (img.w.min(img.h) as f64);
            warp(img, |x, y| {
                let (dx, dy) = (x - c.x, y - c.y);
                let d = (dx * dx + dy * dy).sqrt();
                if d >= rad {
                    return (x, y);
                }
                let k = 1.0 - d / rad;
                let a = ang * k * k;
                let (s, co) = a.sin_cos();
                (c.x + dx * co - dy * s, c.y + dx * s + dy * co)
            });
        }
        "wave_warp" => {
            let hgt = f(e, "height", cx) as f64 * cx.px_scale as f64;
            let wid = (f(e, "width", cx) as f64 * cx.px_scale as f64).max(1.0);
            let dir = (f(e, "direction", cx) as f64).to_radians();
            let phase = cx.seconds * f(e, "speed", cx) as f64 * std::f64::consts::TAU;
            let (ux, uy) = (dir.sin(), -dir.cos());
            warp(img, |x, y| {
                let along = x * ux + y * uy;
                let off = hgt * (along / wid * std::f64::consts::TAU - phase).sin();
                (x - uy * off, y + ux * off)
            });
        }
        "lens_distortion" if b(e, filmcraft_project::effect::REFERENCE_SIGN) => lens_distortion_reference(img, e, cx),
        "lens_distortion" => {
            let k = f(e, "curvature", cx) as f64 / 100.0;
            let (cxp, cyp) = (
                img.w as f64 / 2.0 + f(e, "h_decentering", cx) as f64 / 100.0 * img.w as f64 / 2.0,
                img.h as f64 / 2.0 + f(e, "v_decentering", cx) as f64 / 100.0 * img.h as f64 / 2.0,
            );
            let norm = (img.w as f64 / 2.0).hypot(img.h as f64 / 2.0);
            warp(img, |x, y| {
                let (dx, dy) = ((x - cxp) / norm, (y - cyp) / norm);
                let r2 = dx * dx + dy * dy;
                let s = 1.0 - k * r2;
                (cxp + dx * s * norm, cyp + dy * s * norm)
            });
        }
        "basic_3d" => {
            let sw = (f(e, "swivel", cx) as f64).to_radians();
            let tl = (f(e, "tilt", cx) as f64).to_radians();
            // authored in full-resolution pixels; the focal length follows the working image (#1920)
            let dist = f(e, "distance", cx) as f64 * cx.px_scale as f64;
            let (w, h) = (img.w as f64, img.h as f64);
            let focal = w.max(h) * 1.2;
            // inverse perspective mapping: ray through (x,y) intersected with rotated plane
            warp_opt(img, |x, y| {
                let (px, py) = (x - w / 2.0, y - h / 2.0);
                let (ss, cs) = sw.sin_cos();
                let (st, ct) = tl.sin_cos();
                // plane normal after rotation (Ry(swivel) * Rx(tilt)) of (0,0,1)
                let n = [ss * ct, -st, cs * ct];
                let u = [cs, 0.0, -ss];
                let v = [ss * st, ct, cs * st];
                let z0 = focal + dist * 10.0;
                let dir = [px, py, focal];
                let denom = n[0] * dir[0] + n[1] * dir[1] + n[2] * dir[2];
                if denom.abs() < 1e-9 {
                    return None;
                }
                let tt = (n[2] * z0) / denom;
                if tt <= 0.0 {
                    return None;
                }
                let hit = [dir[0] * tt, dir[1] * tt, dir[2] * tt - z0];
                let su = hit[0] * u[0] + hit[1] * u[1] + hit[2] * u[2];
                let sv = hit[0] * v[0] + hit[1] * v[1] + hit[2] * v[2];
                Some((su + w / 2.0, sv + h / 2.0))
            });
        }
        "drop_shadow" => {
            let c = color(e, "color", cx);
            let op = f(e, "opacity", cx) / 100.0;
            let dir = (f(e, "direction", cx) as f64).to_radians();
            let dist = f(e, "distance", cx) as f64 * cx.px_scale as f64;
            let soft = f(e, "softness", cx) * cx.px_scale * 0.5;
            let only = b(e, "only");
            let (dx, dy) = (dir.sin() * dist, -dir.cos() * dist);
            let lc = dec([c[0], c[1], c[2]]);
            let mut sh = img.transformed(img.w, img.h, &Affine::translate(dx, dy));
            sh.px.par_chunks_mut(4).for_each(|p| {
                let a = p[3] * op;
                p[0] = lc[0] * a;
                p[1] = lc[1] * a;
                p[2] = lc[2] * a;
                p[3] = a;
            });
            if soft > 0.3 {
                gaussian(&mut sh, soft, soft, false);
            }
            if !only {
                crate::blend::composite(&mut sh, img, 1.0, crate::blend::Blend::Normal);
            }
            *img = sh;
        }
        "bevel_alpha" => {
            let th = f(e, "thickness", cx) * cx.px_scale;
            let ang = (f(e, "angle", cx) as f64).to_radians();
            let inten = f(e, "intensity", cx) / 100.0;
            let src = img.clone();
            let (lx, ly) = (ang.cos() as f32, -ang.sin() as f32);
            let w = img.w;
            img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                for x in 0..w {
                    let a = |dx: f32, dy: f32| src.sample_bilinear_clamped(x as f32 + 0.5 + dx, y as f32 + 0.5 + dy)[3];
                    let gx = a(th, 0.0) - a(-th, 0.0);
                    let gy = a(0.0, th) - a(0.0, -th);
                    let shade = -(gx * lx + gy * ly) * inten;
                    let p = &mut row[x * 4..x * 4 + 4];
                    for k in 0..3 {
                        p[k] = (p[k] + shade * p[3]).clamp(0.0, p[3]);
                    }
                }
            });
        }
        "ultra_key" | "color_key" => key(img, e, cx),
        "luma_key" => {
            let th = f(e, "threshold", cx) / 100.0;
            let cut = f(e, "cutoff", cx) / 100.0;
            let invert = b(e, "invert");
            img.px.par_chunks_mut(4).for_each(|p| {
                if p[3] <= 0.0 {
                    return;
                }
                let l = linear_to_srgb(luma709(p[0] / p[3], p[1] / p[3], p[2] / p[3]).max(0.0));
                // keying out brights measures Cutoff / Threshold from white: the same ramp, mirrored
                let l = if invert { 1.0 - l } else { l };
                let a = if l <= cut {
                    0.0
                } else if l >= th.max(cut + 1e-3) {
                    1.0
                } else {
                    (l - cut) / (th - cut).max(1e-3)
                };
                for v in p.iter_mut() {
                    *v *= a;
                }
            });
        }
        "fill" => {
            let [r, g, b, alpha] = color(e, "color", cx);
            let amount = alpha.clamp(0.0, 1.0) * (f(e, "opacity", cx) / 100.0).clamp(0.0, 1.0);
            if amount > 0.0 {
                // Mix in premultiplied linear light. A fill recolors existing coverage, including soft edges.
                let fill = dec([r, g, b]);
                img.px.par_chunks_mut(4).for_each(|p| {
                    let coverage = p[3] * amount;
                    for k in 0..3 {
                        p[k] = p[k] * (1.0 - amount) + fill[k] * coverage;
                    }
                });
            }
        }
        "four_color_gradient" => {
            let cs = [color(e, "c1", cx), color(e, "c2", cx), color(e, "c3", cx), color(e, "c4", cx)];
            let op = f(e, "opacity", cx) / 100.0;
            let (w, h) = (img.w as f32, img.h as f32);
            // a point left at its NaN default sits a quarter in from its corner of the frame
            let at = |id: &str, fx: f32, fy: f32| {
                let v = e.param(id).map(|p| p.vec2_at(cx.t)).unwrap_or(Vec2::new(f64::NAN, f64::NAN));
                let px = |v: f64, frac: f32, size: f32| if v.is_finite() { v as f32 * cx.px_scale } else { frac * size };
                (px(v.x, fx, w), px(v.y, fy, h))
            };
            let pts = [at("p1", 0.25, 0.25), at("p2", 0.75, 0.25), at("p3", 0.25, 0.75), at("p4", 0.75, 0.75)];
            let blend_exp = 1.0 + f(e, "blend", cx) / 100.0;
            fill_over(img, op, |x, y| {
                let mut acc = [0.0f32; 3];
                let mut wsum = 0.0;
                for (i, p) in pts.iter().enumerate() {
                    let d = ((x - p.0).powi(2) + (y - p.1).powi(2)).sqrt().max(1.0);
                    let wgt = 1.0 / d.powf(blend_exp);
                    for k in 0..3 {
                        acc[k] += cs[i][k] * wgt;
                    }
                    wsum += wgt;
                }
                dec(acc.map(|v| v / wsum))
            });
        }
        "ramp" => {
            let s = point(e, "start", cx, img);
            let en = point(e, "end", cx, img);
            let sc = color(e, "start_color", cx);
            let ec = color(e, "end_color", cx);
            let radial = choice(e, "shape") == 1;
            let blend = f(e, "blend", cx) / 100.0;
            let (vx, vy) = (en.x - s.x, en.y - s.y);
            let len2 = (vx * vx + vy * vy).max(1e-9);
            fill_over(img, 1.0 - blend, |x, y| {
                let t = if radial {
                    ((x as f64 - s.x).hypot(y as f64 - s.y) / len2.sqrt()) as f32
                } else {
                    (((x as f64 - s.x) * vx + (y as f64 - s.y) * vy) / len2) as f32
                }
                .clamp(0.0, 1.0);
                dec([sc[0] + (ec[0] - sc[0]) * t, sc[1] + (ec[1] - sc[1]) * t, sc[2] + (ec[2] - sc[2]) * t])
            });
        }
        "circle" => {
            let c = point(e, "center", cx, img);
            let r = f(e, "radius", cx) * cx.px_scale;
            let col = color(e, "color", cx);
            let op = f(e, "opacity", cx) / 100.0;
            let lc = dec([col[0], col[1], col[2]]);
            let w = img.w;
            img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                for x in 0..w {
                    let d = ((x as f64 + 0.5 - c.x).hypot(y as f64 + 0.5 - c.y)) as f32;
                    let a = (r - d + 0.5).clamp(0.0, 1.0) * op;
                    if a > 0.0 {
                        let p = &mut row[x * 4..x * 4 + 4];
                        for k in 0..3 {
                            p[k] = lc[k] * a + p[k] * (1.0 - a);
                        }
                        p[3] = a + p[3] * (1.0 - a);
                    }
                }
            });
        }
        "grid" => {
            let size = (f(e, "size", cx) * cx.px_scale).max(1.0);
            let border = f(e, "border", cx) * cx.px_scale;
            let col = color(e, "color", cx);
            let op = f(e, "opacity", cx) / 100.0;
            let lc = dec([col[0], col[1], col[2]]);
            let w = img.w;
            let (ox, oy) = (img.w as f32 / 2.0, img.h as f32 / 2.0);
            img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                for x in 0..w {
                    let gx = ((x as f32 - ox).rem_euclid(size)).min(size - (x as f32 - ox).rem_euclid(size));
                    let gy = ((y as f32 - oy).rem_euclid(size)).min(size - (y as f32 - oy).rem_euclid(size));
                    let a = ((border * 0.5 - gx.min(gy) + 0.5).clamp(0.0, 1.0)) * op;
                    if a > 0.0 {
                        let p = &mut row[x * 4..x * 4 + 4];
                        for k in 0..3 {
                            p[k] = lc[k] * a + p[k] * (1.0 - a);
                        }
                        p[3] = a + p[3] * (1.0 - a);
                    }
                }
            });
        }
        "lens_flare" => {
            let c = point(e, "center", cx, img);
            let br = f(e, "brightness", cx) / 100.0;
            let blend = f(e, "blend", cx) / 100.0;
            let (w, h) = (img.w as f64, img.h as f64);
            let (mx, my) = (w / 2.0, h / 2.0);
            let scale = w.max(h);
            let wi = img.w;
            img.px.par_chunks_mut(wi * 4).enumerate().for_each(|(y, row)| {
                for x in 0..wi {
                    let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                    let d = (px - c.x).hypot(py - c.y) / scale;
                    let mut add = [1.0f32, 0.9, 0.7].map(|k| k * (0.35 * (-d * 18.0).exp() + 0.08 * (-d * 3.0).exp()) as f32);
                    for (i, (t, rad, tint)) in [(0.5, 0.05, [0.4f32, 0.6, 1.0]), (1.3, 0.03, [1.0, 0.5, 0.3]), (1.7, 0.08, [0.4, 1.0, 0.5])].iter().enumerate()
                    {
                        let gx = c.x + (mx - c.x) * 2.0 * t / 2.0 * 2.0;
                        let gy = c.y + (my - c.y) * 2.0 * t / 2.0 * 2.0;
                        let dd = (px - gx).hypot(py - gy) / scale;
                        let ring = (1.0 - ((dd - rad) / 0.01).abs()).max(0.0) as f32 * 0.15 + if dd < *rad { 0.06 } else { 0.0 };
                        let _ = i;
                        for k in 0..3 {
                            add[k] += tint[k] * ring;
                        }
                    }
                    let p = &mut row[x * 4..x * 4 + 4];
                    for k in 0..3 {
                        p[k] += add[k] * br * (1.0 - blend) * p[3].max(0.0);
                    }
                }
            });
        }
        "timecode" | "clip_name" => {
            let (text, family) = if e.effect == "timecode" { (cx.timecode.to_string(), "JetBrains Mono") } else { (cx.clip_name.to_string(), "Inter") };
            let pos = point(e, "position", cx, img);
            let px = (f(e, "size", cx) / 100.0 * img.h as f32 * 0.5).max(6.0);
            let box_alpha = if e.effect == "timecode" { (f(e, "opacity", cx) / 100.0).clamp(0.0, 1.0) * 0.8 } else { 0.8 };
            crate::graphics::burn_text(img, &text, family, pos, px, box_alpha);
        }
        _ => {}
    }
}

/// A stylized compression look. It quantizes higher luma frequencies in fixed 8×8 blocks and
/// shares alpha-weighted chroma within those blocks without encoding or decoding a file.
/// The 8×8 transform and frequency-quantization inspiration follows ITU-T T.81 §4.3; this is a
/// creative working-pixel effect, not an implementation of the JPEG file format.
fn compression_artifacts(img: &mut Image, block: usize, strength: f32) {
    let strength = if strength.is_finite() { (strength.clamp(0.0, 100.0) / 100.0).clamp(0.0, 1.0) } else { 0.0 };
    if strength == 0.0 || img.w == 0 || img.h == 0 {
        return;
    }
    const BASIS: [[f32; 8]; 8] = [
        [0.353553, 0.353553, 0.353553, 0.353553, 0.353553, 0.353553, 0.353553, 0.353553],
        [0.490393, 0.415735, 0.277785, 0.097545, -0.097545, -0.277785, -0.415735, -0.490393],
        [0.461940, 0.191342, -0.191342, -0.461940, -0.461940, -0.191342, 0.191342, 0.461940],
        [0.415735, -0.097545, -0.490393, -0.277785, 0.277785, 0.490393, 0.097545, -0.415735],
        [0.353553, -0.353553, -0.353553, 0.353553, 0.353553, -0.353553, -0.353553, 0.353553],
        [0.277785, -0.490393, 0.097545, 0.415735, -0.415735, -0.097545, 0.490393, -0.277785],
        [0.191342, -0.461940, 0.461940, -0.191342, -0.191342, 0.461940, -0.461940, 0.191342],
        [0.097545, -0.277785, 0.415735, -0.490393, 0.490393, -0.415735, 0.277785, -0.097545],
    ];
    for by in (0..img.h).step_by(block) {
        for bx in (0..img.w).step_by(block) {
            let (tile_w, tile_h) = (block.min(img.w - bx), block.min(img.h - by));
            let mut luma = [[0.0f32; 8]; 8];
            let mut alpha = [[0.0f32; 8]; 8];
            let mut chroma = [0.0f32; 2];
            let mut coverage = 0.0f32;
            for y in 0..8 {
                for x in 0..8 {
                    let x0 = bx as f32 + x as f32 * tile_w as f32 / 8.0;
                    let x1 = bx as f32 + (x + 1) as f32 * tile_w as f32 / 8.0;
                    let y0 = by as f32 + y as f32 * tile_h as f32 / 8.0;
                    let y1 = by as f32 + (y + 1) as f32 * tile_h as f32 / 8.0;
                    let sample = image_area_average(img, x0, y0, x1, y1);
                    let a = sample[3];
                    alpha[y][x] = a;
                    if a <= 0.0 {
                        continue;
                    }
                    let (r, g, b) = (sample[0] / a, sample[1] / a, sample[2] / a);
                    let yy = 0.299 * r + 0.587 * g + 0.114 * b;
                    luma[y][x] = yy;
                    chroma[0] += (-0.168736 * r - 0.331264 * g + 0.5 * b) * a;
                    chroma[1] += (0.5 * r - 0.418688 * g - 0.081312 * b) * a;
                    coverage += a;
                }
            }
            if coverage == 0.0 {
                continue;
            }
            let mean_y = luma.iter().flatten().zip(alpha.iter().flatten()).map(|(y, a)| y * a).sum::<f32>() / coverage;
            for y in 0..8 {
                for x in 0..8 {
                    if alpha[y][x] == 0.0 {
                        luma[y][x] = mean_y;
                    }
                }
            }
            let mut row_pass = [[0.0f32; 8]; 8];
            for v in 0..8 {
                for x in 0..8 {
                    for y in 0..8 {
                        row_pass[v][x] += luma[y][x] * BASIS[v][y];
                    }
                }
            }
            let mut coeff = [[0.0f32; 8]; 8];
            for v in 0..8 {
                for u in 0..8 {
                    for x in 0..8 {
                        coeff[v][u] += row_pass[v][x] * BASIS[u][x];
                    }
                    if u + v >= 2 {
                        let step = coverage / 64.0 * (u + v) as f32 * 0.025;
                        coeff[v][u] = quantize(coeff[v][u], step);
                    }
                }
            }
            let mut inverse_rows = [[0.0f32; 8]; 8];
            for y in 0..8 {
                for u in 0..8 {
                    for v in 0..8 {
                        inverse_rows[y][u] += coeff[v][u] * BASIS[v][y];
                    }
                }
            }
            let mut reconstructed = [[0.0f32; 8]; 8];
            for y in 0..8 {
                for x in 0..8 {
                    for u in 0..8 {
                        reconstructed[y][x] += inverse_rows[y][u] * BASIS[u][x];
                    }
                }
            }
            let x1 = bx + tile_w;
            let y1 = by + tile_h;
            for py in by..y1 {
                for px in bx..x1 {
                    let i = (py * img.w + px) * 4;
                    let a = img.px[i + 3];
                    if a <= 0.0 {
                        continue;
                    }
                    let sx0 = (px - bx) as f32 * 8.0 / tile_w as f32;
                    let sx1 = (px - bx + 1) as f32 * 8.0 / tile_w as f32;
                    let sy0 = (py - by) as f32 * 8.0 / tile_h as f32;
                    let sy1 = (py - by + 1) as f32 * 8.0 / tile_h as f32;
                    let reconstructed_y = dct_area_average(&reconstructed, sx0, sy0, sx1, sy1);
                    let (r, g, b) = (img.px[i] / a, img.px[i + 1] / a, img.px[i + 2] / a);
                    let source_y = 0.299 * r + 0.587 * g + 0.114 * b;
                    let source_cb = -0.168736 * r - 0.331264 * g + 0.5 * b;
                    let source_cr = 0.5 * r - 0.418688 * g - 0.081312 * b;
                    let yy = source_y + strength * (reconstructed_y - source_y);
                    let cb = source_cb + strength * (chroma[0] / coverage - source_cb);
                    let cr = source_cr + strength * (chroma[1] / coverage - source_cr);
                    img.px[i] = (yy + 1.402 * cr).max(0.0) * a;
                    img.px[i + 1] = (yy - 0.344136 * cb - 0.714136 * cr).max(0.0) * a;
                    img.px[i + 2] = (yy + 1.772 * cb).max(0.0) * a;
                }
            }
        }
    }
}

fn quantize(value: f32, step: f32) -> f32 {
    if step <= 0.0 { value } else { (value / step).round() * step }
}

fn compression_artifacts_block_size(authored: f32, px_scale: f32, max_lattice: usize) -> usize {
    let authored = if authored.is_finite() { authored.clamp(8.0, 32.0) } else { 8.0 };
    let scale = if px_scale.is_finite() { px_scale.max(0.0) } else { 1.0 };
    let cap = max_lattice.clamp(1, 256) as f32;
    (authored * scale).round().clamp(1.0, cap) as usize
}

fn image_area_average(img: &Image, x0: f32, y0: f32, x1: f32, y1: f32) -> [f32; 4] {
    let area = (x1 - x0) * (y1 - y0);
    if x1 - x0 == 1.0 && y1 - y0 == 1.0 && x0.fract() == 0.0 && y0.fract() == 0.0 {
        let x = x0 as usize;
        let y = y0 as usize;
        return img.get(x, y);
    }
    let mut sum = [0.0f32; 4];
    for y in y0.floor() as usize..y1.ceil() as usize {
        let wy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).max(0.0);
        for x in x0.floor() as usize..x1.ceil() as usize {
            let wx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).max(0.0);
            let weight = wx * wy;
            let i = (y * img.w + x) * 4;
            for (channel, sample) in sum.iter_mut().zip(&img.px[i..i + 4]) {
                *channel += sample * weight;
            }
        }
    }
    sum.map(|v| v / area)
}

fn dct_area_average(values: &[[f32; 8]; 8], x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let area = (x1 - x0) * (y1 - y0);
    if x1 - x0 == 1.0 && y1 - y0 == 1.0 && x0.fract() == 0.0 && y0.fract() == 0.0 {
        return values[y0 as usize][x0 as usize];
    }
    let mut sum = 0.0;
    for (y, row) in values.iter().enumerate().take(y1.ceil() as usize).skip(y0.floor() as usize) {
        let wy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).max(0.0);
        for (x, value) in row.iter().enumerate().take(x1.ceil() as usize).skip(x0.floor() as usize) {
            let wx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).max(0.0);
            sum += *value * wx * wy;
        }
    }
    sum / area
}

/// Fill an opaque generated colour over the image at `op` opacity (Generate category).
pub(crate) fn fill_over(img: &mut Image, op: f32, f: impl Fn(f32, f32) -> [f32; 3] + Sync) {
    let w = img.w;
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let c = f(x as f32 + 0.5, y as f32 + 0.5);
            let p = &mut row[x * 4..x * 4 + 4];
            for k in 0..3 {
                p[k] = c[k] * op + p[k] * (1.0 - op);
            }
            p[3] = op + p[3] * (1.0 - op);
        }
    });
}

/// Lens Distortion on a new instance (#6510), fitted to the reference's output (its strength and
/// decentering, recorded privately by a separate observer session). With `x`, `y` the offset from
/// the centre of the picture and `r` its length, all in units of the half diagonal, the source
/// point of an output pixel is
///
/// ```text
/// sx = x (1 + k r) + v (3x² + y²)
/// sy = y (1 + k r) + h (3x² + y²)
/// ```
///
/// with `k` = Curvature / 100, `v` = Vertical Decentering / 200 and `h` = Horizontal Decentering /
/// 200. A positive Curvature is barrel: the picture shrinks and uncovers its corners. Vertical
/// Decentering moves the picture along x and Horizontal Decentering along y, as the reference
/// does. Uncovered areas take Fill Color when Fill Alpha is on, and stay transparent when it is off.
fn lens_distortion_reference(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let k = f(e, "curvature", cx) as f64 / 100.0;
    let v = f(e, "v_decentering", cx) as f64 / 200.0;
    let h = f(e, "h_decentering", cx) as f64 / 200.0;
    let fill = if b(e, "fill_alpha") {
        let c = color(e, "fill_color", cx);
        let l = dec([c[0], c[1], c[2]]);
        let a = c[3].clamp(0.0, 1.0);
        Some([l[0] * a, l[1] * a, l[2] * a, a])
    } else {
        None
    };
    let (w, hgt) = (img.w, img.h);
    let (hw, hh) = (w as f64 / 2.0, hgt as f64 / 2.0);
    let norm = hw.hypot(hh);
    let src = img.clone();
    // the share of a bilinear sample that lies inside the picture along one axis
    let inside = |p: f64, n: usize| {
        let f0 = (p - 0.5).floor();
        let t = p - 0.5 - f0;
        let ok = |i: f64| if i >= 0.0 && i < n as f64 { 1.0 } else { 0.0 };
        ok(f0) * (1.0 - t) + ok(f0 + 1.0) * t
    };
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let (dx, dy) = ((x as f64 + 0.5 - hw) / norm, (y as f64 + 0.5 - hh) / norm);
            let r = dx.hypot(dy);
            let q = 3.0 * dx * dx + dy * dy;
            let (u, v2) = (hw + (dx * (1.0 + k * r) + v * q) * norm, hh + (dy * (1.0 + k * r) + h * q) * norm);
            let mut p = src.sample_bilinear(u as f32, v2 as f32);
            if let Some(c) = fill {
                let uncovered = (1.0 - inside(u, w) * inside(v2, hgt)) as f32;
                for (o, c) in p.iter_mut().zip(c) {
                    *o += c * uncovered;
                }
            }
            row[x * 4..x * 4 + 4].copy_from_slice(&p);
        }
    });
}

pub(crate) fn warp(img: &mut Image, f: impl Fn(f64, f64) -> (f64, f64) + Sync) {
    warp_opt(img, |x, y| Some(f(x, y)));
}

pub(crate) fn warp_opt(img: &mut Image, f: impl Fn(f64, f64) -> Option<(f64, f64)> + Sync) {
    let src = img.clone();
    let w = img.w;
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let p = match f(x as f64 + 0.5, y as f64 + 0.5) {
                Some((u, v)) => src.sample_bilinear(u as f32, v as f32),
                None => [0.0; 4],
            };
            row[x * 4..x * 4 + 4].copy_from_slice(&p);
        }
    });
}

pub(crate) fn crop(img: &mut Image, l: f32, t: f32, r: f32, b: f32, feather: f32) {
    let (w, h) = (img.w as f32, img.h as f32);
    crop_px(img, l * w, w * (1.0 - r), t * h, h * (1.0 - b), feather.max(0.0));
}

/// Fade alpha towards the edges of the rectangle x0..x1 × y0..y1 (working pixels): over `fe`
/// pixels inside it, or a half-pixel antialiased edge when `fe` is 0.
pub(crate) fn crop_px(img: &mut Image, x0: f32, x1: f32, y0: f32, y1: f32, fe: f32) {
    let wi = img.w;
    img.px.par_chunks_mut(wi * 4).enumerate().for_each(|(y, row)| {
        let py = y as f32 + 0.5;
        for x in 0..wi {
            let px = x as f32 + 0.5;
            let d = (px - x0).min(x1 - px).min(py - y0).min(y1 - py);
            let a = if fe > 0.0 { (d / fe).clamp(0.0, 1.0) } else { (d + 0.5).clamp(0.0, 1.0) };
            if a < 1.0 {
                for v in &mut row[x * 4..x * 4 + 4] {
                    *v *= a;
                }
            }
        }
    });
}

pub(crate) fn key(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let ultra = e.effect == "ultra_key";
    let kc = if ultra { color(e, "key_color", cx) } else { color(e, "color", cx) };
    let kycc = filmcraft_color::rgb_to_ycbcr(kc[0], kc[1], kc[2], filmcraft_color::Matrix::Bt709);
    let (tol, soft, spill, output) = if ultra {
        let tol = 0.05 + f(e, "tolerance", cx) / 100.0 * 0.25 + f(e, "transparency", cx) / 100.0 * 0.05;
        (tol, 0.05 + f(e, "soften", cx) / 100.0 * 0.2 + f(e, "pedestal", cx) / 100.0 * 0.05, f(e, "spill", cx) / 100.0, choice(e, "output"))
    } else {
        (f(e, "tolerance", cx) / 255.0 * 0.6 + 0.01, f(e, "feather", cx) / 50.0 * 0.2 + 0.01, 0.0, 0)
    };
    let dom = if kc[1] >= kc[0] && kc[1] >= kc[2] {
        1
    } else if kc[2] >= kc[0] {
        2
    } else {
        0
    };
    img.px.par_chunks_mut(4).for_each(|p| {
        if p[3] <= 0.0 {
            return;
        }
        let c = enc([p[0] / p[3], p[1] / p[3], p[2] / p[3]]);
        let ycc = filmcraft_color::rgb_to_ycbcr(c[0], c[1], c[2], filmcraft_color::Matrix::Bt709);
        let d = ((ycc[1] - kycc[1]).powi(2) + (ycc[2] - kycc[2]).powi(2)).sqrt() + (ycc[0] - kycc[0]).abs() * 0.15;
        let alpha = ((d - tol) / soft).clamp(0.0, 1.0);
        let mut o = c;
        if spill > 0.0 {
            let others = (o[(dom + 1) % 3] + o[(dom + 2) % 3]) / 2.0;
            if o[dom] > others {
                o[dom] -= (o[dom] - others) * spill;
            }
        }
        let a = p[3] * alpha;
        let lo = dec(o);
        match output {
            1 => {
                p.copy_from_slice(&[alpha * p[3], alpha * p[3], alpha * p[3], p[3]]);
            }
            _ => {
                p[0] = lo[0] * a;
                p[1] = lo[1] * a;
                p[2] = lo[2] * a;
                p[3] = a;
            }
        }
    });
}

/// The grading signal of the effect's section: HDR White (`white_id`) applies in HDR working
/// spaces only.
pub(crate) fn grade_space(e: &EffectInstance, cx: &FxCtx, white_id: &str) -> GradeSpace {
    GradeSpace::new(cx.working, f(e, white_id, cx))
}

/// Run `f` on a grading signal that may exceed 1 (HDR highlights above HDR White) by scaling it
/// into 0…1 first and back afterwards, so operations defined on 0…1 (LUTs, HSL) keep the
/// highlights instead of clipping them. SDR signals are clamped as before.
#[inline]
fn within_unit(v: [f32; 3], hdr: bool, f: impl Fn([f32; 3]) -> [f32; 3]) -> [f32; 3] {
    if !hdr {
        return f(v.map(|q| q.clamp(0.0, 1.0)));
    }
    let m = v[0].max(v[1]).max(v[2]).max(1.0);
    let o = f(v.map(|q| (q / m).max(0.0)));
    o.map(|q| q * m)
}

/// The luma (encoded, 0..1) down to which the Color Grading highlight / shadow lift scales a pixel by
/// `new luma / luma`, preserving its hue exactly as it always has; below it the scale is held at
/// this luma's and the rest of the lift is added equally to the channels, so a trace of chroma in
/// a near-black pixel is not multiplied into a speck (#2094). About 5/255 in sRGB. Mirrored in
/// `fx.wgsl` (`lumetri_op`).
pub(crate) const LIFT_LUMA_FLOOR: f32 = 0.02;

/// The lift's per-channel scale and equal addition for a pixel of luma `l` lifted to `nl`: the
/// luma lands on `nl` either way (`l * k + add == nl`); at or above [`LIFT_LUMA_FLOOR`] the
/// addition is zero and the scale is the hue-preserving `nl / l`.
#[inline]
pub(crate) fn lift_scale(l: f32, nl: f32) -> (f32, f32) {
    let k = if l > 1e-5 { (nl / l).min(1.0 + (nl - l).max(0.0) / LIFT_LUMA_FLOOR) } else { 1.0 };
    (k, nl - l.max(0.0) * k)
}

/// Lumetri Color: Basic Correction, Creative, Curves, Color Wheels, HSL Secondary, Vignette and
/// Creative ▸ Sharpen, in Premiere's order, on the grading signal (normalised to HDR White in PQ /
/// HLG working spaces, so highlights above it are values above 1).
fn lumetri(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let (basic_on, creative_on, vignette_on) = (on(e, "basic_on"), on(e, "creative_on"), on(e, "vignette_on"));
    let input_lut = if basic_on { crate::luts::resolve(cx.project, text(e, "input_lut")) } else { None };
    let bf = |id: &str| if basic_on { f(e, id, cx) } else { 0.0 };
    // HDR: the sliders work on the PQ / HLG signal normalised to HDR White (cd/m²)
    let gs = grade_space(e, cx, "hdr_white");
    let hdr = gs.is_hdr();
    let specular = if hdr { bf("hdr_specular") / 100.0 } else { 0.0 };
    let temp = bf("temperature") / 100.0;
    let tint = bf("tint") / 100.0;
    let exposure = 2f32.powf(bf("exposure"));
    let contrast = bf("contrast") / 100.0;
    let hl = bf("highlights") / 100.0;
    let sh = bf("shadows") / 100.0;
    let wh = bf("whites") / 100.0;
    let bl = bf("blacks") / 100.0;
    let sat = if basic_on { f(e, "saturation", cx) / 100.0 } else { 1.0 } * if creative_on { f(e, "creative_sat", cx) / 100.0 } else { 1.0 };
    let vib = if creative_on { f(e, "vibrance", cx) / 100.0 } else { 0.0 };
    let faded = if creative_on { f(e, "faded_film", cx) / 100.0 } else { 0.0 };
    let st = color(e, "shadow_tint", cx);
    let ht = color(e, "highlight_tint", cx);
    let va = if vignette_on { f(e, "vignette_amount", cx) } else { 0.0 };
    let vmid = f(e, "vignette_midpoint", cx) / 100.0;
    let vround = f(e, "vignette_roundness", cx) / 100.0;
    let vfeather = f(e, "vignette_feather", cx) / 100.0;
    let sharpen = if creative_on { f(e, "sharpen", cx) / 100.0 } else { 0.0 };
    let gains = [1.0 + 0.35 * temp, 1.0 - 0.3 * tint, 1.0 - 0.35 * temp];
    let (w, h) = (img.w as f32, img.h as f32);
    let aspect = w / h;
    img.map_rgb(|c, x, y| {
        let c = match &input_lut {
            Some(l) => gs.decode(within_unit(gs.encode(c), hdr, |v| l.apply(v))),
            None => c,
        };
        // white balance + exposure in linear light
        let lin = [c[0] * gains[0] * exposure, c[1] * gains[1] * exposure, c[2] * gains[2] * exposure];
        let mut v = gs.encode(lin);
        // whites / blacks: endpoints
        let b0 = -bl * 0.15;
        let w0 = 1.0 - wh * 0.15;
        v = v.map(|q| (q - b0) / (w0 - b0).max(1e-3));
        // highlights / shadows: luma-weighted lift/compress, hue preserving
        let l = 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2];
        let ws = (1.0 - l).clamp(0.0, 1.0).powi(3);
        let whl = l.clamp(0.0, 1.0).powi(3);
        let nl = (l + sh * 0.35 * ws + hl * 0.35 * whl).max(0.0);
        // #2094: scaling by nl / l alone multiplies a near-black pixel's chroma by the whole lift
        // (tens of times), so a trace of blue bleed beside a bright colour came out as a saturated
        // speck; below LIFT_LUMA_FLOOR the scale is held and the rest is added equally
        let (k, add) = lift_scale(l, nl);
        v = v.map(|q| q * k + add);
        // contrast: smooth S-curve around mid grey (HDR: over 0 … HDR White; speculars above it
        // keep their distance from white: they continue from the curve's value at 1 with slope 1,
        // unchanged for positive contrast, moved with white for negative, with no step at white)
        // `white`: where HDR White ends up (1 unless negative contrast moves it down)
        let mut white = 1.0f32;
        if contrast.abs() > 1e-4 {
            let k = 1.0 + contrast;
            let curve = |q: f32| {
                let s = q * q * (3.0 - 2.0 * q);
                if k >= 1.0 { q + (s - q) * (k - 1.0) } else { 0.5 + (q - 0.5) * k }
            };
            let top = curve(1.0);
            if hdr {
                white = top;
            }
            v = v.map(|q| if hdr && q > 1.0 { top + (q - 1.0) } else { curve(q.clamp(0.0, 1.0)) });
        }
        // HDR Specular: brightness of the highlights above (the graded) HDR White
        if specular.abs() > 1e-4 {
            v = v.map(|q| if q > white { white + (q - white) * (1.0 + specular).max(0.0) } else { q });
        }
        // faded film: lift blacks and compress
        if faded > 0.0 {
            v = v.map(|q| q * (1.0 - 0.25 * faded) + 0.12 * faded);
        }
        // split tone
        if creative_on {
            let l2 = (0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2]).clamp(0.0, 1.0);
            for k in 0..3 {
                v[k] += (st[k] - 0.5) * 0.3 * (1.0 - l2) + (ht[k] - 0.5) * 0.3 * l2;
            }
        }
        // saturation & vibrance
        let l3 = 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2];
        let cur_sat = v[0].max(v[1]).max(v[2]) - v[0].min(v[1]).min(v[2]);
        let s = sat * (1.0 + vib * (1.0 - cur_sat.clamp(0.0, 1.0)));
        v = v.map(|q| l3 + (q - l3) * s);
        // vignette
        if va.abs() > 1e-4 {
            let nx = (x as f32 / w - 0.5) * 2.0 * crate::gpufx::lumetri_vignette_aspect(aspect, vround);
            let ny = (y as f32 / h - 0.5) * 2.0;
            let d = (nx * nx + ny * ny).sqrt() / std::f32::consts::SQRT_2;
            let edge = ((d - vmid * 0.9) / (vfeather.max(0.01) * 0.9)).clamp(0.0, 1.0);
            let e2 = edge * edge * (3.0 - 2.0 * edge);
            let k = 1.0 + va * 0.2 * e2;
            v = v.map(|q| if va < 0.0 { q * k.max(0.0) } else { q + (1.0 - q) * (k - 1.0) });
        }
        gs.decode(v)
    });
    lumetri_advanced(img, e, cx);
    hsl_secondary(img, e, cx);
    if sharpen.abs() > 1e-3 {
        unsharp(img, 1.2 * cx.px_scale.max(0.35), sharpen.max(-1.0), 0.0);
    }
}

// ---------- blur kernels ----------

/// Box radii for an n-pass box blur approximating a Gaussian of sigma (Kovesi / Wells).
fn boxes_for_gauss(sigma: f32, n: usize) -> Vec<usize> {
    let wideal = ((12.0 * sigma * sigma / n as f32) + 1.0).sqrt();
    let mut wl = wideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wu = wl + 2;
    let mideal = (12.0 * sigma * sigma - (n as i32 * wl * wl) as f32 - 4.0 * n as f32 * wl as f32 - 3.0 * n as f32) / (-4.0 * wl as f32 - 4.0);
    let m = mideal.round() as i32;
    (0..n as i32).map(|i| (((if i < m { wl } else { wu }) - 1) / 2).max(0) as usize).collect()
}

fn box_rows(px: &mut [f32], w: usize, r: usize, repeat: bool) {
    if r == 0 {
        return;
    }
    px.par_chunks_mut(w * 4).for_each_init(
        || vec![0f32; w * 4],
        |tmp, row| {
            tmp.copy_from_slice(row);
            let inv = 1.0 / (2 * r + 1) as f32;
            let fetch = |i: isize| -> usize { if repeat { i.clamp(0, w as isize - 1) as usize } else { i as usize } };
            let mut acc = [0f32; 4];
            for i in -(r as isize)..=(r as isize) {
                if repeat || (i >= 0 && (i as usize) < w) {
                    let j = fetch(i);
                    for k in 0..4 {
                        acc[k] += tmp[j * 4 + k];
                    }
                }
            }
            for x in 0..w {
                for k in 0..4 {
                    row[x * 4 + k] = acc[k] * inv;
                }
                let out_i = x as isize - r as isize;
                let in_i = x as isize + r as isize + 1;
                if repeat || out_i >= 0 {
                    let j = fetch(out_i);
                    for k in 0..4 {
                        acc[k] -= tmp[j * 4 + k];
                    }
                }
                if repeat || (in_i as usize) < w {
                    let j = fetch(in_i);
                    for k in 0..4 {
                        acc[k] += tmp[j * 4 + k];
                    }
                }
            }
        },
    );
}

fn transpose(img: &Image) -> Image {
    let (w, h) = (img.w, img.h);
    let mut out = Image::new(h, w);
    const B: usize = 32;
    out.px.par_chunks_mut(h * 4 * B).enumerate().for_each(|(bi, chunk)| {
        let x0 = bi * B;
        let rows = chunk.len() / (h * 4);
        for y in 0..h {
            for dx in 0..rows {
                let x = x0 + dx;
                let s = (y * w + x) * 4;
                let d = (dx * h + y) * 4;
                chunk[d..d + 4].copy_from_slice(&img.px[s..s + 4]);
            }
        }
    });
    out
}

/// Gaussian blur via 3 box passes per axis (O(1) per pixel for any radius).
pub fn gaussian(img: &mut Image, sigma_x: f32, sigma_y: f32, repeat_edge: bool) {
    let (rx, ry) = gaussian_boxes(img.w, img.h, sigma_x, sigma_y);
    box_blur(img, &rx, &ry, repeat_edge);
}

/// The box radii [`gaussian`] runs on a `w`×`h` image, per axis (empty: that axis is untouched).
pub(crate) fn gaussian_boxes(w: usize, h: usize, sigma_x: f32, sigma_y: f32) -> (Vec<u32>, Vec<u32>) {
    // beyond a few image sizes every radius gives the same (flat) result; cap to keep box sizes sane
    let sigma_x = if sigma_x.is_finite() { sigma_x.min(w.max(8) as f32 * 2.0) } else { 0.0 };
    let sigma_y = if sigma_y.is_finite() { sigma_y.min(h.max(8) as f32 * 2.0) } else { 0.0 };
    let radii = |s: f32| if s > 0.3 { boxes_for_gauss(s, 3).into_iter().map(|r| r.min(u32::MAX as usize) as u32).collect() } else { Vec::new() };
    (radii(sigma_x), radii(sigma_y))
}

/// Box passes of radii `rx` along rows, then `ry` along columns.
pub(crate) fn box_blur(img: &mut Image, rx: &[u32], ry: &[u32], repeat_edge: bool) {
    for r in rx {
        box_rows(&mut img.px, img.w, *r as usize, repeat_edge);
    }
    if !ry.is_empty() {
        let mut t = transpose(img);
        for r in ry {
            box_rows(&mut t.px, t.w, *r as usize, repeat_edge);
        }
        *img = transpose(&t);
    }
}

pub(crate) fn unsharp(img: &mut Image, radius: f32, amount: f32, threshold: f32) {
    let (rx, ry) = gaussian_boxes(img.w, img.h, radius, radius);
    unsharp_boxes(img, &rx, &ry, amount, threshold);
}

/// Unsharp mask against a repeat-edge box-Gaussian of radii `rx` / `ry`.
pub(crate) fn unsharp_boxes(img: &mut Image, rx: &[u32], ry: &[u32], amount: f32, threshold: f32) {
    let mut blurred = img.clone();
    box_blur(&mut blurred, rx, ry, true);
    img.px.par_chunks_mut(4).zip(blurred.px.par_chunks(4)).for_each(|(p, bq)| {
        for k in 0..3 {
            let d = p[k] - bq[k];
            if d.abs() >= threshold * p[3] {
                p[k] = (p[k] + d * amount).clamp(0.0, p[3].max(p[k] + d * amount).max(0.0));
                p[k] = p[k].max(0.0);
            }
        }
    });
}

/// Average of `steps` edge-clamped bilinear taps along (dx, dy), centred on each pixel (no-op
/// below 2 steps).
pub(crate) fn directional_taps(img: &mut Image, dx: f32, dy: f32, steps: usize) {
    if steps < 2 {
        return;
    }
    let src = img.clone();
    let w = img.w;
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut acc = [0f32; 4];
            for s in 0..steps {
                let t = s as f32 / (steps - 1) as f32 - 0.5;
                let p = src.sample_bilinear_clamped(x as f32 + 0.5 + dx * t, y as f32 + 0.5 + dy * t);
                for k in 0..4 {
                    acc[k] += p[k];
                }
            }
            for k in 0..4 {
                row[x * 4 + k] = acc[k] / steps as f32;
            }
        }
    });
}

pub(crate) fn median(img: &mut Image, r: isize) {
    let src = img.clone();
    let w = img.w;
    img.px.par_chunks_mut(w * 4).enumerate().for_each_init(Vec::new, |buf: &mut Vec<f32>, (y, row)| {
        for x in 0..w {
            for k in 0..4 {
                buf.clear();
                for dy in -r..=r {
                    for dx in -r..=r {
                        buf.push(src.get_clamped(x as isize + dx, y as isize + dy)[k]);
                    }
                }
                let mid = buf.len() / 2;
                buf.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
                row[x * 4 + k] = buf[mid];
            }
        }
    });
}

pub(crate) fn mosaic(img: &mut Image, bx: usize, by: usize) {
    let (w, h) = (img.w, img.h);
    let bw = (w as f32 / bx as f32).max(1.0);
    let bh = (h as f32 / by as f32).max(1.0);
    let src = img.clone();
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        let cy = ((y as f32 / bh).floor() + 0.5) * bh;
        for x in 0..w {
            let cxp = ((x as f32 / bw).floor() + 0.5) * bw;
            let p = src.sample_bilinear_clamped(cxp, cy);
            row[x * 4..x * 4 + 4].copy_from_slice(&p);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::median_radius;

    /// A project file's Median radius stays within the parameter's 0–100 range (scaled to the
    /// working image) and the image: 1e9 used to run a radius-sized window over every pixel.
    #[test]
    fn median_radius_stays_in_the_parameter_range() {
        assert_eq!(median_radius(1e9, 1.0, 4096), 100);
        assert_eq!(median_radius(1e9, 0.5, 4096), 50);
        assert_eq!(median_radius(1e9, 1.0, 40), 40);
        assert_eq!(median_radius(12.0, 1.0, 4096), 12, "Radius above 4 keeps its full size");
        assert_eq!(median_radius(f32::NAN, 1.0, 4096), 0);
        assert_eq!(median_radius(-3.0, 1.0, 4096), 0);
        assert_eq!(median_radius(8.0, f32::INFINITY, 4096), 8);
    }

    #[test]
    fn compression_artifacts_quantizes_chroma_and_preserves_alpha_on_partial_blocks() {
        assert_eq!(compression_artifacts_block_size(8.0, 0.5, 4096), 4);
        assert_eq!(compression_artifacts_block_size(16.0, 0.5, 4096), 8);
        assert_eq!(compression_artifacts_block_size(16.0, 2.0, 4096), 32);
        assert_eq!(compression_artifacts_block_size(100.0, 2.0, 4096), 64);
        let mut img = Image::new(9, 7);
        for y in 0..img.h {
            for x in 0..img.w {
                let i = (y * img.w + x) * 4;
                let a = if x == 8 && y == 6 {
                    0.0
                } else if x == 0 && y == 0 {
                    0.1
                } else {
                    1.0
                };
                img.px[i..i + 4].copy_from_slice(&[x as f32 / 8.0 * a, y as f32 / 6.0 * a, ((x + y) % 3) as f32 / 2.0 * a, a]);
            }
        }
        let original = img.clone();
        compression_artifacts(&mut img, 8, 70.0);
        assert_ne!(img.px, original.px, "positive strength creates visible block/quantization changes");
        assert_eq!(img.get(8, 6)[3], 0.0, "transparent pixels stay transparent");
        for (before, after) in original.px.as_chunks::<4>().0.iter().zip(img.px.as_chunks::<4>().0) {
            assert_eq!(before[3], after[3], "coverage is preserved");
            assert!(after.iter().all(|v| v.is_finite()), "odd edge tiles remain finite");
        }
        let mut neutral = original.clone();
        compression_artifacts(&mut neutral, 8, 0.0);
        assert_eq!(neutral, original, "zero strength is the identity");

        let mut subtle = original.clone();
        compression_artifacts(&mut subtle, 8, 1.0);
        let mut strong = original.clone();
        compression_artifacts(&mut strong, 8, 100.0);
        let change = |a: &Image| a.px.iter().zip(&original.px).map(|(x, y)| (x - y).abs()).sum::<f32>();
        assert!(change(&subtle) > 0.0 && change(&subtle) < change(&strong), "strength scales continuously from neutral");

        let mut grey = Image::new(9, 7);
        for y in 0..grey.h {
            for x in 0..grey.w {
                let v = ((x * 3 + y * 5) % 11) as f32 / 10.0;
                let i = (y * grey.w + x) * 4;
                grey.px[i..i + 4].copy_from_slice(&[v, v, v, 1.0]);
            }
        }
        let before = grey.clone();
        compression_artifacts(&mut grey, 8, 100.0);
        assert_ne!(grey.px, before.px, "luma blocks create a visible effect on grayscale input");
        assert_ne!(grey.get(1, 2)[0], grey.get(2, 2)[0], "within-block texture remains unlike a flat-color mosaic");
    }

    #[test]
    fn compression_artifacts_preserves_mean_for_both_downsampled_stripe_phases() {
        for phase in 0..2 {
            let mut stripes = Image::new(16, 8);
            for y in 0..stripes.h {
                for x in 0..stripes.w {
                    let value = if (x + phase) % 2 == 0 { 0.1 } else { 0.9 };
                    let i = (y * stripes.w + x) * 4;
                    stripes.px[i..i + 4].copy_from_slice(&[value, value, value, 1.0]);
                }
            }
            let original = stripes.clone();
            compression_artifacts(&mut stripes, 16, 100.0);
            let mean = |image: &Image| image.px.as_chunks::<4>().0.iter().map(|p| p[0]).sum::<f32>() / (image.w * image.h) as f32;
            assert!((mean(&stripes) - mean(&original)).abs() < 0.02, "phase {phase} retains DC brightness");
            assert_ne!(stripes.px, original.px, "phase {phase} retains source detail for frequency quantization");
            for (before, after) in original.px.as_chunks::<4>().0.iter().zip(stripes.px.as_chunks::<4>().0) {
                assert_eq!(before[3], after[3], "phase {phase} preserves alpha");
            }
        }
        let authored8 = compression_artifacts_block_size(8.0, 0.5, 16);
        let authored16 = compression_artifacts_block_size(16.0, 0.5, 16);
        assert_eq!((authored8, authored16), (4, 8));
        assert_ne!(authored8, authored16, "half-scale effect values select distinct working footprints");
    }

    #[test]
    fn compression_artifacts_area_sampling_keeps_thin_translucent_coverage() {
        let mut image = Image::new(16, 16);
        for y in 0..image.h {
            for x in 0..image.w {
                let i = (y * image.w + x) * 4;
                if x % 2 == 1 {
                    image.px[i..i + 4].copy_from_slice(&[0.25, 0.0, 0.0, 0.25]);
                } else {
                    image.px[i..i + 4].copy_from_slice(&[0.05, 0.05, 0.05, 1.0]);
                }
            }
        }
        let original = image.clone();
        compression_artifacts(&mut image, 16, 100.0);
        assert_eq!(
            image.px.as_chunks::<4>().0.iter().map(|p| p[3]).collect::<Vec<_>>(),
            original.px.as_chunks::<4>().0.iter().map(|p| p[3]).collect::<Vec<_>>()
        );
        let mean = |img: &Image, channel: usize| img.px.as_chunks::<4>().0.iter().map(|p| p[channel]).sum::<f32>() / (img.w * img.h) as f32;
        assert!((mean(&image, 0) - mean(&original, 0)).abs() < 0.02, "area filtering preserves red energy from thin translucent stripes");
        assert!(mean(&image, 0) > mean(&image, 1), "the semitransparent red stripes contribute to the sampled chroma");
    }

    #[test]
    fn compression_artifacts_preserves_mean_for_fractional_block_footprints() {
        for phase in [0, 2] {
            for transpose in [false, true] {
                let mut image = Image::new(12, 12);
                for y in 0..image.h {
                    for x in 0..image.w {
                        let position = if transpose { y } else { x };
                        let value = if (position + phase) % 3 == 2 { 0.9 } else { 0.1 };
                        let i = (y * image.w + x) * 4;
                        image.px[i..i + 4].copy_from_slice(&[value, value, value, 1.0]);
                    }
                }
                let original = image.clone();
                compression_artifacts(&mut image, 12, 100.0);
                let mean = |img: &Image| img.px.as_chunks::<4>().0.iter().map(|p| p[0]).sum::<f32>() / (img.w * img.h) as f32;
                assert!((mean(&image) - mean(&original)).abs() < 0.02, "phase {phase}, transpose {transpose} preserves source mean");
                assert_ne!(image.px, original.px, "phase {phase}, transpose {transpose} still shows high-frequency damage");
            }
        }
    }

    use super::*;
    use filmcraft_project::find_effect;

    fn cx() -> FxCtx<'static> {
        FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds: 0.0,
            timecode: "00:00:01:00",
            clip_name: "x",
            project: None,
            env: None,
            frame_rate: 24.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        }
    }

    #[test]
    fn every_effect_runs_and_stays_finite() {
        for def in filmcraft_project::effect_defs() {
            if def.kind != filmcraft_project::EffectKind::Video || def.intrinsic {
                continue;
            }
            let mut img = Image::filled(24, 16, [0.2, 0.4, 0.1, 1.0]);
            let mut e = def.instance();
            // push params away from identity so code paths run
            for (id, p) in e.params.iter_mut() {
                if let ParamValue::Float(v) = &mut p.value
                    && let Some(filmcraft_project::ParamKind::Float { soft_max, .. }) = def.param(id).map(|d| &d.kind)
                {
                    *v = (*v + soft_max * 0.3).min(*soft_max);
                }
            }
            apply(&mut img, &e, &cx());
            assert!(img.px.iter().all(|v| v.is_finite()), "{}", def.id);
        }
    }

    #[test]
    fn gaussian_preserves_mean_and_blurs() {
        let mut img = Image::new(64, 64);
        for y in 28..36 {
            for x in 28..36 {
                let i = (y * 64 + x) * 4;
                img.px[i..i + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
            }
        }
        let sum0: f32 = img.px.iter().sum();
        gaussian(&mut img, 4.0, 4.0, false);
        let sum1: f32 = img.px.iter().sum();
        assert!((sum0 - sum1).abs() / sum0 < 0.02, "{sum0} {sum1}");
        assert!(img.get(32, 32)[0] < 0.9 && img.get(24, 32)[0] > 0.01);
    }

    /// Key Out Brights measures the thresholds from white: a 75 % grey with Cutoff 60 / Threshold 80
    /// is 25 % from white, below the Cutoff, so it is keyed out (alpha 0), not left at 0.25.
    #[test]
    fn luma_key_inverted_thresholds_are_measured_from_white() {
        let alpha_at = |srgb: f32, invert: bool| {
            let l = srgb_to_linear(srgb);
            let mut img = Image::filled(1, 1, [l, l, l, 1.0]);
            let mut e = find_effect("luma_key").unwrap().instance();
            e.params.get_mut("threshold").unwrap().value = ParamValue::Float(80.0);
            e.params.get_mut("cutoff").unwrap().value = ParamValue::Float(60.0);
            e.params.get_mut("invert").unwrap().value = ParamValue::Bool(invert);
            apply(&mut img, &e, &cx());
            img.get(0, 0)[3]
        };
        assert!(alpha_at(0.75, true).abs() < 1e-4, "75 % is 25 % from white: keyed out, got {}", alpha_at(0.75, true));
        // the ramp mirrored: opaque up to 20 %, transparent from 40 %, half way at 30 %
        assert!(alpha_at(0.15, true) > 0.99, "darks stay");
        assert!((alpha_at(0.30, true) - 0.5).abs() < 1e-3, "mid ramp: {}", alpha_at(0.30, true));
        assert!(alpha_at(0.40, true).abs() < 1e-4);
        // the normal ramp is unchanged (transparent to 60 %, half way at 70 %)
        assert!((alpha_at(0.70, false) - 0.5).abs() < 1e-3);
    }

    /// Luma Key keys out darks by default; "Key Out Brights" keys out the light side instead, and a
    /// project saved before the option existed keeps the old behaviour.
    #[test]
    fn luma_key_can_key_out_brights() {
        let run = |invert: Option<bool>| {
            let mut img = Image::new(2, 1);
            img.px[0..4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
            img.px[4..8].copy_from_slice(&[0.01, 0.01, 0.01, 1.0]);
            let mut e = find_effect("luma_key").unwrap().instance();
            e.params.get_mut("threshold").unwrap().value = ParamValue::Float(40.0);
            e.params.get_mut("cutoff").unwrap().value = ParamValue::Float(20.0);
            match invert {
                Some(v) => e.params.get_mut("invert").unwrap().value = ParamValue::Bool(v),
                None => {
                    e.params.remove("invert");
                }
            }
            apply(&mut img, &e, &cx());
            (img.get(0, 0)[3], img.get(1, 0)[3])
        };
        assert_eq!(run(Some(false)), (1.0, 0.0), "default keys out the dark grey");
        assert_eq!(run(None), (1.0, 0.0), "a project without the param renders as before");
        assert_eq!(run(Some(true)), (0.0, 1.0), "inverted keys out the white, keeps the grey");
    }

    /// #3465: Three-Way Color Corrector is the identity at its defaults, each wheel moves only its
    /// own tonal range, and Saturation 0 is grey.
    #[test]
    fn three_way_color_corrector_works_per_tonal_range() {
        let run = |set: &[(&str, f64)], c: [f32; 3]| {
            let mut img = Image::filled(2, 2, [c[0], c[1], c[2], 1.0]);
            let mut e = find_effect("three_way_color").unwrap().instance();
            for (k, v) in set {
                e.params.get_mut(*k).unwrap().value = ParamValue::Float(*v);
            }
            apply(&mut img, &e, &cx());
            let p = img.get(0, 0);
            [p[0], p[1], p[2]]
        };
        let (dark, mid, bright) = ([0.02f32; 3], [0.2f32; 3], [0.9f32; 3]);
        for c in [dark, mid, bright, [0.1, 0.4, 0.7]] {
            let o = run(&[], c);
            assert!(o.iter().zip(c).all(|(a, b)| (a - b).abs() < 1e-4), "{c:?} -> {o:?}");
        }
        // a red shadow wheel (hue 0) tints the dark pixel red, leaves the bright one alone
        let sh = [("shadow_hue", 0.0), ("shadow_balance", 80.0)];
        let d = run(&sh, dark);
        assert!(d[0] > dark[0] + 0.01 && d[2] < d[0], "{d:?}");
        let b = run(&sh, bright);
        assert!((b[0] - bright[0]).abs() < 1e-3, "{b:?}");
        // a highlight level lift brightens the bright pixel only
        let hl = [("hi_level", 50.0)];
        assert!(run(&hl, bright)[0] > bright[0] + 0.01 || bright[0] > 0.99);
        assert!((run(&hl, dark)[0] - dark[0]).abs() < 1e-3);
        // no saturation: grey
        let g = run(&[("saturation", 0.0)], [0.1, 0.4, 0.7]);
        assert!((g[0] - g[1]).abs() < 1e-4 && (g[1] - g[2]).abs() < 1e-4, "{g:?}");
    }

    /// #3465 review: the default Three-Way Color Corrector leaves HDR values (2.0) untouched, a
    /// changed control keeps the headroom of a bright pixel, and overlapping tonal ranges (the
    /// shadow edge above the highlight edge) apply each adjustment at most once in total.
    #[test]
    fn three_way_keeps_hdr_and_normalises_overlapping_ranges() {
        let run = |set: &[(&str, f64)], c: [f32; 3]| {
            let mut img = Image::filled(1, 1, [c[0], c[1], c[2], 1.0]);
            let mut e = find_effect("three_way_color").unwrap().instance();
            for (k, v) in set {
                e.params.get_mut(*k).unwrap().value = ParamValue::Float(*v);
            }
            apply(&mut img, &e, &cx());
            let p = img.get(0, 0);
            [p[0], p[1], p[2]]
        };
        assert_eq!(run(&[], [2.0, 0.5, 1.5]), [2.0, 0.5, 1.5], "default is the identity, HDR included");
        assert!(run(&[("mid_level", 10.0)], [2.0, 2.0, 2.0])[0] > 1.5, "a changed control does not clamp HDR");
        // overlapping ranges: a mid-grey in both would take the full level twice
        let both = run(
            &[("shadow_threshold", 100.0), ("shadow_softness", 0.0), ("hi_threshold", 0.0), ("hi_softness", 0.0), ("shadow_level", 40.0), ("hi_level", 40.0)],
            [0.2, 0.2, 0.2],
        );
        let one = run(&[("shadow_level", 40.0), ("shadow_threshold", 100.0), ("shadow_softness", 0.0)], [0.2, 0.2, 0.2]);
        assert!((both[0] - one[0]).abs() < 1e-3, "weights sum to one: {both:?} vs {one:?}");
    }

    #[test]
    fn flip_and_crop() {
        let mut img = Image::new(4, 1);
        img.px[0..4].copy_from_slice(&[1.0, 0.0, 0.0, 1.0]);
        apply(&mut img, &find_effect("horizontal_flip").unwrap().instance(), &cx());
        assert_eq!(img.get(3, 0), [1.0, 0.0, 0.0, 1.0]);
        let mut e = find_effect("crop").unwrap().instance();
        e.params.get_mut("right").unwrap().value = ParamValue::Float(50.0);
        apply(&mut img, &e, &cx());
        assert_eq!(img.get(3, 0)[3], 0.0);
    }

    #[test]
    fn identity_lumetri_is_identity() {
        let mut img = Image::filled(8, 8, [0.18, 0.3, 0.05, 1.0]);
        let before = img.clone();
        apply(&mut img, &find_effect("lumetri").unwrap().instance(), &cx());
        for (a, b) in img.px.iter().zip(&before.px) {
            assert!((a - b).abs() < 2e-3, "{a} {b}");
        }
    }

    /// #2094: at and above the luma floor (0.02 encoded, about 5/255) the lift is exactly what it
    /// always was, the hue-preserving scale `new luma / luma`: a lit shadow pixel at Shadows 50
    /// keeps its channel ratios and lands on the same values as the plain scale; a pixel just
    /// below the floor is continuous with one just above.
    #[test]
    fn lumetri_shadow_lift_is_unchanged_at_and_above_the_luma_floor() {
        let mut e = find_effect("lumetri").unwrap().instance();
        e.params.get_mut("shadows").unwrap().value = ParamValue::Float(50.0);
        // a warm shadow pixel: sRGB about (0.12, 0.09, 0.055), luma 0.097 encoded, well above the floor
        let lit = dec([0.12, 0.09, 0.055]);
        let mut img = Image::new(1, 1);
        img.px[0..4].copy_from_slice(&[lit[0], lit[1], lit[2], 1.0]);
        apply(&mut img, &e, &cx());
        let out = img.get(0, 0);
        // the lift as it always was: the encoded pixel scaled by new luma / luma, nothing added
        let v = enc(lit);
        let l = 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2];
        let nl = l + 0.5 * 0.35 * (1.0 - l).powi(3);
        let (k, add) = lift_scale(l, nl);
        assert!((k - nl / l).abs() < 1e-6 && add.abs() < 1e-6, "above the floor the lift is the plain scale: k {k} add {add}");
        let expected = dec([v[0] * k, v[1] * k, v[2] * k]);
        for c in 0..3 {
            assert!((out[c] - expected[c]).abs() < 2e-3, "channel {c}: {out:?} vs {expected:?}");
        }
        // continuity at the floor: the two sides of it give the same scale and addition
        let (k_at, add_at) = lift_scale(LIFT_LUMA_FLOOR, LIFT_LUMA_FLOOR + 0.1);
        let (k_under, add_under) = lift_scale(LIFT_LUMA_FLOOR - 1e-4, LIFT_LUMA_FLOOR - 1e-4 + 0.1);
        assert!((k_at - k_under).abs() < 0.05 && (add_at - add_under).abs() < 1e-3, "{k_at} {k_under} {add_at} {add_under}");
    }

    /// #2094: a Shadows lift on a near-black pixel carrying a trace of blue (4:2:0 chroma bleed
    /// beside a bright orange) lifts it towards grey instead of scaling the trace into a saturated
    /// blue speck, and black lifts by the same amount as near-black (no step between them).
    #[test]
    fn lumetri_shadow_lift_does_not_amplify_near_black_chroma() {
        let mut e = find_effect("lumetri").unwrap().instance();
        e.params.get_mut("shadows").unwrap().value = ParamValue::Float(8.0);
        // linear light: about (0, 2, 6) of 255 in sRGB with the red driven slightly negative by a
        // 4:2:0 chroma sample shared with the bright neighbour
        let mut img = Image::new(3, 1);
        img.px[0..4].copy_from_slice(&[-0.001, 0.0006, 0.0018, 1.0]);
        img.px[4..8].copy_from_slice(&[0.0, 0.0, 0.0, 1.0]);
        img.px[8..12].copy_from_slice(&[0.001, 0.001, 0.001, 1.0]);
        apply(&mut img, &e, &cx());
        let (bleed, black, near) = (img.get(0, 0), img.get(1, 0), img.get(2, 0));
        // it used to come out at about (0, 5, 44) of 255; now near (0, 10, 20): a lifted near-black
        assert!(bleed[2] - bleed[0].max(bleed[1]) < 0.01, "blue speck: {bleed:?}");
        assert!(black[0] > 0.001 && (black[0] - black[1]).abs() < 1e-5, "black not lifted neutrally: {black:?}");
        assert!((near[0] - black[0]).abs() < 0.002, "step between black {black:?} and near-black {near:?}");
    }

    /// Luma vs Sat pulling the highlights to grey leaves a saturated dark colour alone: the
    /// curve's axis runs from black to white and does not wrap around.
    #[test]
    fn luma_vs_sat_highlight_point_leaves_shadows_saturated() {
        let mut e = find_effect("lumetri").unwrap().instance();
        e.params.get_mut("luma_vs_sat").unwrap().value = filmcraft_project::ParamValue::Curve(vec![[0.5, 0.5], [0.9, 0.0]]);
        let dark_red = [0.02, 0.0005, 0.0005, 1.0];
        let mut img = Image::filled(1, 1, dark_red);
        apply(&mut img, &e, &cx());
        let s = |p: &[f32]| {
            let c = [p[0], p[1], p[2]].map(linear_to_srgb);
            rgb_to_hsl(c[0], c[1], c[2])[1]
        };
        let (before, after) = (s(&dark_red), s(&img.px));
        assert!((after - before).abs() < 1e-3, "shadow saturation {before} became {after}");
    }

    /// Keyframes curve `id` as `effects.toggleAnimation` then `effects.setParam` do (`first` at
    /// 0 s, `second` at 4 s) and renders each keyframe's frame: it must equal the same curve left
    /// static, differ from no curve, and stay off the GPU shader, which has no curves.
    fn assert_keyframed_curve_renders_like_static(id: &str, first: &[[f32; 2]], second: &[[f32; 2]]) {
        let later = Tick(4 * filmcraft_time::TICKS_PER_SECOND);
        let lumetri = find_effect("lumetri").unwrap();
        let orange = dec([0.6, 0.45, 0.3]);
        let render = |e: &EffectInstance, t: Tick| {
            let mut img = Image::filled(2, 2, [orange[0], orange[1], orange[2], 1.0]);
            apply(&mut img, e, &FxCtx { t, ..cx() });
            img.px
        };
        let plain = render(&lumetri.instance(), Tick::ZERO);
        let mut animated = lumetri.instance();
        let p = animated.params.get_mut(id).unwrap();
        p.toggle_animation(Tick::ZERO);
        p.set_at(Tick::ZERO, ParamValue::Curve(first.to_vec()));
        p.set_at(later, ParamValue::Curve(second.to_vec()));
        let mut frames = Vec::new();
        for (t, curve) in [(Tick::ZERO, first), (later, second)] {
            let mut unanimated = lumetri.instance();
            unanimated.params.get_mut(id).unwrap().value = ParamValue::Curve(curve.to_vec());
            let want = render(&unanimated, t);
            assert_ne!(want, plain, "{id}: the static curve changes the picture");
            let got = render(&animated, t);
            assert_eq!(got, want, "{id} at {t:?}: the keyframed curve renders as the static one");
            let op = crate::gpufx::FxOp::eval(&animated, &FxCtx { t, ..cx() }, 2, 2);
            assert!(!op.is_some_and(|op| op.gpu_ok()), "{id} at {t:?}: planned for the GPU shader, which has no curves");
            frames.push(got);
        }
        assert_ne!(frames[0], frames[1], "{id}: the picture follows the keyframes");
    }

    /// #4417: a keyframed RGB curve (Red, as reported) renders the keyframe that applies at the
    /// frame time; it used to render the unanimated identity curve, as if there were no curve.
    #[test]
    fn lumetri_keyframed_rgb_curve_renders_at_the_frame_time() {
        assert_keyframed_curve_renders_like_static("curve_red", &[[0.0, 0.0], [0.5, 0.8], [1.0, 1.0]], &[[0.0, 0.0], [0.5, 0.2], [1.0, 1.0]]);
    }

    /// #4417: the hue and "vs Sat" curves are read the same way and have no points by default: a
    /// keyframed Hue vs Sat curve renders at the frame time too.
    #[test]
    fn lumetri_keyframed_hue_curve_renders_at_the_frame_time() {
        assert_keyframed_curve_renders_like_static("hue_vs_sat", &[[0.5, 0.9]], &[[0.5, 0.2]]);
    }
}

/// Monotone cubic (Fritsch–Carlson) interpolation through sorted control points, as a LUT of `n`
/// entries over x ∈ [0, 1]. Monotone curves never overshoot, which keeps tone curves well-behaved.
pub fn curve_lut(points: &[[f32; 2]], n: usize) -> Vec<f32> {
    let mut pts: Vec<[f32; 2]> = points.to_vec();
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
    pts.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-6);
    if pts.len() < 2 {
        let y = pts.first().map_or(0.0, |p| p[1]);
        return if pts.is_empty() { (0..n).map(|i| i as f32 / (n - 1) as f32).collect() } else { vec![y; n] };
    }
    let m = pts.len();
    let d: Vec<f32> = (0..m - 1).map(|i| (pts[i + 1][1] - pts[i][1]) / (pts[i + 1][0] - pts[i][0]).max(1e-6)).collect();
    let mut t = vec![0f32; m];
    t[0] = d[0];
    t[m - 1] = d[m - 2];
    for i in 1..m - 1 {
        t[i] = if d[i - 1] * d[i] <= 0.0 { 0.0 } else { (d[i - 1] + d[i]) / 2.0 };
    }
    for i in 0..m - 1 {
        if d[i].abs() < 1e-9 {
            t[i] = 0.0;
            t[i + 1] = 0.0;
            continue;
        }
        let a = t[i] / d[i];
        let b = t[i + 1] / d[i];
        let h = a * a + b * b;
        if h > 9.0 {
            let k = 3.0 / h.sqrt();
            t[i] = k * a * d[i];
            t[i + 1] = k * b * d[i];
        }
    }
    (0..n)
        .map(|j| {
            let x = j as f32 / (n - 1) as f32;
            if x <= pts[0][0] {
                return pts[0][1];
            }
            if x >= pts[m - 1][0] {
                return pts[m - 1][1];
            }
            let i = pts.partition_point(|p| p[0] <= x) - 1;
            let hh = pts[i + 1][0] - pts[i][0];
            let u = (x - pts[i][0]) / hh;
            let (h00, h10, h01, h11) = (2.0 * u * u * u - 3.0 * u * u + 1.0, u * u * u - 2.0 * u * u + u, -2.0 * u * u * u + 3.0 * u * u, u * u * u - u * u);
            h00 * pts[i][1] + h10 * hh * t[i] + h01 * pts[i + 1][1] + h11 * hh * t[i + 1]
        })
        .collect()
}

/// Periodic (hue) curve: points around the colour wheel, neutral 0.5 where there are none.
/// Entry `i` of the `n` entries is the curve at hue `i / (n - 1)`, so the first and last entries
/// are both red and equal.
pub fn hue_lut(points: &[[f32; 2]], n: usize) -> Option<Vec<f32>> {
    if points.is_empty() {
        return None;
    }
    // wrap: repeat points one period left and right, map -1..2 onto 0..1 and sample it with
    // 3n - 2 entries, whose spacing is exactly one n-entry step over 0..1: entries n-1 ..= 2n-2
    // are hues 0 ..= 1
    let mut ext = Vec::new();
    for off in [-1.0f32, 0.0, 1.0] {
        for p in points {
            ext.push([(p[0] + off + 1.0) / 3.0, p[1]]);
        }
    }
    let lut = curve_lut(&ext, 3 * n - 2);
    Some(lut[n - 1..2 * n - 1].to_vec())
}

/// Color Grading's other "vs Sat" curves (Luma vs Sat, Sat vs Sat): neutral 0.5 where there are no
/// points, like the hue curves, but over a straight 0..1 axis. Black and white are not neighbours,
/// so the curve does not wrap; it stays flat beyond its outermost points.
pub fn vs_sat_lut(points: &[[f32; 2]], n: usize) -> Option<Vec<f32>> {
    (!points.is_empty()).then(|| curve_lut(points, n))
}

/// Curve `id` at the frame time: a keyframed curve holds each keyframe until the next (curve
/// points do not interpolate).
pub(crate) fn curve_param(e: &EffectInstance, id: &str, cx: &FxCtx) -> Option<Vec<[f32; 2]>> {
    e.param(id).and_then(|p| match p.value_at(cx.t) {
        ParamValue::Curve(c) => Some(c),
        _ => None,
    })
}

pub(crate) fn is_identity_curve(c: &[[f32; 2]]) -> bool {
    c.iter().all(|p| (p[0] - p[1]).abs() < 1e-4)
}

/// Wheel offset (zero-mean RGB direction for a wheel position).
pub(crate) fn wheel_rgb(v: Vec2) -> [f32; 3] {
    let len = (v.x * v.x + v.y * v.y).sqrt().min(1.0) as f32;
    if len < 1e-5 {
        return [0.0; 3];
    }
    let a = (v.y).atan2(v.x) as f32;
    let tau = std::f32::consts::TAU;
    [a.cos() * len, (a - tau / 3.0).cos() * len, (a + tau / 3.0).cos() * len]
}

/// Looks: our own procedural grades (no third-party LUTs), applied on display-encoded colour.
pub fn apply_look(look: u32, c: [f32; 3]) -> [f32; 3] {
    let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let mix = |a: [f32; 3], b: [f32; 3], k: f32| [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k];
    let s_curve = |v: f32, k: f32| {
        let x = v.clamp(0.0, 1.0);
        x + (x * x * (3.0 - 2.0 * x) - x) * k
    };
    match look {
        1 => {
            // teal shadows, orange highlights
            let shadow = [0.0, 0.08, 0.1];
            let high = [0.1, 0.04, -0.06];
            let c = [c[0] + shadow[0] * (1.0 - l) + high[0] * l, c[1] + shadow[1] * (1.0 - l) + high[1] * l, c[2] + shadow[2] * (1.0 - l) + high[2] * l];
            c.map(|v| s_curve(v, 0.35))
        }
        2 => {
            let c = [c[0] * 1.06 + 0.02, c[1] * 1.0 + 0.01, c[2] * 0.9];
            mix(c, [l, l, l], 0.15).map(|v| v * 0.94 + 0.04)
        }
        3 => [c[0] * 0.9, c[1] * 0.98, c[2] * 1.1 + 0.02].map(|v| s_curve(v, 0.2)),
        4 => mix(c, [l, l, l], 0.55).map(|v| s_curve(v, 0.6)),
        5 => mix(c, [l, l, l], 0.25).map(|v| 0.08 + v * 0.84),
        6 => [l, l, l].map(|v| s_curve(v, 0.3)),
        7 => [c[0] * 1.1 + 0.03, c[1] * 1.02 + 0.01, c[2] * 0.82].map(|v| s_curve(v, 0.15)),
        8 => [c[0] * 0.75, c[1] * 0.85, c[2] * 1.15].map(|v| v * 0.8),
        _ => c,
    }
}

fn lumetri_advanced(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    const N: usize = 1024;
    let (creative_on, curves_on, wheels_on) = (on(e, "creative_on"), on(e, "curves_on"), on(e, "wheels_on"));
    let lut = |id: &str| curve_param(e, id, cx).filter(|c| curves_on && !is_identity_curve(c)).map(|c| curve_lut(&c, N));
    let (luma_c, red_c, green_c, blue_c) = (lut("curve_luma"), lut("curve_red"), lut("curve_green"), lut("curve_blue"));
    let hue = |id: &str| curve_param(e, id, cx).filter(|_| curves_on).and_then(|c| hue_lut(&c, N));
    let vs_sat = |id: &str| curve_param(e, id, cx).filter(|_| curves_on).and_then(|c| vs_sat_lut(&c, N));
    let (hvs, hvh, hvl, lvs, svs) = (hue("hue_vs_sat"), hue("hue_vs_hue"), hue("hue_vs_luma"), vs_sat("luma_vs_sat"), vs_sat("sat_vs_sat"));
    // Creative ▸ Look: a LUT ("Browse…" / built-in) takes precedence over the procedural menu
    let look_lut = if creative_on { crate::luts::resolve(cx.project, text(e, "look_lut")) } else { None };
    let look = if creative_on && look_lut.is_none() { choice(e, "look") } else { 0 };
    let look_k = f(e, "look_intensity", cx) / 100.0;
    let v2 = |id: &str| e.param(id).map(|p| p.vec2_at(cx.t)).unwrap_or_default();
    let (ws, wm, wh) = (wheel_rgb(v2("wheel_shadows")), wheel_rgb(v2("wheel_midtones")), wheel_rgb(v2("wheel_highlights")));
    let (ls, lm, lh) = (f(e, "wheel_shadows_l", cx) / 100.0, f(e, "wheel_midtones_l", cx) / 100.0, f(e, "wheel_highlights_l", cx) / 100.0);
    let wheels = wheels_on && (ws.iter().chain(&wm).chain(&wh).any(|v| v.abs() > 1e-5) || ls.abs() + lm.abs() + lh.abs() > 1e-5);
    let any = luma_c.is_some()
        || red_c.is_some()
        || green_c.is_some()
        || blue_c.is_some()
        || hvs.is_some()
        || hvh.is_some()
        || hvl.is_some()
        || lvs.is_some()
        || svs.is_some()
        || look > 0
        || look_lut.is_some()
        || wheels;
    if !any {
        return;
    }
    // HDR: curves, wheels and looks span 0 … the curves' HDR Range (cd/m²)
    let gs = grade_space(e, cx, "curves_hdr_range");
    let hdr = gs.is_hdr();
    let sample = |l: &Vec<f32>, x: f32| {
        // above HDR White a curve continues with slope 1 from its end point
        if hdr && x > 1.0 {
            return l[N - 1] + (x - 1.0);
        }
        let p = x.clamp(0.0, 1.0) * (N - 1) as f32;
        let i = p as usize;
        let j = (i + 1).min(N - 1);
        l[i] + (l[j] - l[i]) * (p - i as f32)
    };
    img.map_rgb(|c, _, _| {
        let mut v = gs.encode(c);
        if let Some(l) = &look_lut {
            let lk = within_unit(v, hdr, |u| l.apply(u));
            v = [v[0] + (lk[0] - v[0]) * look_k, v[1] + (lk[1] - v[1]) * look_k, v[2] + (lk[2] - v[2]) * look_k];
        } else if look > 0 {
            let lk = if hdr { within_unit(v, true, |u| apply_look(look, u)) } else { apply_look(look, v) };
            v = [v[0] + (lk[0] - v[0]) * look_k, v[1] + (lk[1] - v[1]) * look_k, v[2] + (lk[2] - v[2]) * look_k];
        }
        if wheels {
            let l = (0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2]).clamp(0.0, 1.0);
            let wsh = (1.0 - l).powi(2);
            let whi = l * l;
            let wmid = (1.0 - wsh - whi).max(0.0);
            for k in 0..3 {
                // lift (shadows), gamma-ish (midtones), gain (highlights)
                v[k] += (ws[k] * 0.3 + ls * 0.3) * wsh;
                v[k] += (wm[k] * 0.3 + lm * 0.3) * wmid;
                v[k] *= 1.0 + (wh[k] * 0.5 + lh * 0.5) * whi;
            }
        }
        if let Some(l) = &luma_c {
            v = v.map(|q| sample(l, q));
        }
        if let Some(l) = &red_c {
            v[0] = sample(l, v[0]);
        }
        if let Some(l) = &green_c {
            v[1] = sample(l, v[1]);
        }
        if let Some(l) = &blue_c {
            v[2] = sample(l, v[2]);
        }
        if hvs.is_some() || hvh.is_some() || hvl.is_some() || lvs.is_some() || svs.is_some() {
            v = within_unit(v, hdr, |u| {
                let mut h = rgb_to_hsl(u[0], u[1], u[2]);
                let (h0, s0, l0) = (h[0], h[1], h[2]);
                if let Some(t) = &hvh {
                    h[0] = (h[0] + (sample(t, h0) - 0.5)).rem_euclid(1.0);
                }
                let mut sm = 1.0;
                if let Some(t) = &hvs {
                    sm *= sample(t, h0) * 2.0;
                }
                if let Some(t) = &lvs {
                    sm *= sample(t, l0) * 2.0;
                }
                if let Some(t) = &svs {
                    sm *= sample(t, s0) * 2.0;
                }
                h[1] = (h[1] * sm).clamp(0.0, 1.0);
                if let Some(t) = &hvl {
                    h[2] = (h[2] + (sample(t, h0) - 0.5) * 0.5).clamp(0.0, 1.0);
                }
                hsl_to_rgb(h[0], h[1], h[2])
            });
        }
        gs.decode(v)
    });
}

/// The HSL Secondary key of one pixel's grading signal (0…1 per channel).
///
/// Soften ramps the key up inside each limit. A limit at the end of its range (Saturation Min or
/// Luma Min at 0, Luma Max at 1) has nothing to soften towards, so it has no ramp: greys, black
/// and white are fully keyed (#5204).
#[inline]
fn hsl_key(v: [f32; 3], hc: f32, hr: f32, smin: f32, lmin: f32, lmax: f32, soft: f32) -> f32 {
    let h = rgb_to_hsl(v[0], v[1], v[2]);
    let dh = (h[0] - hc).abs().min(1.0 - (h[0] - hc).abs());
    let mh = 1.0 - ((dh - hr / 2.0) / soft).clamp(0.0, 1.0);
    let ms = if smin <= 0.0 { 1.0 } else { ((h[1] - smin) / soft).clamp(0.0, 1.0) };
    let above_min = if lmin <= 0.0 { 1.0 } else { ((h[2] - lmin) / soft).clamp(0.0, 1.0) };
    let below_max = if lmax >= 1.0 { 1.0 } else { ((lmax - h[2]) / soft).clamp(0.0, 1.0) };
    mh * ms * above_min.min(below_max)
}

/// Color Grading ▸ HSL Secondary: key on hue / saturation / lightness, Refine (Denoise, Blur) the key,
/// then correct inside it (or show the mask).
///
/// - **Denoise** removes speckle from the key: a median filter (radius 1–3 px at full
///   resolution, scaled with the playback resolution) mixed in by the amount.
/// - **Blur** softens the key's edges: a Gaussian (σ up to 20 px at full resolution, three box
///   passes) on the key.
fn hsl_secondary(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    if !b(e, "hsl_on") {
        return;
    }
    let gs = grade_space(e, cx, "curves_hdr_range");
    let hdr = gs.is_hdr();
    let (hc, hr) = (f(e, "hsl_hue", cx) / 360.0, (f(e, "hsl_hue_range", cx) / 360.0).max(1e-3));
    let (smin, lmin, lmax) = (f(e, "hsl_sat_min", cx) / 100.0, f(e, "hsl_luma_min", cx) / 100.0, f(e, "hsl_luma_max", cx) / 100.0);
    let soft = (f(e, "hsl_soft", cx) / 100.0 * 0.3).max(0.01);
    let show_mask = choice(e, "hsl_show_mask");
    let (htemp, htint, hsat, hshift) =
        (f(e, "hsl_temp", cx) / 100.0, f(e, "hsl_tint", cx) / 100.0, f(e, "hsl_sat", cx) / 100.0, f(e, "hsl_hue_shift", cx) / 360.0);
    let (denoise, blur) = (f(e, "hsl_denoise", cx).clamp(0.0, 100.0) / 100.0, f(e, "hsl_blur", cx).clamp(0.0, 100.0) / 100.0);
    let (w, h) = (img.w, img.h);
    let unit = |c: [f32; 3]| {
        let v = gs.encode(c);
        if hdr {
            let m = v[0].max(v[1]).max(v[2]).max(1.0);
            v.map(|q| (q / m).max(0.0))
        } else {
            v.map(|q| q.clamp(0.0, 1.0))
        }
    };
    // the key
    let mut mask: Vec<f32> = img
        .px
        .par_chunks(4)
        .map(|p| if p[3] <= 1e-6 { 0.0 } else { hsl_key(unit(Image::unpremul([p[0], p[1], p[2], p[3]])), hc, hr, smin, lmin, lmax, soft) })
        .collect();
    if denoise > 0.0 {
        let r = ((1.0 + 2.0 * denoise) * cx.px_scale).round().max(1.0) as usize;
        let med = median_filter(&mask, w, h, r);
        mask.iter_mut().zip(med).for_each(|(m, d)| *m += (d - *m) * denoise.min(1.0));
    }
    if blur > 0.0 {
        let sigma = blur * 20.0 * cx.px_scale;
        if sigma >= 0.3 {
            blur_plane(&mut mask, w, h, sigma);
        }
    }
    let mask = &mask;
    img.map_rgb(|c, x, y| {
        let m = mask[y * w + x];
        let v = gs.encode(c);
        let u = unit(c);
        let scale = if hdr { v[0].max(v[1]).max(v[2]).max(1.0) } else { 1.0 };
        let out = match show_mask {
            1 => {
                let g = rgb_to_hsl(u[0], u[1], u[2])[2];
                [g + (u[0] - g) * m, g + (u[1] - g) * m, g + (u[2] - g) * m]
            }
            2 => u.map(|q| q * m),
            3 => [m, m, m],
            _ => {
                let mut hh = rgb_to_hsl(u[0], u[1], u[2]);
                hh[0] = (hh[0] + hshift).rem_euclid(1.0);
                hh[1] = (hh[1] * hsat).clamp(0.0, 1.0);
                let mut c2 = hsl_to_rgb(hh[0], hh[1], hh[2]);
                c2[0] *= 1.0 + 0.25 * htemp;
                c2[2] *= 1.0 - 0.25 * htemp;
                c2[1] *= 1.0 - 0.2 * htint;
                [u[0] + (c2[0] - u[0]) * m, u[1] + (c2[1] - u[1]) * m, u[2] + (c2[2] - u[2]) * m]
            }
        };
        // the mask views are display images (no HDR scaling)
        let out = if show_mask == 0 { out.map(|q| q * scale) } else { out };
        gs.decode(out)
    });
}

/// Median of the `(2r+1)²` neighbourhood of every sample of a single-channel plane (edges
/// clamped).
fn median_filter(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut out = vec![0f32; src.len()];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let mut win: Vec<f32> = Vec::with_capacity((2 * r + 1) * (2 * r + 1));
        for (x, o) in row.iter_mut().enumerate() {
            win.clear();
            for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                let line = &src[yy * w..yy * w + w];
                win.extend_from_slice(&line[x.saturating_sub(r)..(x + r + 1).min(w)]);
            }
            let k = win.len() / 2;
            *o = *win.select_nth_unstable_by(k, |a, b| a.total_cmp(b)).1;
        }
    });
    out
}

/// Gaussian blur of a single-channel plane (three box passes per axis, edges clamped).
fn blur_plane(p: &mut [f32], w: usize, h: usize, sigma: f32) {
    let radii = boxes_for_gauss(sigma, 3);
    let pass = |p: &mut [f32], w: usize, h: usize, r: usize| {
        if r == 0 {
            return;
        }
        p.par_chunks_mut(w).for_each(|row| {
            let src = row.to_vec();
            let n = (2 * r + 1) as f32;
            let at = |i: isize| src[i.clamp(0, w as isize - 1) as usize];
            let mut acc: f32 = (-(r as isize)..=r as isize).map(at).sum();
            for x in 0..w {
                row[x] = acc / n;
                acc += at(x as isize + r as isize + 1) - at(x as isize - r as isize);
            }
        });
        let _ = h;
    };
    let transpose = |p: &[f32], w: usize, h: usize| {
        let mut t = vec![0f32; p.len()];
        for y in 0..h {
            for x in 0..w {
                t[x * h + y] = p[y * w + x];
            }
        }
        t
    };
    for &r in &radii {
        pass(p, w, h, r);
    }
    let mut t = transpose(p, w, h);
    for &r in &radii {
        pass(&mut t, h, w, r);
    }
    p.copy_from_slice(&transpose(&t, h, w));
}

#[cfg(test)]
mod curve_tests {
    use super::*;

    #[test]
    fn identity_and_monotone() {
        let l = curve_lut(&[[0.0, 0.0], [1.0, 1.0]], 64);
        for (i, v) in l.iter().enumerate() {
            assert!((v - i as f32 / 63.0).abs() < 1e-4);
        }
        let s = curve_lut(&[[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]], 256);
        assert!(s.windows(2).all(|w| w[1] >= w[0] - 1e-6), "monotone");
        let h = hue_lut(&[[0.0, 0.8], [0.5, 0.2]], 64).unwrap();
        assert!((h[0] - h[63]).abs() < 0.05, "periodic");
    }

    /// A steep hue curve through red: the LUT's first and last entries are both exactly red, so
    /// the curve meets itself at 0/360 degrees without a step, and entry i is hue i/(n-1).
    #[test]
    fn hue_curve_has_no_seam_at_red() {
        let pts = [[0.02, 0.9], [0.5, 0.5], [0.98, 0.1]];
        let n = 1024;
        let h = hue_lut(&pts, n).unwrap();
        assert!((h[0] - h[n - 1]).abs() < 1e-5, "step at red: {} vs {}", h[0], h[n - 1]);
        assert!((h[0] - 0.5).abs() < 1e-4, "red is midway between the two points: {}", h[0]);
        // slope on both sides of the wrap agrees (C1 across red)
        let (s0, s1) = (h[1] - h[0], h[n - 1] - h[n - 2]);
        assert!((s0 - s1).abs() < 1e-3 * s0.abs().max(1e-3), "slopes {s0} vs {s1}");
        // a control point lands on its own grid entry
        let g = hue_lut(&[[0.25, 0.8], [0.75, 0.3]], 5).unwrap();
        assert!((g[1] - 0.8).abs() < 1e-5 && (g[3] - 0.3).abs() < 1e-5, "{g:?}");
    }

    /// Luma vs Sat and Sat vs Sat are not periodic: a point in the highlights does not reach
    /// around into the shadows.
    #[test]
    fn vs_sat_curves_do_not_wrap() {
        let l = vs_sat_lut(&[[0.5, 0.5], [0.9, 0.0]], 256).unwrap();
        assert!((l[0] - 0.5).abs() < 1e-5, "black follows the left point: {}", l[0]);
        assert!(l[255].abs() < 1e-5, "white follows the right point: {}", l[255]);
        assert!(vs_sat_lut(&[], 256).is_none());
    }
}

#[cfg(test)]
mod lumetri_cpu_parity_tests {
    use super::*;
    use crate::gpufx::FxOp;
    use filmcraft_project::{EffectInstance, ParamValue, find_effect};
    use filmcraft_time::Tick;

    fn test_picture(w: usize, h: usize) -> Image {
        let mut px = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / (w.max(2) - 1) as f32;
                let fy = y as f32 / (h.max(2) - 1) as f32;
                let c = match x % 11 {
                    0 => [0.0, 0.0, 0.0],
                    1 => [1.0, 1.0, 1.0],
                    2 => [fy, fy, fy],
                    3 => [1.6 * fy, 1.2 * fy, 0.3],
                    _ => {
                        let rgb = filmcraft_color::hsl_to_rgb(fx, 0.25 + 0.75 * ((y % 5) as f32 / 4.0), 0.1 + 0.8 * fy);
                        rgb.map(filmcraft_color::srgb_to_linear)
                    }
                };
                let a = match y % 7 {
                    0 => 0.0,
                    1 | 2 => 0.5 + 0.4 * fx,
                    3 => 0.25,
                    _ => 1.0,
                };
                px.extend_from_slice(&[c[0] * a, c[1] * a, c[2] * a, a]);
            }
        }
        Image { w, h, px }
    }

    fn effect(params: &[(&str, ParamValue)]) -> EffectInstance {
        let mut e = find_effect("lumetri").unwrap().instance();
        for (k, v) in params {
            e.params.get_mut(*k).unwrap_or_else(|| panic!("lumetri.{k}")).value = v.clone();
        }
        e
    }

    fn fl(v: f64) -> ParamValue {
        ParamValue::Float(v)
    }

    fn col(r: f32, g: f32, b: f32) -> ParamValue {
        ParamValue::Color([r, g, b, 1.0])
    }

    #[test]
    fn lumetri_gpu_op_matches_original_fn_lumetri_cpu() {
        let cases: &[(&str, Vec<(&str, ParamValue)>)] = &[
            (
                "basic",
                vec![
                    ("temperature", fl(20.0)),
                    ("tint", fl(-10.0)),
                    ("exposure", fl(0.5)),
                    ("contrast", fl(15.0)),
                    ("highlights", fl(-20.0)),
                    ("shadows", fl(25.0)),
                    ("whites", fl(10.0)),
                    ("blacks", fl(-15.0)),
                    ("saturation", fl(110.0)),
                    ("creative_on", ParamValue::Bool(false)),
                    ("vignette_on", ParamValue::Bool(false)),
                ],
            ),
            (
                "creative",
                vec![
                    ("basic_on", ParamValue::Bool(false)),
                    ("creative_sat", fl(120.0)),
                    ("vibrance", fl(30.0)),
                    ("faded_film", fl(25.0)),
                    ("shadow_tint", col(0.4, 0.45, 0.6)),
                    ("highlight_tint", col(0.6, 0.55, 0.4)),
                    ("vignette_on", ParamValue::Bool(false)),
                ],
            ),
            (
                "vignette",
                vec![
                    ("basic_on", ParamValue::Bool(false)),
                    ("creative_on", ParamValue::Bool(false)),
                    ("vignette_amount", fl(-3.0)),
                    ("vignette_midpoint", fl(45.0)),
                    ("vignette_roundness", fl(-30.0)),
                    ("vignette_feather", fl(60.0)),
                ],
            ),
            (
                "all_three",
                vec![
                    ("temperature", fl(-15.0)),
                    ("tint", fl(10.0)),
                    ("exposure", fl(0.3)),
                    ("contrast", fl(20.0)),
                    ("highlights", fl(-10.0)),
                    ("shadows", fl(15.0)),
                    ("whites", fl(-5.0)),
                    ("blacks", fl(5.0)),
                    ("saturation", fl(105.0)),
                    ("creative_sat", fl(110.0)),
                    ("vibrance", fl(20.0)),
                    ("faded_film", fl(15.0)),
                    ("shadow_tint", col(0.48, 0.5, 0.55)),
                    ("highlight_tint", col(0.52, 0.5, 0.45)),
                    ("vignette_amount", fl(2.0)),
                    ("vignette_midpoint", fl(50.0)),
                    ("vignette_roundness", fl(20.0)),
                    ("vignette_feather", fl(50.0)),
                ],
            ),
            (
                "extreme_pos",
                vec![
                    ("exposure", fl(4.0)),
                    ("contrast", fl(100.0)),
                    ("temperature", fl(100.0)),
                    ("tint", fl(100.0)),
                    ("whites", fl(100.0)),
                    ("blacks", fl(100.0)),
                ],
            ),
            (
                "extreme_neg",
                vec![
                    ("exposure", fl(-4.0)),
                    ("contrast", fl(-100.0)),
                    ("temperature", fl(-100.0)),
                    ("tint", fl(-100.0)),
                    ("whites", fl(-100.0)),
                    ("blacks", fl(-100.0)),
                ],
            ),
        ];

        let (w, h) = (67usize, 41usize);
        let cx = FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds: 0.0,
            timecode: "",
            clip_name: "",
            project: None,
            env: None,
            frame_rate: 24.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        };

        for (name, params) in cases {
            let e = effect(params);
            let mut img_orig = test_picture(w, h);
            let mut img_copy = img_orig.clone();

            lumetri(&mut img_orig, &e, &cx);

            let op = FxOp::eval(&e, &cx, w, h).unwrap_or_else(|| panic!("{name}: eval returned None"));
            assert!(op.gpu_ok(), "{name}: expected gpu_ok == true");
            op.apply(&mut img_copy);

            let mut max_diff = 0.0f32;
            for (i, (&orig, &copy)) in img_orig.px.iter().zip(&img_copy.px).enumerate() {
                let diff = (orig - copy).abs();
                if diff > max_diff {
                    max_diff = diff;
                }
                assert!(diff <= 1e-6, "{name}: sample {i} differed: orig={orig}, copy={copy}, diff={diff:.2e} > 1e-6");
            }
            eprintln!("{name}: max sample diff vs fn lumetri: {max_diff:.2e}");
        }
    }

    /// #719: positive Roundness rounds the Color Grading vignette (it used to be ignored), +100
    /// is a circle and negative values widen the oval, on the CPU path and the GPU op alike.
    #[test]
    fn lumetri_vignette_roundness_shapes_the_vignette() {
        let (w, h) = (80usize, 40usize);
        let cx = FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds: 0.0,
            timecode: "",
            clip_name: "",
            project: None,
            env: None,
            frame_rate: 24.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        };
        let render = |roundness: f64| {
            let e = effect(&[
                ("basic_on", ParamValue::Bool(false)),
                ("creative_on", ParamValue::Bool(false)),
                ("vignette_amount", fl(-3.0)),
                ("vignette_roundness", fl(roundness)),
            ]);
            let grey = Image { w, h, px: [0.5, 0.5, 0.5, 1.0].repeat(w * h) };
            let mut cpu = grey.clone();
            lumetri(&mut cpu, &e, &cx);
            let mut op_img = grey;
            let op = FxOp::eval(&e, &cx, w, h).expect("lumetri op");
            op.apply(&mut op_img);
            for (a, b) in cpu.px.iter().zip(&op_img.px) {
                assert!((a - b).abs() <= 1e-6, "roundness {roundness}: CPU and GPU op disagree");
            }
            cpu
        };
        let red = |img: &Image, x: usize, y: usize| img.px[(y * w + x) * 4];
        // 16 px right of and 16 px below the centre (40, 20)
        let (right, below) = ((56, 20), (40, 36));

        let ellipse = render(0.0);
        assert!(red(&ellipse, right.0, right.1) > red(&ellipse, below.0, below.1) + 0.01, "0 follows the frame");

        let circle = render(100.0);
        assert_ne!(circle.px, ellipse.px, "positive roundness changes the vignette");
        let (r, b) = (red(&circle, right.0, right.1), red(&circle, below.0, below.1));
        assert!((r - b).abs() < 1e-4, "+100 is a circle: {r} vs {b}");
        assert!(r < red(&ellipse, right.0, right.1), "+100 darkens the sides more than 0");
        let half = render(50.0);
        assert!(red(&half, 70, 20) < red(&ellipse, 70, 20), "+50 darkens the sides more than 0");
        assert!(red(&half, 70, 20) > red(&circle, 70, 20), "+50 darkens the sides less than +100");

        let oval = render(-100.0);
        assert!(red(&oval, 79, 20) > red(&ellipse, 79, 20), "negative values widen the oval");
    }
}
