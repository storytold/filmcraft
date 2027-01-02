//! Lights & Glows (and the glow-like Legacy Alpha Glow, the procedural Lens Flare).

use filmcraft_project::EffectInstance;
use filmcraft_project::effect::REFERENCE_GLOW;
use rayon::prelude::*;

use super::{
    Affine, FxCtx, Image, add_light, alpha_of, blend_simple, blur_plane, bv, chv, cv, fbm, fv, generate, hash01, highlights, lerp3, lin, luma, over, pv,
    smoothstep,
};
use crate::effects::gaussian;

fn blurred(src: &Image, sigma: f32) -> Image {
    let mut g = src.clone();
    gaussian(&mut g, sigma, sigma, false);
    g
}

/// Whether `e` follows the reference's glow ([`REFERENCE_GLOW`], #6370): a new instance does, one
/// saved before keeps the glow it was made with.
fn reference_glow(e: &EffectInstance) -> bool {
    bv(e, REFERENCE_GLOW)
}

/// Knee onset (display luma) for a Highlights Only / Threshold of `ho` % on a [`reference_glow`]
/// instance: the soft knee runs from here up to full white. A line tuned privately (#6370).
fn ho_knee(ho: f32) -> f32 {
    (0.353 + 0.015 * (ho - 40.0)).clamp(0.0, 0.95)
}

/// Add `light` (premultiplied linear) to `img`: Add or Screen.
fn add_image(img: &mut Image, light: &Image, gain: [f32; 3], screen: bool) {
    img.px.par_chunks_mut(4).zip(light.px.par_chunks(4)).for_each(|(p, l)| {
        let add = [l[0] * gain[0], l[1] * gain[1], l[2] * gain[2]];
        if screen {
            let a = [add[0].min(1.0), add[1].min(1.0), add[2].min(1.0)];
            for k in 0..3 {
                p[k] = p[k] + a[k] - p[k].min(1.0) * a[k];
            }
            p[3] = p[3] + (1.0 - p[3]) * a[0].max(a[1]).max(a[2]);
        } else {
            add_light(p, add);
        }
    });
}

fn saturate_image(img: &mut Image, sat: f32) {
    if (sat - 1.0).abs() < 1e-4 {
        return;
    }
    img.px.par_chunks_mut(4).for_each(|p| {
        let l = luma([p[0], p[1], p[2]]);
        for v in &mut p[..3] {
            *v = (l + (*v - l) * sat).max(0.0);
        }
    });
}

/// Replace the hue of a light buffer with `c` (keeping its luminance), by `k`.
fn tint(img: &mut Image, c: [f32; 3], k: f32) {
    if k <= 0.0 {
        return;
    }
    img.px.par_chunks_mut(4).for_each(|p| {
        let l = luma([p[0], p[1], p[2]]);
        for i in 0..3 {
            p[i] += (l * c[i] * 1.5 - p[i]) * k;
        }
    });
}

/// Piecewise-linear interpolation through `pts` (x ascending), held flat outside them.
fn piecewise(pts: &[(f32, f32)], x: f32) -> f32 {
    let (first, last) = (pts[0], pts[pts.len() - 1]);
    if x <= first.0 {
        return first.1;
    }
    for w in pts.windows(2) {
        if x <= w[1].0 {
            return w[0].1 + (w[1].1 - w[0].1) * (x - w[0].0) / (w[1].0 - w[0].0);
        }
    }
    last.1
}

/// Echo Glow on a [`reference_glow`] instance (#6370, tuned privately): the picture's highlights (knee
/// from [`ho_knee`]) are reduced to their outline, `|H − blur(H, Radius)|` with the faintest part cut
/// off, softened by 0.54 × Radius and kept in an echo at each scale `1 / (1 + Spread · v)` about the
/// picture's centre, for v = k / Echoes − phase, |v| < 0.45 (the echoes near the end of that range
/// fade out, the others by Decay; an echo whose scale would blow up is left out). The outline's gain
/// and cut-off, and a filled part that a low Threshold keeps, vary with Threshold (held flat outside
/// 30..90); the echoes slide by 0.0137 × Speed per second and wrap. Added in linear light, screened,
/// times Glow Color.
fn echo_glow_reference(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let ho = fv(e, "threshold", cx);
    let t0 = ho_knee(ho);
    let hi = highlights(img, t0, 1.0 - t0);
    let (w, h) = (img.w, img.h);
    let hm: Vec<f32> = hi.px.par_chunks(4).map(|p| (p[0] + p[1] + p[2]) / 3.0).collect();
    let sigma = fv(e, "radius", cx).max(0.0) * cx.px_scale;
    let b = blur_plane(&hm, w, h, sigma);
    let gain = piecewise(&[(30.0, 0.888), (60.0, 1.094), (90.0, 0.124), (100.0, 0.0)], ho);
    let cut = piecewise(&[(30.0, 0.065), (60.0, 0.05), (90.0, 0.097)], ho);
    let fill = 0.469 * ((60.0 - ho) / 30.0).clamp(0.0, 1.0);
    let f: Vec<f32> = hm.iter().zip(&b).map(|(&a, &b)| gain * ((a - b).abs() - cut).max(0.0).powf(0.728) + fill * a).collect();
    let f = blur_plane(&f, w, h, 0.54 * sigma);
    let fimg = Image { w, h, px: f.iter().flat_map(|&v| [v, 0.0, 0.0, 0.0]).collect() };
    let n = fv(e, "echoes", cx).clamp(1.0, 64.0).round() as i32;
    let spread = fv(e, "spread", cx);
    let decay = (fv(e, "decay", cx) / 100.0).clamp(0.0, 1.0);
    let step = 1.0 / n as f32;
    let phase = (0.0137 * fv(e, "speed", cx) as f64 * cx.seconds).rem_euclid(step as f64) as f32;
    let (ax, ay) = (w as f32 / 2.0, h as f32 / 2.0);
    let echoes: Vec<(f32, f32)> = (-n..=n)
        .filter_map(|k| {
            let v = k as f32 * step - phase;
            let wgt = ((0.45 - v.abs()) / 0.03).clamp(0.0, 1.0) * (1.0 - 2.0 * decay * v.abs());
            // Spread up to its range's end would put a pole in 1 / (1 + Spread · v): leave those echoes out
            let q = 1.0 + spread * v;
            (wgt > 0.0 && q > 0.1).then(|| (1.0 / q, wgt))
        })
        .collect();
    let mut light = Image::new(w, h);
    light.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut t = 0.0;
            for &(s, wgt) in &echoes {
                t += wgt * fimg.sample_bilinear_clamped(ax + (px - ax) / s, ay + (py - ay) / s)[0];
            }
            row[x * 4..x * 4 + 4].copy_from_slice(&[t, t, t, t.min(1.0)]);
        }
    });
    let col = lin(cv(e, "color", cx));
    let k = fv(e, "intensity", cx).max(0.0) / 80.0;
    add_image(img, &light, [k * col[0], k * col[1], k * col[2]], true);
}

/// Echo Glow: glow repeated in widening echoes that fade by Decay.
pub fn echo_glow(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    if reference_glow(e) {
        return echo_glow_reference(img, e, cx);
    }
    let hi = highlights(img, fv(e, "threshold", cx) / 100.0, 0.1);
    let n = fv(e, "echoes", cx).clamp(1.0, 12.0) as usize;
    let r = fv(e, "radius", cx) * cx.px_scale * 0.5;
    let spread = fv(e, "spread", cx).max(1.0);
    let inten = fv(e, "intensity", cx) / 100.0;
    let decay = 1.0 - fv(e, "decay", cx) / 100.0;
    let col = lin(cv(e, "color", cx));
    let layers: Vec<(Image, f32)> = (0..n).into_par_iter().map(|i| (blurred(&hi, r * spread.powi(i as i32)), decay.powi(i as i32))).collect();
    let mut acc = Image::new(img.w, img.h);
    for (l, wgt) in &layers {
        acc.px.par_iter_mut().zip(l.px.par_iter()).for_each(|(a, b)| *a += b * wgt);
    }
    let norm = inten / layers.iter().map(|l| l.1).sum::<f32>().max(1e-6) * 2.0;
    tint(&mut acc, col, 1.0);
    add_image(img, &acc, [norm; 3], false);
}

/// Sobel edge strength of display luma.
fn edges(img: &Image) -> Vec<f32> {
    let w = img.w;
    let mut out = vec![0.0f32; img.w * img.h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let l = |dx: isize, dy: isize| {
                let p = img.get_clamped(x as isize + dx, y as isize + dy);
                filmcraft_color::linear_to_srgb(luma([p[0], p[1], p[2]]).clamp(0.0, 1.0)) * p[3].min(1.0) + 0.0
            };
            let gx = l(1, -1) + 2.0 * l(1, 0) + l(1, 1) - l(-1, -1) - 2.0 * l(-1, 0) - l(-1, 1);
            let gy = l(-1, 1) + 2.0 * l(0, 1) + l(1, 1) - l(-1, -1) - 2.0 * l(0, -1) - l(1, -1);
            *o = (gx * gx + gy * gy).sqrt() / 4.0;
        }
    });
    out
}

/// Edge Glow: coloured glow along the picture's edges.
pub fn edge_glow(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    if reference_glow(e) {
        return edge_glow_reference(img, e, cx);
    }
    let th = fv(e, "threshold", cx) / 100.0;
    let width = fv(e, "width", cx) * cx.px_scale;
    let r = fv(e, "radius", cx) * cx.px_scale * 0.5;
    let inten = fv(e, "intensity", cx) / 100.0;
    let col = lin(cv(e, "color", cx));
    let mut m: Vec<f32> = edges(img).into_iter().map(|v| smoothstep(th, th + 0.1, v)).collect();
    if width > 1.0 {
        m = blur_plane(&m, img.w, img.h, width * 0.5).into_iter().map(|v| (v * 3.0).min(1.0)).collect();
    }
    let core = m.clone();
    let halo = blur_plane(&m, img.w, img.h, r);
    let mut light = Image::new(img.w, img.h);
    light.px.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
        let v = (core[i] * 0.6 + halo[i] * 1.6) * inten;
        p.copy_from_slice(&[col[0] * v, col[1] * v, col[2] * v, v.min(1.0)]);
    });
    if bv(e, "only") {
        *img = Image::new(img.w, img.h);
    }
    add_image(img, &light, [1.0; 3], false);
}

/// Top of the Edge Glow highlight knee (display luma), past white: tuned privately (#6370);
/// it stays put as the threshold moves.
const EDGE_KNEE_TOP: f32 = 1.86;

/// Edge Glow as the reference draws it (#6370): the Sobel edge of the highlights' linear luma
/// (above a soft knee from Edge Threshold to past white), in the highlights' own colour times Glow
/// Color, blurred by σ = 0.75 × Glow Radius (size), gain 3.25 × (Intensity / 80 %)^3.1 and screened in linear light. Edge Width thickens the
/// edge line (2 px). The edge measure is scaled by the working resolution, so preview
/// and export glow alike.
fn edge_glow_reference(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let th = fv(e, "threshold", cx) / 100.0;
    let width = fv(e, "width", cx).max(1.0);
    let sigma = 0.75 * fv(e, "radius", cx) * cx.px_scale;
    let gain = 3.25 * (fv(e, "intensity", cx).max(0.0) / 80.0).powf(3.1);
    let col = lin(cv(e, "color", cx));
    let hi = highlights(img, th, (EDGE_KNEE_TOP - th).max(1e-3));
    let (w, h) = (img.w, img.h);
    let l: Vec<f32> = hi.px.par_chunks(4).map(|p| luma([p[0], p[1], p[2]])).collect();
    let mut light = Image::new(w, h);
    light.px.par_chunks_mut(w.max(1) * 4).enumerate().for_each(|(y, row)| {
        let index = |x: isize, y: isize| y.clamp(0, h as isize - 1) as usize * w + x.clamp(0, w as isize - 1) as usize;
        let at = |x, y| l[index(x, y)];
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (x as isize, y as isize);
            let gx = at(x + 1, y - 1) + 2.0 * at(x + 1, y) + at(x + 1, y + 1) - at(x - 1, y - 1) - 2.0 * at(x - 1, y) - at(x - 1, y + 1);
            let gy = at(x - 1, y + 1) + 2.0 * at(x, y + 1) + at(x + 1, y + 1) - at(x - 1, y - 1) - 2.0 * at(x, y - 1) - at(x + 1, y - 1);
            let v = (gx * gx + gy * gy).sqrt() / 4.0 * cx.px_scale;
            if v == 0.0 {
                continue;
            }
            let mut sample = index(x, y);
            // The dark side of an edge gets its colour from the nearby highlight.
            if l[sample] <= 1e-6 {
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let neighbour = index(x + dx, y + dy);
                        if l[neighbour] > l[sample] {
                            sample = neighbour;
                        }
                    }
                }
            }
            let source = &hi.px[sample * 4..sample * 4 + 3];
            for (out, (&rgb, tint)) in pixel[..3].iter_mut().zip(source.iter().zip(col)) {
                *out = v * (rgb / l[sample].max(1e-6)).clamp(0.0, 4.0) * tint;
            }
            pixel[3] = v.min(1.0);
        }
    });
    if width > 2.0 {
        let spread = 0.5 * width * cx.px_scale;
        gaussian(&mut light, spread, spread, false);
        light.px.par_iter_mut().for_each(|p| *p *= width / 2.0);
    }
    let light = blurred(&light, sigma);
    if bv(e, "only") {
        *img = Image::new(w, h);
    }
    add_image(img, &light, [gain; 3], true);
}

/// Sum of `a^k · src(p − k·d)` for k = 0…len (an exponentially decaying streak), by doubling.
/// `len` sets the decay and normalisation; `reach` (at most `len`) bounds how far the passes go.
fn streak(src: &Image, dir: (f32, f32), len: f32, reach: f32) -> Image {
    let a = (-1.0 / len.max(1.0)).exp();
    let mut s = src.clone();
    let mut n = 1.0f32;
    while n < reach * 3.0 {
        let prev = s.clone();
        let k = a.powf(n);
        let (dx, dy) = (dir.0 * n, dir.1 * n);
        let w = s.w;
        s.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let q = prev.sample_bilinear(x as f32 + 0.5 - dx, y as f32 + 0.5 - dy);
                for c in 0..4 {
                    row[x * 4 + c] += q[c] * k;
                }
            }
        });
        n *= 2.0;
    }
    let norm = 1.0 - a;
    s.px.par_iter_mut().for_each(|v| *v *= norm);
    s
}

/// Glint on a [`reference_glow`] instance (#6370, tuned privately): the highlights (knee from
/// [`ho_knee`]) are smeared along `Rays` arms evenly turned from Rotation, each a straight streak
/// whose strength falls linearly to nothing at its length: 5 px per unit of Cross Scale for the arms
/// at even positions and of Length for the others. The gain is 0.0018 per half-resolution pixel of
/// smear at Intensity 80 %, growing with Intensity^1.45, added in linear light, screened, times Color
/// (Colorize works as on a saved Glint). A long arm takes at most 64 steps, so a very long Length
/// costs no more. Softening the highlights for the sampling interval keeps the streaks continuous.
fn glint_reference(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let t0 = ho_knee(fv(e, "threshold", cx));
    let mut hi = highlights(img, t0, 1.0 - t0);
    let (fw, fh) = (img.w, img.h);
    let mut down = 1.0f32;
    while hi.w > 960 {
        hi = hi.downsample2();
        down *= 2.0;
    }
    let rays = [2usize, 4, 6, 8][chv(e, "rays").min(3) as usize];
    let unit = 5.0 * cx.px_scale / down;
    let (len_cross, len_glint) = (fv(e, "cross", cx).max(0.0) * unit, fv(e, "length", cx).max(0.0) * unit);
    let rot = fv(e, "rotation", cx).to_radians();
    let reach = (hi.w + hi.h) as f32;
    let step = (3.0f32).max(unit * 0.5).max(len_cross.max(len_glint).min(reach) / 64.0);
    let gain = 0.0018 * step * down / (2.0 * cx.px_scale) * (fv(e, "intensity", cx).clamp(0.0, 1000.0) / 80.0).powf(1.45);
    let soften = (step - 1.0) * 0.5;
    gaussian(&mut hi, soften, soften, false);
    // arms alternate Cross Scale and Glint Scale around the circle; with 4 or 8 arms each line is symmetric,
    // with 2 or 6 its two halves differ in length
    let arms: Vec<((f32, f32), f32)> = (0..rays)
        .map(|i| {
            let a = rot + std::f32::consts::TAU * i as f32 / rays as f32;
            ((a.cos(), -a.sin()), if i % 2 == 0 { len_cross } else { len_glint })
        })
        .collect();
    let w = hi.w;
    let mut light = Image::new(hi.w, hi.h);
    light.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut sum = [0.0; 3];
            for &((ux, uy), len) in &arms {
                let mut a = 0.0;
                // past the picture's extent a longer streak adds nothing (its fall-off still uses `len`)
                while a < len.min(reach) {
                    let weight = 1.0 - a / len;
                    let sample = hi.sample_bilinear(px - a * ux, py - a * uy);
                    for (dst, src) in sum.iter_mut().zip(sample) {
                        *dst += weight * src;
                    }
                    a += step;
                }
            }
            let [r, g, b] = sum.map(|v| v * gain);
            row[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, r.max(g).max(b).min(1.0)]);
        }
    });
    let mut light = if down > 1.0 { light.transformed(fw, fh, &Affine::scale(fw as f64 / light.w as f64, fh as f64 / light.h as f64)) } else { light };
    let col = lin(cv(e, "color", cx));
    tint(&mut light, col, fv(e, "colorize", cx) / 100.0);
    add_image(img, &light, col, true);
}

/// Glint: star streaks from the brightest points.
pub fn glint(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    if reference_glow(e) {
        return glint_reference(img, e, cx);
    }
    let hi = highlights(img, fv(e, "threshold", cx) / 100.0, 0.08);
    let rays = [2usize, 4, 6, 8][chv(e, "rays").min(3) as usize];
    let len = fv(e, "length", cx) * cx.px_scale;
    // past the picture's extent a longer streak adds nothing but more full-image passes (its weighting still uses `len`)
    let reach = len.clamp(0.0, (hi.w + hi.h) as f32);
    let rot = fv(e, "rotation", cx).to_radians();
    let inten = fv(e, "intensity", cx) / 100.0 * 3.0;
    let col = lin(cv(e, "color", cx));
    let colorize = fv(e, "colorize", cx) / 100.0;
    let parts: Vec<Image> = (0..rays)
        .into_par_iter()
        .map(|i| {
            let a = rot + std::f32::consts::TAU * i as f32 / rays as f32;
            streak(&hi, (a.cos(), a.sin()), len * 0.35, reach * 0.35)
        })
        .collect();
    let mut acc = Image::new(img.w, img.h);
    for p in &parts {
        acc.px.par_iter_mut().zip(p.px.par_iter()).for_each(|(a, b)| *a += b);
    }
    tint(&mut acc, col, colorize);
    add_image(img, &acc, [inten * col[0].max(0.2), inten * col[1].max(0.2), inten * col[2].max(0.2)], false);
}

/// Light Leaks: seeded, animated light washes and streaks.
pub fn light_leaks(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    if e.uses_light_leak_washes() {
        light_leak_washes(img, e, cx);
        return;
    }
    let saved_color = |id: &str| {
        e.param(id)
            .and_then(|p| p.value_at(cx.t).as_color())
            .or_else(|| e.def().and_then(|d| d.param(id)).and_then(|p| e.missing_value(p).as_color()))
            .unwrap_or([1.0; 4])
    };
    let c1 = lin(saved_color("c1"));
    let c2 = lin(saved_color("c2"));
    let inten = fv(e, "intensity", cx) / 100.0;
    let scale = (fv(e, "scale", cx) / 100.0).max(0.05) * img.w.max(img.h) as f32 * 0.6;
    let dir = fv(e, "direction", cx).to_radians();
    let t = (cx.seconds * fv(e, "speed", cx) as f64) as f32;
    let seed = fv(e, "seed", cx).max(0.0) as u64;
    let mode = chv(e, "mode");
    let (dx, dy) = (dir.cos(), dir.sin());
    let (w, h) = (img.w as f32, img.h as f32);
    generate(img, |x, y, p| {
        let (u, v) = (x / scale, y / scale);
        // stronger towards the edge the leak enters from
        let along = ((x / w - 0.5) * dx + (y / h - 0.5) * dy) * 2.0;
        let bias = smoothstep(-0.2, 1.0, -along);
        let n = fbm(u + dx * t * 0.3, v + dy * t * 0.3, t * 0.15, 3.0, seed) * 0.5 + 0.5;
        let m = fbm(u * 0.7 + 5.2, v * 0.7, t * 0.1 + 9.0, 2.0, seed) * 0.5 + 0.5;
        let k = smoothstep(0.35, 0.85, n) * bias * inten;
        let light = lerp3(c1, c2, m).map(|c| c * k);
        let base = Image::unpremul(p);
        let o = match mode {
            1 => [base[0] + light[0], base[1] + light[1], base[2] + light[2]],
            2 => blend_simple(4, base, lerp3(base, light.map(|q| q + 0.5), k.min(1.0))),
            _ => blend_simple(2, base, light),
        };
        let a = p[3] + (1.0 - p[3]) * k.min(1.0);
        [o[0] * a, o[1] * a, o[2] * a, a]
    });
}

/// Full-frame coloured washes, a diagonal streak and a soft central falloff. The model was tuned
/// to private aggregate observations made by a separate observer on generated neutral plates (#6370).
fn light_leak_washes(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let intensity = (fv(e, "intensity", cx) / 100.0).clamp(0.0, 1.0);
    if intensity == 0.0 {
        return;
    }
    let (left, right) = (lin(cv(e, "c1", cx)), lin(cv(e, "c2", cx)));
    let direction = fv(e, "direction", cx).to_radians();
    let (sine, cosine) = direction.sin_cos();
    let (half_width, half_height) = (img.w as f32 * 0.5, img.h as f32 * 0.5);
    let size = half_width.max(half_height).max(1.0) * (fv(e, "scale", cx) / 100.0).clamp(0.1, 10.0);
    let elapsed = cx.seconds * f64::from(fv(e, "speed", cx));
    let travel = (elapsed * 0.45).sin() as f32;
    let seed = fv(e, "seed", cx).max(0.0) as u64;
    let variation = if seed == 0 { 0.0 } else { (hash01(0, 0, 0, seed) - 0.5) * 0.5 };
    let mode = chv(e, "mode");

    generate(img, |x, y, p| {
        let x = (x - half_width) / size;
        let y = (y - half_height) / size;
        let along = x * cosine - y * sine;
        let across = x * sine + y * cosine;
        let wash = smoothstep(-0.3, 0.46, across + variation);
        let mut color = lerp3(left, right, wash);
        // A broad band crosses the dim side as the leak drifts.
        let drift = (1.0 - smoothstep(0.0, 0.46, (across + 0.47 - travel * 0.22).abs())) * travel.abs() * 0.38;
        color = lerp3(color, [left[0], (left[1] + right[1]) * 0.5, left[2] * 0.55], drift);
        let streak = 1.0 - smoothstep(0.006, 0.029, (across + variation - travel * 0.018).abs());
        color = lerp3(color, right.map(|v| v * 1.35), streak * smoothstep(0.06, 0.28, along.abs()) * 0.7);
        let falloff = smoothstep(0.012, 0.23, x.hypot(y));
        let coverage = falloff * intensity;
        let light = color.map(|v| v * coverage);
        let base = Image::unpremul(p);
        let rgb = match mode {
            1 => blend_simple(1, base, light),
            2 => lerp3(base, blend_simple(4, base, color), coverage),
            _ => blend_simple(2, base, light),
        };
        let alpha = p[3] + (1.0 - p[3]) * coverage * color.into_iter().fold(0.0, f32::max).clamp(0.0, 1.0);
        [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha]
    });
}

/// RGB Split: red and blue sampled from opposite offsets (linear or radial from a centre).
pub fn rgb_split(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let amt = fv(e, "amount", cx) * cx.px_scale;
    if amt.abs() < 1e-3 {
        return;
    }
    let radial = chv(e, "mode") == 1;
    let ang = fv(e, "angle", cx).to_radians();
    let c = pv(e, "center", cx, img);
    let blend = fv(e, "blend", cx) / 100.0;
    let maxd = ((img.w as f64).hypot(img.h as f64) / 2.0) as f32;
    let src = img.clone();
    let w = img.w;
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let (ox, oy) = if radial {
                let (dx, dy) = (px - c.x as f32, py - c.y as f32);
                (dx / maxd * amt, dy / maxd * amt)
            } else {
                (ang.cos() * amt, ang.sin() * amt)
            };
            let r = src.sample_bilinear(px - ox, py - oy);
            let g = src.get(x, y);
            let b = src.sample_bilinear(px + ox, py + oy);
            let o = [r[0], g[1], b[2], r[3].max(g[3]).max(b[3])];
            for k in 0..4 {
                row[x * 4 + k] = o[k] + (g[k] - o[k]) * blend;
            }
        }
    });
}

/// Volumetric Rays: light shafts radiating from a source point (radial blur of the highlights).
pub fn volumetric_rays(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    if reference_glow(e) {
        return volumetric_rays_reference(img, e, cx);
    }
    let c = pv(e, "center", cx, img);
    let len = fv(e, "length", cx) / 100.0;
    let inten = fv(e, "intensity", cx) / 100.0;
    let col = lin(cv(e, "color", cx));
    let only = bv(e, "only");
    let mut hi = highlights(img, fv(e, "threshold", cx) / 100.0, 0.1);
    let (fw, fh) = (img.w, img.h);
    let mut down = 1.0;
    while hi.w > 960 {
        hi = hi.downsample2();
        down *= 2.0;
    }
    let (ccx, ccy) = ((c.x / down) as f32, (c.y / down) as f32);
    const N: usize = 48;
    let src = hi.clone();
    let w = hi.w;
    hi.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut acc = [0.0f32; 4];
            let mut wsum = 0.0;
            for i in 0..N {
                let t = i as f32 / N as f32 * len;
                let s = src.sample_bilinear(px + (ccx - px) * t, py + (ccy - py) * t);
                let wgt = 1.0 - i as f32 / N as f32 * 0.6;
                for k in 0..4 {
                    acc[k] += s[k] * wgt;
                }
                wsum += wgt;
            }
            for k in 0..4 {
                row[x * 4 + k] = acc[k] / wsum;
            }
        }
    });
    let rays = if down > 1.0 { hi.transformed(fw, fh, &Affine::scale(fw as f64 / hi.w as f64, fh as f64 / hi.h as f64)) } else { hi };
    if only {
        *img = Image::new(fw, fh);
    }
    add_image(img, &rays, col.map(|v| v * inten * 2.5), false);
}

/// Volumetric Rays as the reference draws them (#6370): each pixel sums the softened highlights
/// (8 px blur, knee from [`ho_knee`] up to white) at `c + (p − c) / (1 + u)` for u = 0…0.99 in steps
/// of 0.01, weighted `A · e^(−u/λ)`: a streak behind each highlight, away from the light, that
/// fades with distance. A = 0.326 at Intensity 60 % and λ = 0.106 at Ray Length 75, tuned privately (#6370) and scaled as (Intensity / 60 %)² and (Ray Length / 75)^1.3; the sum is added
/// in linear light, times Ray Color.
fn volumetric_rays_reference(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    const DU: f32 = 0.01;
    let c = pv(e, "center", cx, img);
    let lambda = 0.106 * (fv(e, "length", cx).max(0.0) / 75.0).powf(1.3);
    let amp = 0.326 * (fv(e, "intensity", cx).max(0.0) / 60.0).powi(2);
    let col = lin(cv(e, "color", cx));
    let only = bv(e, "only");
    let t0 = ho_knee(fv(e, "threshold", cx));
    let mut hi = highlights(img, t0, 1.0 - t0);
    let (fw, fh) = (img.w, img.h);
    let mut down = 1.0;
    while hi.w > 960 {
        hi = hi.downsample2();
        down *= 2.0;
    }
    // The blur is at least what keeps the steps of the sum from showing as beads: two steps are
    // up to r_max × DU apart (r_max, the farthest corner from the light in working pixels), so
    // the streaks stay as smooth at UHD as at 1080p.
    let r_max =
        [(0.0, 0.0), (fw as f64, 0.0), (0.0, fh as f64), (fw as f64, fh as f64)].iter().map(|&(x, y)| (x - c.x).hypot(y - c.y)).fold(0.0, f64::max) as f32;
    let sigma = (8.0 * cx.px_scale).max(r_max * DU / 1.5) / down as f32;
    gaussian(&mut hi, sigma, sigma, false);
    // the weights, up to where they no longer add anything visible (u < 1)
    let weights: Vec<(f32, f32)> = if lambda > 1e-6 {
        (0..100).map(|i| i as f32 * DU).map(|u| (u, (-u / lambda).exp())).take_while(|&(_, w)| w >= 1e-4).collect()
    } else {
        vec![(0.0, 1.0)]
    };
    let (ccx, ccy) = ((c.x / down) as f32, (c.y / down) as f32);
    let src = hi.clone();
    let w = hi.w;
    hi.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let mut acc = [0.0f32; 4];
            for &(u, wgt) in &weights {
                let s = src.sample_bilinear(ccx + (px - ccx) / (1.0 + u), ccy + (py - ccy) / (1.0 + u));
                for k in 0..4 {
                    acc[k] += s[k] * wgt;
                }
            }
            row[x * 4..x * 4 + 4].copy_from_slice(&acc);
        }
    });
    let rays = if down > 1.0 { hi.transformed(fw, fh, &Affine::scale(fw as f64 / hi.w as f64, fh as f64 / hi.h as f64)) } else { hi };
    if only {
        *img = Image::new(fw, fh);
    }
    add_image(img, &rays, col.map(|v| v * amp), false);
}

/// Wonder Glow: a rich multi-scale glow (three radii) with saturation and colour controls.
pub fn wonder_glow(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    if reference_glow(e) {
        return wonder_glow_reference(img, e, cx);
    }
    let mut hi = highlights(img, fv(e, "threshold", cx) / 100.0, 0.15);
    saturate_image(&mut hi, fv(e, "saturation", cx) / 100.0);
    if bv(e, "use_color") {
        tint(&mut hi, lin(cv(e, "color", cx)), 1.0);
    }
    let r = fv(e, "radius", cx) * cx.px_scale * 0.5;
    let inten = fv(e, "intensity", cx) / 100.0;
    let parts: Vec<(Image, f32)> = [(0.25f32, 0.45f32), (1.0, 0.35), (3.0, 0.2)].par_iter().map(|&(k, wgt)| (blurred(&hi, r * k), wgt)).collect();
    let mut acc = Image::new(img.w, img.h);
    for (p, wgt) in &parts {
        acc.px.par_iter_mut().zip(p.px.par_iter()).for_each(|(a, b)| *a += b * wgt);
    }
    add_image(img, &acc, [inten * 1.5; 3], chv(e, "mode") == 1);
}

/// Wonder Glow as the reference draws it (#6370): the highlights above a soft knee from
/// [`ho_knee`] up to white, one Gaussian of σ = 0.458 × Radius and a gain of
/// 0.39 × (Intensity / 60 %)^3 × (Radius / 50)^1.8 (the reference's glow grows much faster than
/// linearly with both), added (or screened) in linear light. Saturation and Glow Color work as before.
fn wonder_glow_reference(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let t0 = ho_knee(fv(e, "threshold", cx));
    let mut hi = highlights(img, t0, 1.0 - t0);
    saturate_image(&mut hi, fv(e, "saturation", cx) / 100.0);
    if bv(e, "use_color") {
        tint(&mut hi, lin(cv(e, "color", cx)), 1.0);
    }
    let radius = fv(e, "radius", cx).max(0.0);
    let glow = blurred(&hi, 0.458 * radius * cx.px_scale);
    let gain = 0.39 * (fv(e, "intensity", cx).max(0.0) / 60.0).powi(3) * (radius / 50.0).powf(1.8);
    add_image(img, &glow, [gain; 3], chv(e, "mode") == 1);
}

/// Lens Flare (26.5 rebuild): core glow, halo, ghosts along the line through the frame centre and
/// a lens-type-dependent streak; tinted by Flare Color, scaled by Size.
pub fn lens_flare(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let c = pv(e, "center", cx, img);
    let br = fv(e, "brightness", cx) / 100.0;
    let blend = fv(e, "blend", cx) / 100.0;
    let lens = chv(e, "lens_type");
    let tintc = lin(cv(e, "color", cx));
    let size = (fv(e, "size", cx) / 100.0).max(0.05) as f64;
    let ghosts = fv(e, "ghosts", cx).clamp(0.0, 8.0) as usize;
    let (w, h) = (img.w as f64, img.h as f64);
    let (mx, my) = (w / 2.0, h / 2.0);
    let scale = w.max(h) * size;
    let core_k = [18.0, 26.0, 14.0, 22.0][lens.min(3) as usize];
    // a broad glow that lifts the whole frame; the reference leaves black far from the flare black,
    // so a new instance has none (#6370)
    let broad = if reference_glow(e) { 0.0 } else { 0.08 };
    let ghost_list: Vec<(f64, f64, [f32; 3])> = (0..ghosts)
        .map(|i| {
            let t = 0.35 + i as f64 * 0.42 + hash01(i as i64, lens as i64, 0, 7) as f64 * 0.2;
            let r = 0.02 + hash01(i as i64, lens as i64, 1, 7) as f64 * 0.07;
            let hue = [[0.4, 0.6, 1.0], [1.0, 0.5, 0.3], [0.4, 1.0, 0.5], [0.9, 0.4, 1.0]][i % 4];
            (t, r, hue)
        })
        .collect();
    let wi = img.w;
    img.px.par_chunks_mut(wi * 4).enumerate().for_each(|(y, row)| {
        for x in 0..wi {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            let d = (px - c.x).hypot(py - c.y) / scale;
            let core = 0.35 * (-d * core_k).exp() + broad * (-d * 3.0).exp();
            let mut add = [core as f32; 3];
            if lens == 1 || lens == 2 {
                let ring = (1.0 - ((d - 0.12) / 0.012).abs()).max(0.0) * 0.08;
                for (k, v) in add.iter_mut().enumerate() {
                    *v += (ring * [0.6, 0.8, 1.0][k]) as f32;
                }
            }
            if lens == 3 {
                // anamorphic: long horizontal streak
                let s = (-((py - c.y).abs() / scale) * 160.0).exp() * (-((px - c.x).abs() / scale) * 2.0).exp() * 0.5;
                add[0] += s as f32 * 0.5;
                add[1] += s as f32 * 0.7;
                add[2] += s as f32;
            }
            for (t, rad, hue) in &ghost_list {
                let gx = c.x + (mx - c.x) * 2.0 * t;
                let gy = c.y + (my - c.y) * 2.0 * t;
                let dd = (px - gx).hypot(py - gy) / scale;
                let g = ((1.0 - ((dd - rad) / 0.01).abs()).max(0.0) * 0.12 + if dd < *rad { 0.05 } else { 0.0 }) as f32;
                for k in 0..3 {
                    add[k] += hue[k] * g;
                }
            }
            let p = &mut row[x * 4..x * 4 + 4];
            let k = br * (1.0 - blend);
            add_light(p, [add[0] * tintc[0] * k, add[1] * tintc[1] * k, add[2] * tintc[2] * k]);
        }
    });
}

/// Alpha Glow (Legacy): glow outward from the alpha edges, Start Color fading to End Color.
pub fn alpha_glow(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let r = fv(e, "glow", cx) * cx.px_scale * 0.5;
    if r <= 0.3 {
        return;
    }
    let bright = fv(e, "brightness", cx) / 255.0;
    let sc = lin(cv(e, "start_color", cx));
    let ec = lin(cv(e, "end_color", cx));
    let use_end = bv(e, "use_end");
    let fade = bv(e, "fade_out");
    let a = alpha_of(img);
    let g = blur_plane(&a, img.w, img.h, r);
    img.px.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
        let gv = (g[i] * 2.0).min(1.0);
        let k = if fade {
            gv * bright
        } else if gv > 0.02 {
            bright
        } else {
            0.0
        };
        if k <= 0.0 || p[3] >= 1.0 {
            return;
        }
        let col = if use_end { lerp3(ec, sc, gv) } else { sc };
        // glow behind the layer
        let under = [col[0] * k, col[1] * k, col[2] * k, k];
        let front = [p[0], p[1], p[2], p[3]];
        let mut o = under;
        over(&mut o, front);
        p.copy_from_slice(&o);
    });
}
