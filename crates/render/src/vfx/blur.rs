//! Blur & Sharpen effects.

use filmcraft_project::EffectInstance;
use rayon::prelude::*;

use super::{Affine, FxCtx, Image, Vec2, blur_plane, bv, chv, enc, fv, luma, over, pv, smoothstep};
use crate::effects::gaussian;

/// Radius of a regular `n`-gon (circumradius 1, rotated by `rot`) in direction `theta`;
/// `n == 0` is a circle.
pub(super) fn poly_radius(n: u32, theta: f32, rot: f32) -> f32 {
    if n == 0 {
        return 1.0;
    }
    let seg = std::f32::consts::TAU / n as f32;
    let a = (theta - rot).rem_euclid(seg) - seg / 2.0;
    (std::f32::consts::PI / n as f32).cos() / a.cos()
}

/// Bokeh Blur (`gpufx::FxOp::Bokeh`, evaluated there): a lens-iris shaped gather blur with
/// highlight boost (bright points bloom into iris-shaped discs), on the image halved `levels`
/// times (large radii: the result is smooth) and scaled back up.
#[allow(clippy::too_many_arguments)]
pub(crate) fn bokeh(img: &mut Image, levels: u32, boost: f32, th: f32, sides: u32, rot: f32, rr: f32, rings: u32) {
    let (fw, fh) = (img.w, img.h);
    let mut work = img.clone();
    for _ in 0..levels {
        work = work.downsample2();
    }
    // boost highlights (energy, not weight: bright points stay bright after averaging)
    if boost > 0.0 {
        work.px.par_chunks_mut(4).for_each(|p| {
            if p[3] <= 1e-6 {
                return;
            }
            let l = luma(enc(Image::unpremul([p[0], p[1], p[2], p[3]])));
            let k = 1.0 + boost * smoothstep(th, 1.0, l);
            for v in &mut p[..3] {
                *v *= k;
            }
        });
    }
    let kernel = bokeh_kernel(sides, rot, rr, rings);
    let src = work.clone();
    let w = work.w;
    work.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut acc = [0f32; 4];
            for &(dx, dy, wt) in &kernel {
                let p = src.get_clamped((x as isize).saturating_add(dx as isize), (y as isize).saturating_add(dy as isize));
                for k in 0..4 {
                    acc[k] += p[k] * wt;
                }
            }
            row[x * 4..x * 4 + 4].copy_from_slice(&acc);
        }
    });
    *img = if levels > 0 { work.transformed(fw, fh, &Affine::scale(fw as f64 / work.w as f64, fh as f64 / work.h as f64)) } else { work };
}

/// How far (pixels) a Bokeh kernel offset reaches at most: more than any image is wide. A radius
/// can be far larger (a huge amount on an image too small to halve).
pub const KERNEL_REACH: i32 = 1 << 20;

/// Bokeh Blur's iris gather as whole-pixel weights (`dx`, `dy`, weight; sorted by row, then
/// column; the weights sum to 1): the mean of bilinear taps (`Image::sample_bilinear_clamped`) on
/// `rings` rings out to radius `rr` around each pixel, the shape a regular `sides`-gon rotated by
/// `rot` (`sides` 0: a circle).
///
/// A pixel's centre is a whole number and a half, so where a tap's four bilinear weights fall
/// relative to the pixel, and how much each gets, is the same for every pixel; so is clamping at
/// the image's edge, which moves a weight onto the edge pixel either way. Summing the weights per
/// offset once gives each pixel about a fifth of the reads: 441 taps at radius 10 read 1764
/// pixels, the kernel about 330. At most 4 entries a tap (2500 at 12 rings), however large `rr`;
/// offsets stay within ±[`KERNEL_REACH`], so adding one to a pixel position can't overflow.
pub fn bokeh_kernel(sides: u32, rot: f32, rr: f32, rings: u32) -> Vec<(i32, i32, f32)> {
    let rings = rings.min(12) as usize;
    let mut taps: Vec<(f32, f32)> = vec![(0.0, 0.0)];
    for ring in 1..=rings {
        let rad = rr * ring as f32 / rings as f32;
        let n = (ring * 8).max(6);
        for i in 0..n {
            let th = std::f32::consts::TAU * (i as f32 + 0.5 * (ring % 2) as f32) / n as f32;
            let pr = rad * poly_radius(sides, th, rot);
            taps.push((th.cos() * pr, th.sin() * pr));
        }
    }
    let inv = 1.0 / taps.len() as f32;
    let mut cells: Vec<(i32, i32, f32)> = Vec::with_capacity(taps.len() * 4);
    for (dx, dy) in taps {
        // a tap off at a non-finite offset reads the pixel itself
        let (dx, dy) = if dx.is_finite() && dy.is_finite() { (dx, dy) } else { (0.0, 0.0) };
        let (fx, fy) = (dx.floor(), dy.floor());
        let (tx, ty) = (dx - fx, dy - fy);
        // farther than any image is wide reads its edge pixel either way
        let reach = KERNEL_REACH as f32;
        let (x0, y0) = (fx.clamp(-reach, reach) as i32, fy.clamp(-reach, reach) as i32);
        let (x1, y1) = ((x0 + 1).min(KERNEL_REACH), (y0 + 1).min(KERNEL_REACH));
        cells.extend([(x0, y0, (1.0 - tx) * (1.0 - ty) * inv), (x1, y0, tx * (1.0 - ty) * inv), (x0, y1, (1.0 - tx) * ty * inv), (x1, y1, tx * ty * inv)]);
    }
    cells.sort_by_key(|c| (c.1, c.0));
    let mut kernel: Vec<(i32, i32, f32)> = Vec::with_capacity(cells.len());
    for (x, y, wt) in cells {
        match kernel.last_mut() {
            Some(last) if (last.0, last.1) == (x, y) => last.2 += wt,
            _ => kernel.push((x, y, wt)),
        }
    }
    kernel.retain(|c| c.2 != 0.0);
    kernel
}

/// Blur one channel of an image (0..3) with a Gaussian.
fn blur_channel(img: &mut Image, ch: usize, sx: f32, sy: f32, repeat: bool) {
    if sx <= 0.3 && sy <= 0.3 {
        return;
    }
    let mut plane = Image { w: img.w, h: img.h, px: img.px.as_chunks::<4>().0.iter().flat_map(|p| [p[ch], 0.0, 0.0, 0.0]).collect() };
    gaussian(&mut plane, sx, sy, repeat);
    img.px.par_chunks_mut(4).zip(plane.px.par_chunks(4)).for_each(|(p, q)| p[ch] = q[0]);
}

/// Channel Blur: independent Gaussian blur per R, G, B and alpha.
pub fn channel_blur(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let dims = chv(e, "dimensions");
    let repeat = bv(e, "repeat_edge");
    for (ch, id) in ["red", "green", "blue", "alpha"].iter().enumerate() {
        let s = fv(e, id, cx) * cx.px_scale * 0.5;
        blur_channel(img, ch, if dims == 2 { 0.0 } else { s }, if dims == 1 { 0.0 } else { s }, repeat);
    }
}

/// Mix between a stack of increasingly blurred copies by a per-pixel amount 0..1.
fn variable_blur(img: &mut Image, max_sigma: f32, amount: impl Fn(usize, usize) -> f32 + Sync) {
    if max_sigma <= 0.3 {
        return;
    }
    let levels = [0.0f32, 0.125, 0.25, 0.5, 1.0];
    let stack: Vec<Image> = levels
        .par_iter()
        .map(|&k| {
            let mut c = img.clone();
            if k > 0.0 {
                gaussian(&mut c, max_sigma * k, max_sigma * k, true);
            }
            c
        })
        .collect();
    let w = img.w;
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let a = amount(x, y).clamp(0.0, 1.0);
            let i = levels.partition_point(|&l| l <= a).clamp(1, levels.len() - 1);
            let (l0, l1) = (levels[i - 1], levels[i]);
            let t = ((a - l0) / (l1 - l0)).clamp(0.0, 1.0);
            let (p0, p1) = (stack[i - 1].get(x, y), stack[i].get(x, y));
            for k in 0..4 {
                row[x * 4 + k] = p0[k] + (p1[k] - p0[k]) * t;
            }
        }
    });
}

/// Compound Blur: blur amount per pixel from a blur layer's luminance (another track, or this
/// layer's own luminance when the Blur Layer is None).
pub fn compound(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let max = fv(e, "max", cx) * cx.px_scale * 0.5;
    let invert = bv(e, "invert");
    let layer = chv(e, "layer") as usize;
    let track = if layer > 0 { cx.env.and_then(|env| env.track(layer - 1).map(|t| (t, env.layer_to_output()))) } else { None };
    let stretch = bv(e, "stretch");
    let own = img.clone();
    let (iw, ih) = (img.w as f64, img.h as f64);
    variable_blur(img, max, |x, y| {
        let l = match &track {
            Some((t, m)) => {
                let p = if stretch {
                    m.apply(Vec2::new(x as f64 + 0.5, y as f64 + 0.5))
                } else {
                    Vec2::new((x as f64 + 0.5) / iw * t.w as f64, (y as f64 + 0.5) / ih * t.h as f64)
                };
                let s = t.sample_bilinear_clamped(p.x as f32, p.y as f32);
                filmcraft_color::linear_to_srgb(luma([s[0], s[1], s[2]]).clamp(0.0, 1.0))
            }
            None => {
                let s = own.get(x, y);
                filmcraft_color::linear_to_srgb(luma([s[0], s[1], s[2]]).clamp(0.0, 1.0))
            }
        };
        if invert { 1.0 - l } else { l }
    });
}

/// Focus Blur: sharp inside a radial or linear focus area, blurring smoothly outside it.
pub fn focus(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let amount = fv(e, "amount", cx) * cx.px_scale * 0.5;
    let c = pv(e, "center", cx, img);
    let linear = chv(e, "shape") == 1;
    let (s, co) = (fv(e, "angle", cx) as f64).to_radians().sin_cos();
    let size = fv(e, "size", cx) as f64 * cx.px_scale as f64 * 0.5;
    let feather = (fv(e, "feather", cx) as f64 * cx.px_scale as f64).max(1.0);
    let show = bv(e, "show");
    let dist = |x: usize, y: usize| -> f32 {
        let (dx, dy) = (x as f64 + 0.5 - c.x, y as f64 + 0.5 - c.y);
        let d = if linear { (-dx * s + dy * co).abs() } else { dx.hypot(dy) };
        (((d - size) / feather).clamp(0.0, 1.0)) as f32
    };
    variable_blur(img, amount, dist);
    if show {
        let w = img.w;
        img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let k = (1.0 - dist(x, y)) * 0.35;
                let p = &mut row[x * 4..x * 4 + 4];
                over(p, [k, 0.0, 0.0, k]);
            }
        });
    }
}

/// Reduce Interlace Flicker: a vertical-only softening across fields.
pub fn interlace_flicker(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let s = fv(e, "softness", cx) * cx.px_scale.max(0.25);
    gaussian(img, 0.0, s, true);
}

/// Surface Blur: an edge-preserving blur that smooths surfaces and keeps edges.
///
/// A guided filter with the image as its own guide (He, Sun and Tang, "Guided Image Filtering",
/// ECCV 2010, Algorithm 1): within Radius, variation below Threshold (texture, noise) averages
/// out and variation above it (edges) stays. **Detail** adds the finest band of what was removed
/// (below a 1 px Gaussian) back, so surfaces keep some fine texture.
///
/// Runs per channel on sRGB-encoded straight colour, where texture contrast is perceptual. The
/// filter's statistics weigh every sample by its alpha, so transparent pixels (and the black of
/// their straight colour) never pull visible edges. Each channel is written back as soon as it is
/// done, so only a few full-frame planes are alive at once.
///
/// At the frame's edge the filter's statistics repeat the edge pixels, as the paper's box filter
/// does, so a surface that runs off the frame stays a surface; Detail's band instead counts only
/// the pixels that are there, as it does at an alpha edge, so its blur is not pulled towards 0.
pub fn surface(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let (w, h) = (img.w, img.h);
    let scale = if cx.px_scale.is_finite() { cx.px_scale.max(0.0) } else { 1.0 };
    let radius = fv(e, "radius", cx) * scale;
    if w == 0 || h == 0 || radius.is_nan() || radius < 0.5 {
        return;
    }
    let r = radius.round().min(w.max(h) as f32) as usize;
    let sigma = 0.005 + 0.15 * unit(fv(e, "threshold", cx), 0.2);
    let detail = unit(fv(e, "detail", cx), 0.0);

    // alpha weights and their box sums, shared by the three channels
    // A pixel that is transparent, or whose alpha or colour is not a number, has no weight: it is
    // left out of every statistic and written back unchanged.
    let wt: Vec<f32> = img
        .px
        .as_chunks::<4>()
        .0
        .par_iter()
        .map(|p| if p[3].is_finite() && p[3] > 1e-6 && p[..3].iter().all(|c| c.is_finite()) { p[3].min(1.0) } else { 0.0 })
        .collect();
    let wsum = box_mean(&wt, w, h, r);
    // Detail's band is blurred with the same weights; their blur is shared by the three channels
    let wt_blur = if detail > 0.0 { blur_plane(&wt, w, h, scale) } else { Vec::new() };
    for k in 0..3 {
        // display value of channel k (0 where transparent: it has no weight)
        let i: Vec<f32> = img
            .px
            .as_chunks::<4>()
            .0
            .par_iter()
            .zip(&wt)
            .map(|(p, &wk)| {
                if wk == 0.0 {
                    return 0.0;
                }
                let v = filmcraft_color::linear_to_srgb((p[k] / p[3]).max(0.0));
                if v.is_finite() { v } else { 0.0 }
            })
            .collect();
        let mut q = guided(&i, &wt, &wsum, w, h, r, sigma * sigma);
        if detail > 0.0 {
            let removed: Vec<f32> = i.par_iter().zip(&q).zip(&wt).map(|((a, b), wt)| if *wt > 0.0 { a - b } else { 0.0 }).collect();
            let coarse = weighted_blur(&removed, &wt, &wt_blur, w, h, scale);
            q.par_iter_mut().zip(&removed).zip(&coarse).for_each(|((q, d), c)| *q += detail * (d - c));
        }
        drop(i);
        img.px.par_chunks_mut(4).zip(&q).zip(&wt).for_each(|((p, &v), &wk)| {
            let a = p[3];
            if wk == 0.0 {
                return;
            }
            // no upper clamp: HDR values above 1.0 keep their headroom
            let l = filmcraft_color::srgb_to_linear(v.max(0.0));
            if let Some(c) = p.get_mut(k)
                && l.is_finite()
            {
                *c = l * a;
            }
        });
    }
}

/// A 0…100 parameter as 0…1; `default` when it is not a number.
fn unit(v: f32, default: f32) -> f32 {
    if v.is_finite() { (v / 100.0).clamp(0.0, 1.0) } else { default }
}

/// Self-guided filter of one plane (He, Sun and Tang 2010, Algorithm 1 with guide I = input p),
/// with weighted statistics: per box, the `wt`-weighted mean and variance give
/// `a = var / (var + eps)` and `b = mean · (1 − a)`; their `wt`-weighted averages over the boxes
/// covering each sample give `q = a·I + b`. `wsum` is the box mean of `wt`. With every weight 1
/// this is the paper's filter; a sample of weight 0 does not count at all.
fn guided(i: &[f32], wt: &[f32], wsum: &[f32], w: usize, h: usize, r: usize, eps: f32) -> Vec<f32> {
    let wi: Vec<f32> = i.par_iter().zip(wt).map(|(v, k)| v * k).collect();
    let wi2: Vec<f32> = wi.par_iter().zip(i).map(|(a, v)| a * v).collect();
    let mean = box_mean(&wi, w, h, r);
    drop(wi);
    let mean_sq = box_mean(&wi2, w, h, r);
    drop(wi2);
    let eps = eps.max(1e-12);
    // per box, a and b from the weighted mean and variance, each weighted by its sample for the
    // second pass (computed in the two means' buffers)
    let (mut wa, mut wb) = (mean, mean_sq);
    wa.par_iter_mut().zip(wb.par_iter_mut()).zip(wsum).zip(wt).for_each(|(((m, m2), &s), &k)| {
        let (a, b) = if s > 1e-6 {
            let (mu, mu2) = (*m / s, *m2 / s);
            let var = (mu2 - mu * mu).max(0.0);
            let a = var / (var + eps);
            (a, mu - a * mu)
        } else {
            (1.0, 0.0)
        };
        (*m, *m2) = (k * a, k * b);
    });
    let ma = box_mean(&wa, w, h, r);
    drop(wa);
    let mb = box_mean(&wb, w, h, r);
    drop(wb);
    i.par_iter().zip(&ma).zip(&mb).zip(wsum).map(|(((&v, &a), &b), &s)| if s > 1e-6 { (a * v + b) / s } else { v }).collect()
}

/// Gaussian blur (sigma `sigma`) of a plane, each sample weighted by `wt`; `wt_blur` is
/// `blur_plane(wt, w, h, sigma)`. Samples of weight 0, and the area outside the frame, do not
/// count, so the result near an alpha edge or the frame's edge is the mean of the samples that are
/// there rather than pulled towards 0. Where no weighted sample is in reach, the result is 0.
fn weighted_blur(p: &[f32], wt: &[f32], wt_blur: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let weighted: Vec<f32> = p.par_iter().zip(wt).map(|(v, k)| v * k).collect();
    blur_plane(&weighted, w, h, sigma).iter().zip(wt_blur).map(|(&v, &k)| if k > 1e-6 { v / k } else { 0.0 }).collect()
}

/// Mean of the (2r+1)² box around every sample of a `w`×`h` plane, edges clamped; running sums
/// make it O(1) per sample for any radius.
fn box_mean(p: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    if w == 0 || h == 0 || p.len() != w * h {
        return p.to_vec();
    }
    let rows = box_rows_plane(p, w, r);
    let t = transpose_plane(&rows, w, h);
    drop(rows);
    let cols = box_rows_plane(&t, h, r);
    drop(t);
    transpose_plane(&cols, h, w)
}

/// Mean of the `2r + 1` samples around every sample of each row of a plane `w` wide, edges clamped.
fn box_rows_plane(p: &[f32], w: usize, r: usize) -> Vec<f32> {
    let mut out = vec![0f32; p.len()];
    let (last, ri) = (w as isize - 1, r as isize);
    let n = (2 * r + 1) as f64;
    out.par_chunks_mut(w).zip(p.par_chunks(w)).for_each(|(o, row)| {
        let at = |x: isize| f64::from(row.get(x.clamp(0, last) as usize).copied().unwrap_or(0.0));
        // The first window: r + 1 samples clamp to the first one, the next min(r, w - 1) are the
        // row's own, and any left over clamp to the last one. Counted, not summed, so a radius
        // wider than the row costs O(w), not O(r).
        let inside = r.min(w - 1);
        let mut acc = (r + 1) as f64 * at(0) + (1..=inside as isize).map(at).sum::<f64>() + (r - inside) as f64 * at(last);
        for (x, v) in o.iter_mut().enumerate() {
            *v = (acc / n) as f32;
            acc += at(x as isize + ri + 1) - at(x as isize - ri);
        }
    });
    out
}

/// The `h`×`w` transpose of a `w`×`h` plane. Each task fills a block of output rows (input
/// columns), reading each input row's short run of them in turn, so reads stay in cache.
fn transpose_plane(p: &[f32], w: usize, h: usize) -> Vec<f32> {
    const BLOCK: usize = 32;
    let mut t = vec![0f32; p.len()];
    t.par_chunks_mut(h * BLOCK).enumerate().for_each(|(b, cols)| {
        let x0 = b * BLOCK;
        for y in 0..h {
            let Some(run) = p.get(y * w + x0..(y * w + x0 + cols.len() / h).min(p.len())) else { continue };
            for (dx, &v) in run.iter().enumerate() {
                if let Some(o) = cols.get_mut(dx * h + y) {
                    *o = v;
                }
            }
        }
    });
    t
}

#[cfg(test)]
mod tests {
    use super::box_rows_plane;

    /// The running box mean equals the plain mean of the clamped window, for radii inside and
    /// wider than the row (where the first window is counted rather than summed).
    #[test]
    fn box_rows_match_the_clamped_window_mean() {
        let row = [0.3f32, -1.0, 2.5, 0.0, 7.0];
        let w = row.len();
        for r in [0usize, 1, 2, 4, 5, 9, 40] {
            let got = box_rows_plane(&row, w, r);
            for (x, g) in got.iter().enumerate() {
                let want = (x as isize - r as isize..=x as isize + r as isize).map(|i| f64::from(row[i.clamp(0, w as isize - 1) as usize])).sum::<f64>()
                    / (2 * r + 1) as f64;
                assert!((f64::from(*g) - want).abs() < 1e-5, "r {r}, x {x}: {g} vs {want}");
            }
        }
    }
}
