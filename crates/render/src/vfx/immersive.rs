//! Immersive Video (VR) effects on equirectangular frames.
//!
//! Every effect treats each view (the whole frame, or the two halves of an over/under or
//! side-by-side stereoscopic layout) as a full sphere: x is longitude −180°…180° (wrapping), y is
//! latitude 90°…−90°. Filters are seam-free across the ±180° edge and widen horizontally towards
//! the poles (an equirectangular row at latitude φ covers cos φ of the equator's length).

use std::f64::consts::{PI, TAU};

use filmcraft_project::EffectInstance;
use rayon::prelude::*;

use super::{Affine, FxCtx, Image, Vec2, add_light, blend_simple, bv, chv, chv_at, cv, fbm, fv, hash01, highlights, lerp3, lin, luma, smoothstep};

type V3 = [f64; 3];

/// The Sphere Reframe Resolution choices as (width, height) shapes.
const INSTA360_SHAPES: &[Option<(u32, u32)>] = &[
    Some((1920, 1080)),
    Some((1080, 1920)),
    Some((1080, 1080)),
    Some((2538, 1080)),
    Some((1440, 1080)),
    Some((1080, 1440)),
    Some((3840, 2160)),
    Some((2160, 3840)),
    Some((2160, 2160)),
    Some((3840, 1634)),
];

#[inline]
fn dir(lon: f64, lat: f64) -> V3 {
    [lat.cos() * lon.sin(), lat.sin(), lat.cos() * lon.cos()]
}
#[inline]
fn lonlat(d: V3) -> (f64, f64) {
    (d[0].atan2(d[2]), d[1].clamp(-1.0, 1.0).asin())
}
#[inline]
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[inline]
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

type M3 = [[f64; 3]; 3];
fn mmul(a: M3, b: M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            o[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    o
}
fn mvec(m: &M3, v: V3) -> V3 {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}
fn transpose(m: M3) -> M3 {
    [[m[0][0], m[1][0], m[2][0]], [m[0][1], m[1][1], m[2][1]], [m[0][2], m[1][2], m[2][2]]]
}
/// Rotation from tilt (about X), pan (about Y) and roll (about Z), degrees: R = Ry · Rx · Rz.
fn rotation(tilt: f64, pan: f64, roll: f64) -> M3 {
    let (sx, cx) = tilt.to_radians().sin_cos();
    let (sy, cy) = pan.to_radians().sin_cos();
    let (sz, cz) = roll.to_radians().sin_cos();
    let rx = [[1.0, 0.0, 0.0], [0.0, cx, -sx], [0.0, sx, cx]];
    let ry = [[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]];
    let rz = [[cz, -sz, 0.0], [sz, cz, 0.0], [0.0, 0.0, 1.0]];
    mmul(ry, mmul(rx, rz))
}

#[inline]
fn px_to_lonlat(x: f64, y: f64, w: usize, h: usize) -> (f64, f64) {
    ((x / w as f64 - 0.5) * TAU, (0.5 - y / h as f64) * PI)
}

/// Bilinear sample with horizontal wrap (vertical clamp), pixel centres at +0.5.
fn sample_wrap(img: &Image, x: f64, y: f64) -> [f32; 4] {
    let (w, h) = (img.w as isize, img.h as isize);
    let fx = x - 0.5;
    let fy = (y - 0.5).clamp(0.0, (h - 1) as f64);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
    let (x0, y0) = (x0 as isize, y0 as isize);
    let g = |xx: isize, yy: isize| img.get(xx.rem_euclid(w) as usize, yy.clamp(0, h - 1) as usize);
    let (a, b, c, d) = (g(x0, y0), g(x0 + 1, y0), g(x0, y0 + 1), g(x0 + 1, y0 + 1));
    let mut o = [0.0; 4];
    for k in 0..4 {
        let top = a[k] + (b[k] - a[k]) * tx;
        let bot = c[k] + (d[k] - c[k]) * tx;
        o[k] = top + (bot - top) * ty;
    }
    o
}
fn sample_dir(img: &Image, d: V3) -> [f32; 4] {
    let (lon, lat) = lonlat(d);
    sample_wrap(img, (lon / TAU + 0.5) * img.w as f64, (0.5 - lat / PI) * img.h as f64)
}

/// Run `f` on each view of the frame layout.
fn per_view(img: &mut Image, layout: u32, mut f: impl FnMut(&mut Image)) {
    per_view_at(img, layout, |v, _, _| f(v));
}

/// [`per_view`], also telling `f` where each view sits in the frame's pixels.
fn per_view_at(img: &mut Image, layout: u32, mut f: impl FnMut(&mut Image, usize, usize)) {
    let (w, h) = (img.w, img.h);
    let views: Vec<(usize, usize, usize, usize)> = match layout {
        1 if h >= 2 => vec![(0, 0, w, h / 2), (0, h / 2, w, h - h / 2)],
        2 if w >= 2 => vec![(0, 0, w / 2, h), (w / 2, 0, w - w / 2, h)],
        _ => vec![(0, 0, w, h)],
    };
    if views.len() == 1 {
        let (x0, y0, _, _) = views[0];
        f(img, x0, y0);
        return;
    }
    for (x0, y0, vw, vh) in views {
        let mut v = Image::new(vw, vh);
        for y in 0..vh {
            let s = ((y0 + y) * w + x0) * 4;
            v.px[y * vw * 4..(y + 1) * vw * 4].copy_from_slice(&img.px[s..s + vw * 4]);
        }
        f(&mut v, x0, y0);
        for y in 0..vh {
            let s = ((y0 + y) * w + x0) * 4;
            img.px[s..s + vw * 4].copy_from_slice(&v.px[y * vw * 4..(y + 1) * vw * 4]);
        }
    }
}

/// Three-pass box approximation of a Gaussian along each row with wrap-around; the sigma of a
/// row is `sigma / cos(latitude)` (capped at a quarter turn).
fn blur_rows_wrap(img: &mut Image, sigma: f32) {
    let (w, h) = (img.w, img.h);
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        let lat = (0.5 - (y as f64 + 0.5) / h as f64) * PI;
        let s = (sigma as f64 / lat.cos().max(1e-3)).min(w as f64 / 4.0) as f32;
        if s <= 0.3 {
            return;
        }
        let r = ((((12.0 * s * s / 3.0 + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as isize).min((w as isize - 1) / 2).max(0);
        if r == 0 {
            return;
        }
        let wi = w as isize;
        let mut tmp = row.to_vec();
        for _ in 0..3 {
            let inv = 1.0 / (2 * r + 1) as f32;
            // sliding window sum with wrap-around
            let mut acc = [0f32; 4];
            for j in -r..=r {
                let i = j.rem_euclid(wi) as usize;
                for k in 0..4 {
                    acc[k] += row[i * 4 + k];
                }
            }
            for x in 0..wi {
                for k in 0..4 {
                    tmp[x as usize * 4 + k] = acc[k] * inv;
                }
                let (out_i, in_i) = ((x - r).rem_euclid(wi) as usize, (x + r + 1).rem_euclid(wi) as usize);
                for k in 0..4 {
                    acc[k] += row[in_i * 4 + k] - row[out_i * 4 + k];
                }
            }
            row.copy_from_slice(&tmp);
        }
    });
}

fn vr_blur_image(img: &mut Image, sigma: f32) {
    if sigma <= 0.3 {
        return;
    }
    blur_rows_wrap(img, sigma);
    crate::effects::gaussian(img, 0.0, sigma, true);
}

pub fn apply(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let layout = chv(e, "frame_layout");
    match e.effect.as_str() {
        "vr_blur" => {
            let s = fv(e, "blurriness", cx) * cx.px_scale * 0.5;
            per_view(img, layout, |v| vr_blur_image(v, s));
        }
        "vr_sharpen" => {
            let amt = fv(e, "amount", cx) / 100.0;
            if amt <= 0.0 {
                return;
            }
            let s = cx.px_scale.max(0.35) * 1.2;
            per_view(img, layout, |v| {
                let mut b = v.clone();
                vr_blur_image(&mut b, s);
                v.px.par_chunks_mut(4).zip(b.px.par_chunks(4)).for_each(|(p, q)| {
                    for k in 0..3 {
                        p[k] = (p[k] + (p[k] - q[k]) * amt).max(0.0);
                    }
                });
            });
        }
        "vr_denoise" => {
            let level = fv(e, "amount", cx) / 100.0;
            if level <= 0.0 {
                return;
            }
            let slow = chv(e, "noise_type") == 1;
            let show = bv(e, "show_noise");
            let s = (level * if slow { 3.0 } else { 1.8 }) * cx.px_scale.max(0.35);
            let thr = 0.02 + level * 0.12;
            per_view(img, layout, |v| {
                let mut b = v.clone();
                vr_blur_image(&mut b, s);
                v.px.par_chunks_mut(4).zip(b.px.par_chunks(4)).for_each(|(p, q)| {
                    let d = (0..3).map(|k| (p[k] - q[k]).abs()).fold(0.0, f32::max);
                    let k = (-(d * d) / (thr * thr)).exp();
                    let o: Vec<f32> = (0..4).map(|c| p[c] + (q[c] - p[c]) * k).collect();
                    if show {
                        for c in 0..3 {
                            p[c] = ((p[c] - o[c]) * 4.0 + 0.18).max(0.0) * p[3];
                        }
                    } else {
                        p.copy_from_slice(&o);
                    }
                });
            });
        }
        "vr_glow" => {
            let th = fv(e, "threshold", cx) / 100.0;
            let r = fv(e, "radius", cx) * cx.px_scale * 0.5;
            let br = fv(e, "brightness", cx);
            let sat = fv(e, "saturation", cx);
            let tint = bv(e, "use_tint").then(|| lin(cv(e, "tint", cx)));
            per_view(img, layout, |v| {
                let mut hi = highlights(v, th, 0.1);
                vr_blur_image(&mut hi, r);
                v.px.par_chunks_mut(4).zip(hi.px.par_chunks(4)).for_each(|(p, q)| {
                    let l = luma([q[0], q[1], q[2]]);
                    let mut g = [0, 1, 2].map(|k| (l + (q[k] - l) * sat).max(0.0));
                    if let Some(t) = tint {
                        g = t.map(|c| c * l);
                    }
                    add_light(p, g.map(|c| c * br));
                });
            });
        }
        "vr_chromatic_aberrations" => {
            let ab = [fv(e, "red", cx), fv(e, "green", cx), fv(e, "blue", cx)];
            if ab.iter().all(|a| a.abs() < 1e-4) {
                return;
            }
            let center = dir((fv(e, "center_x", cx) as f64).to_radians(), (fv(e, "center_y", cx) as f64).to_radians());
            let p = 0.5 + fv(e, "falloff", cx) as f64 / 50.0;
            let inverse = bv(e, "inverse");
            per_view(img, layout, |v| {
                let src = v.clone();
                let (w, h) = (v.w, v.h);
                v.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                    for x in 0..w {
                        let (lon, lat) = px_to_lonlat(x as f64 + 0.5, y as f64 + 0.5, w, h);
                        let d = dir(lon, lat);
                        let th = dot(d, center).clamp(-1.0, 1.0).acos();
                        let mut f = (th / PI).powf(p);
                        if inverse {
                            f = 1.0 - f;
                        }
                        let axis = cross(center, d);
                        let al = dot(axis, axis).sqrt();
                        if al > 1e-9 {
                            let k = [axis[0] / al, axis[1] / al, axis[2] / al];
                            let px = &mut row[x * 4..x * 4 + 3];
                            for (c, v) in px.iter_mut().enumerate() {
                                let ang = ab[c] as f64 / 100.0 * 0.15 * f;
                                // rotate d about k by −ang (Rodrigues)
                                let (s, co) = (-ang).sin_cos();
                                let kd = cross(k, d);
                                let kdot = dot(k, d);
                                let r = [0, 1, 2].map(|i| d[i] * co + kd[i] * s + k[i] * kdot * (1.0 - co));
                                *v = sample_dir(&src, r)[c];
                            }
                        }
                    }
                });
            });
        }
        "vr_color_gradients" => {
            let pts: Vec<(V3, [f32; 3])> = filmcraft_project::effect::VR_GRADIENT_POINTS
                .into_iter()
                .take(e.vr_gradient_point_count())
                .map(|[color, longitude, latitude]| {
                    let lon = fv(e, longitude, cx) as f64;
                    let lat = fv(e, latitude, cx) as f64;
                    (dir(lon.to_radians(), lat.to_radians()), lin(cv(e, color, cx)))
                })
                .collect();
            let expo = 1.0 + fv(e, "blend", cx) as f64 / 25.0;
            let op = fv(e, "opacity", cx) / 100.0;
            let mode = chv(e, "mode");
            per_view(img, layout, |v| {
                let (w, h) = (v.w, v.h);
                v.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                    for x in 0..w {
                        let (lon, lat) = px_to_lonlat(x as f64 + 0.5, y as f64 + 0.5, w, h);
                        let d = dir(lon, lat);
                        let mut acc = [0.0f64; 3];
                        let mut ws = 0.0;
                        for (pd, c) in &pts {
                            let ang = dot(d, *pd).clamp(-1.0, 1.0).acos().max(1e-3);
                            let wgt = 1.0 / ang.powf(expo);
                            for k in 0..3 {
                                acc[k] += c[k] as f64 * wgt;
                            }
                            ws += wgt;
                        }
                        let g = acc.map(|v| (v / ws) as f32);
                        let p = &mut row[x * 4..x * 4 + 4];
                        let base = Image::unpremul([p[0], p[1], p[2], p[3]]);
                        let o = lerp3(base, blend_simple(mode, base, g), op);
                        let a = p[3] + (1.0 - p[3]) * op;
                        p.copy_from_slice(&[o[0] * a, o[1] * a, o[2] * a, a]);
                    }
                });
            });
        }
        "vr_digital_glitch" => {
            let amp = fv(e, "amplitude", cx) / 100.0;
            if amp <= 0.0 {
                return;
            }
            let cplx = fv(e, "distortion", cx).max(1.0);
            let rate = fv(e, "rate", cx) as f64;
            let colour = fv(e, "color", cx) / 100.0;
            let scan = fv(e, "scanlines", cx) / 100.0;
            let seed = fv(e, "seed", cx).max(0.0) as u64;
            let tick = (cx.seconds * rate).floor() as i64;
            per_view(img, layout, |v| {
                let src = v.clone();
                let (w, h) = (v.w, v.h);
                let band = (h as f32 / cplx).max(1.0);
                v.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                    let b = (y as f32 / band) as i64;
                    let r = hash01(b, tick, 0, seed);
                    let active = r < amp;
                    let shift = if active { (hash01(b, tick, 1, seed) - 0.5) * w as f32 * 0.3 * amp } else { 0.0 };
                    let cs = colour * amp * 12.0;
                    for x in 0..w {
                        let (fx, fy) = (x as f64 + 0.5 + shift as f64, y as f64 + 0.5);
                        let mut o = sample_wrap(&src, fx, fy);
                        if active && cs > 0.0 {
                            o[0] = sample_wrap(&src, fx + cs as f64, fy)[0];
                            o[2] = sample_wrap(&src, fx - cs as f64, fy)[2];
                        }
                        if scan > 0.0 && y % 2 == 1 {
                            for c in &mut o[..3] {
                                *c *= 1.0 - scan * 0.6;
                            }
                        }
                        row[x * 4..x * 4 + 4].copy_from_slice(&o);
                    }
                });
            });
        }
        "vr_fractal_noise" => {
            let kind = chv(e, "fractal_type");
            let invert = bv(e, "invert");
            let contrast = fv(e, "contrast", cx) / 100.0;
            let bright = fv(e, "brightness", cx) / 100.0;
            let scale = (fv(e, "scale", cx) / 100.0).max(0.01);
            let cplx = fv(e, "complexity", cx);
            let evo = fv(e, "evolution", cx) / 360.0;
            let op = fv(e, "opacity", cx) / 100.0;
            let mode = chv(e, "mode");
            let f = 4.0 / scale;
            per_view(img, layout, |v| {
                let (w, h) = (v.w, v.h);
                v.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                    for x in 0..w {
                        let (lon, lat) = px_to_lonlat(x as f64 + 0.5, y as f64 + 0.5, w, h);
                        let d = dir(lon, lat);
                        let mut n = fbm(d[0] as f32 * f + evo * 0.31, d[1] as f32 * f + evo * 0.17, d[2] as f32 * f + evo * 0.11, cplx, 3);
                        n = match kind {
                            1 => n.abs().sqrt(),
                            2 => n.abs(),
                            _ => n * 0.5 + 0.5,
                        };
                        let mut g = ((n - 0.5) * contrast + 0.5 + bright).clamp(0.0, 1.0);
                        if invert {
                            g = 1.0 - g;
                        }
                        let gl = filmcraft_color::srgb_to_linear(g);
                        let p = &mut row[x * 4..x * 4 + 4];
                        let base = Image::unpremul([p[0], p[1], p[2], p[3]]);
                        let o = lerp3(base, blend_simple(mode, base, [gl; 3]), op);
                        let a = p[3] + (1.0 - p[3]) * op;
                        p.copy_from_slice(&[o[0] * a, o[1] * a, o[2] * a, a]);
                    }
                });
            });
        }
        "vr_plane_to_sphere" => {
            let fov = (fv(e, "scale", cx) as f64).to_radians().clamp(1e-3, PI * 0.999);
            let r = transpose(rotation(fv(e, "tilt", cx) as f64, fv(e, "pan", cx) as f64, fv(e, "roll", cx) as f64));
            let feather = fv(e, "feather", cx) / 100.0;
            per_view(img, layout, |v| {
                let src = v.clone();
                let (w, h) = (v.w, v.h);
                let tx = (fov / 2.0).tan();
                let ty = tx * h as f64 / w as f64;
                v.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                    for x in 0..w {
                        let (lon, lat) = px_to_lonlat(x as f64 + 0.5, y as f64 + 0.5, w, h);
                        let d = mvec(&r, dir(lon, lat));
                        let mut o = [0.0f32; 4];
                        if d[2] > 1e-6 {
                            let (u, vv) = (d[0] / d[2] / tx, -d[1] / d[2] / ty);
                            if u.abs() <= 1.0 && vv.abs() <= 1.0 {
                                o = src.sample_bilinear_clamped(((u + 1.0) / 2.0 * w as f64) as f32, ((vv + 1.0) / 2.0 * h as f64) as f32);
                                if feather > 0.0 {
                                    let edge = (1.0 - u.abs().max(vv.abs())) as f32;
                                    let k = smoothstep(0.0, feather, edge);
                                    o = o.map(|c| c * k);
                                }
                            }
                        }
                        row[x * 4..x * 4 + 4].copy_from_slice(&o);
                    }
                });
            });
        }
        "vr_projection" | "vr_rotate_sphere" => {
            // A positive Pan turns VR Projection the other way than VR Rotate Sphere, as in the
            // reference (#6340); instances saved before that keep the old direction.
            let pan = fv(e, "pan", cx) as f64;
            let pan = if e.effect == "vr_projection" && bv(e, filmcraft_project::effect::REFERENCE_SIGN) { -pan } else { pan };
            let r = rotation(fv(e, "tilt", cx) as f64, pan, fv(e, "roll", cx) as f64);
            let fov = if e.effect == "vr_projection" { fv(e, "fov", cx) as f64 } else { 360.0 };
            let stretch = e.effect == "vr_projection" && bv(e, "stretch");
            let ident = (0..3).all(|i| (0..3).all(|j| (r[i][j] - if i == j { 1.0 } else { 0.0 }).abs() < 1e-12));
            if ident && (fov - 360.0).abs() < 1e-9 {
                return;
            }
            let rt = transpose(r);
            per_view(img, layout, |v| {
                let src = v.clone();
                let (w, h) = (v.w, v.h);
                let (kx, ky) = (fov / 360.0, if stretch { (fov / 180.0).min(1.0) } else { 1.0 });
                v.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                    for x in 0..w {
                        let (lon, lat) = px_to_lonlat(x as f64 + 0.5, y as f64 + 0.5, w, h);
                        let d = mvec(&rt, dir(lon * kx, lat * ky));
                        row[x * 4..x * 4 + 4].copy_from_slice(&sample_dir(&src, d));
                    }
                });
            });
        }
        "vr_insta360_reframe" => {
            // The vendor reframe cuts a view out of the stitched sphere and letterboxes it to a
            // chosen frame shape. The Insta360 plugin takes the angle from FOV Control (which
            // Frame Range and the Fov Preset write in the engine) and bends it with Distortion
            // Control, in either of its Projection modes; it aims with Pan/Tilt and Roll.
            let deg = fix(fv(e, "fov", cx) as f64, 88.0).clamp(1.0, 178.0);
            // The three aiming controls are plain rotations, so a value of 7 turns plus 115°
            // aims exactly where 115° does: fold to the principal turn rather than clamping,
            // which used to draw a Tilt of 175° as a straight-up 90°.
            let (yaw, pitch, roll) = (
                fix(fv(e, "pan", cx) as f64, 0.0).rem_euclid(360.0),
                fix(fv(e, "tilt", cx) as f64, 0.0).rem_euclid(360.0),
                fix(fv(e, "roll", cx) as f64, 0.0).rem_euclid(360.0),
            );
            // Same convention as VR Projection: the view direction is the transpose of the
            // rotation, so a positive Pan reveals content at negative longitude and a positive
            // Tilt looks up (toward positive latitude), matching the plugins.
            let r = transpose(rotation(pitch, yaw, roll));
            // The two Projection modes are the two readings of the one pass the plug-in's engine
            // library ships as source. One is a rectilinear window on the sphere seen from an eye
            // pushed `distance` sphere radii back along the view axis; the other is a generalised
            // Panini: a cylinder of unit radius standing that same distance behind the centre, with the
            // frame's window widened to the arc that eye then covers and one focal shared by both axes.
            // "No Distortion" picks the cylinder, whose meridians and its verticals both draw straight,
            // and "Distortion" picks the displaced eye, which leaning a meridian as it recedes and, once
            // the frame reaches far enough round, brings the far side of the sphere into view: the whole
            // of the Tiny Planet look. Both start from the same window, so the two agree along the
            // frame's axes and where the sphere's equator crosses it, and part company everywhere else.
            let d = fix(fv(e, "distortion", cx) as f64, 0.95).clamp(0.0, 1.8);
            // Which of the two the Projection row picks: "No Distortion" reads the sphere through the
            // cylinder, "Distortion" through the displaced eye.
            // Past one radius the eye stands outside the sphere, the cylinder's widened window has no
            // solution across most of the frame, and the plug-in greys the Projection row out: the eye
            // alone reads the frame then, whichever row the project holds. Its own reach is capped at
            // asin(1 / distance) round the sphere, which is why winding past 1 closes the picture into
            // a circle of view in a field of black instead of showing more of the world.
            let displaced = chv_at(e, "projection", cx) == 1 || d > 1.0;
            // The chosen frame shape as (width, height) pixels; None (an unknown index) fills the
            // frame. The Resolution choices name a real size in SEQUENCE pixels, not only an
            // aspect and not in the clip's working pixels: a 1080P choice cuts a 1920x1080 view
            // centred in a 4K sequence whatever scale the clip's layer or its Motion transform
            // runs at (the same view measured on the layer would shrink or stretch with it), and
            // a shape larger than the sequence scales to the same aspect inside it rather than
            // cropping.
            let shape = INSTA360_SHAPES.get(chv_at(e, "resolution", cx) as usize).copied().flatten();
            let (sw, sh) = match cx.env.map(|env| env.sequence_size()).or(cx.seq_size) {
                Some((a, b)) => (a.max(1) as f64, b.max(1) as f64),
                None => (img.w.max(1) as f64, img.h.max(1) as f64),
            };
            let (bw, bh) = match shape {
                Some((aw, ah)) if aw > 0 && ah > 0 && (aw as f64) <= sw && (ah as f64) <= sh => (aw as f64, ah as f64),
                Some((aw, ah)) if aw > 0 && ah > 0 => {
                    let (af, bf) = (aw as f64, ah as f64);
                    if af * sh >= bf * sw { (sw, sw * bf / af) } else { (sh * af / bf, sh) }
                }
                _ => (sw, sh),
            };
            let (bx, by) = ((sw - bw) / 2.0, (sh - bh) / 2.0);
            let ar = bh / bw.max(1.0);
            // Working-pixel → sequence-pixel mapping of one frame pixel: the clip's placement
            // transform (layer → output, Motion and playback scale folded in) divided back by the
            // render scale. Without a surrounding picture (isolated tests, adjustment layers) the
            // frame is the output: identity, with sw x sh the image's own size as before.
            let to_seq = match cx.env {
                Some(env) => {
                    let s = fix(env.render_scale() as f64, 1.0).max(f64::EPSILON);
                    Affine::scale(1.0 / s, 1.0 / s).then_apply(&env.layer_to_output())
                }
                None => Affine::IDENTITY,
            };
            let half = (deg / 2.0).to_radians();
            // With a grown canvas the working image covers the whole output rectangle, but the
            // sphere to sample lon/lat from is the clip's own pre-growth picture; without one the
            // working image *is* the sphere (isolated tests, adjustment layers).
            let src: Image = cx.env.and_then(|env| env.sphere_source()).cloned().unwrap_or_else(|| img.clone());
            per_view_at(img, layout, |v, vx, vy| {
                let w = v.w.max(1);
                v.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                    for x in 0..w {
                        let q = to_seq.apply(Vec2::new((x + vx) as f64 + 0.5, (y + vy) as f64 + 0.5));
                        let (fx, fy) = (q.x - bx, q.y - by);
                        let o = if fx < 0.0 || fx >= bw || fy < 0.0 || fy >= bh {
                            [0.0, 0.0, 0.0, 1.0]
                        } else {
                            let (ux, uy) = (fx / bw - 0.5, 0.5 - fy / bh);
                            // Past one sphere radius of `distance` the eye stops seeing the frame whole:
                            // a ray further off the axis than asin(1 / distance) misses the sphere, and
                            // outside that cone the plug-in paints black rather than clamping to the
                            // rim. The angle is read on the frame FOV Control names, not on the widened
                            // one the cylinder below goes on to solve, so it is the control wound past 1
                            // that closes the view into a circle about its centre.
                            let (rx, ry) = (ux * 2.0 * half.tan(), uy * 2.0 * half.tan() * ar);
                            // Every ray of the frame is also traced from an eye pushed `distance` sphere
                            // radii back along the axis, and a ray that misses the sphere that way has
                            // no source at all: it stands further off the axis than asin(1 / distance),
                            // so the plug-in paints black there in both modes and the frame closes into
                            // a circle about its centre whenever the control is wound past 1.
                            let blind = d > 1.0 && rx * rx + ry * ry > 1.0 / (d * d - 1.0);
                            let dir: Option<[f64; 3]> = if blind {
                                None
                            } else if displaced {
                                // The displaced eye, which is all the "Distortion" reading is: the
                                // frame's window is the plain rectilinear one FOV Control names, and the
                                // sphere is read where the ray from that eye meets it. Inside one radius
                                // the far meeting point is the one that counts, which is how winding the
                                // control brings the far side round without the window changing at all;
                                // outside it the ray stops reaching the sphere, and that is the cone
                                // above. Nothing is fitted to the plug-in here but the eye's own distance.
                                let n2 = 1.0 + rx * rx + ry * ry;
                                let inv = 1.0 / n2.sqrt();
                                let (ax, ay, az) = (rx * inv, ry * inv, inv);
                                let disc = d * d * az * az - d * d + 1.0;
                                let root = disc.max(0.0).sqrt();
                                let far = d * az + root;
                                let tau = if d < 1.0 || far > 0.0 { far } else { d * az - root };
                                Some([ax * tau, ay * tau, az * tau - d])
                            } else {
                                // The straight-line one, as the plug-in's own pass builds it: the frame's
                                // window is a rectilinear one widened to twice the angle below, and a
                                // point of it stands where its ray meets a cylinder of unit radius
                                // standing `distance` sphere radii behind the centre. Solving that
                                // meeting gives the azimuth with no acos and so no branch across the
                                // sphere's seam, and the pace rising towards the sides is a consequence
                                // of the cylinder rather than a number to fit: at a zeroed control the
                                // whole thing falls back to the plain rectilinear tangent, so the frame
                                // then shows the angle FOV Control names and nothing more, and a world
                                // vertical stays one column wide at any height.
                                // The window the cylinder is read through, widened by the stand-off and
                                // capped at a half turn of the sphere: past that the arc the eye covers
                                // stops growing, its edge sits on the horizon behind the centre, and no
                                // further distance buys more of the sphere in either direction.
                                let delta = 2.0 * (half + (d * half.sin()).clamp(-1.0, 1.0).asin());
                                // How far the cylinder's own width reaches, as a multiple of the frame's.
                                let (sd, cd) = (delta / 2.0).sin_cos();
                                let sh = (1.0 + d) * sd / (d + cd);
                                let (hg, vg) = (ux * 2.0 * sh, uy * 2.0 * sh * ar);
                                // The cylinder's own solve: k is the frame's x as a fraction of the
                                // stand-off, cl the cosine of the azimuth it buys, and s the factor
                                // that leaves nothing free to fit.
                                let kk = (hg / (1.0 + d)).powi(2);
                                let disc = kk * (1.0 - d * d) + 1.0;
                                if disc < 0.0 {
                                    // The line through the frame's point misses the cylinder's sphere:
                                    // no azimuth to place it at, so black rather than a clamped rim.
                                    None
                                } else {
                                    let cl = (disc.sqrt() - kk * d) / (kk + 1.0);
                                    let s = (cl + d) / (1.0 + d);
                                    let (lon, lat) = ((s * hg).atan2(cl), (s * vg).atan());
                                    let ccl = lat.cos();
                                    Some([lon.sin() * ccl, lat.sin(), lon.cos() * ccl])
                                }
                            };
                            dir.map_or([0.0, 0.0, 0.0, 1.0], |dir| sample_dir(&src, mvec(&r, dir)))
                        };
                        row[x * 4..x * 4 + 4].copy_from_slice(&o);
                    }
                });
            });
        }
        _ => {}
    }
}

/// A parameter value that must survive NaN/inf from hostile project files.
fn fix(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}
