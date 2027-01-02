//! Dissolves (the classic Dip / Film / Additive family and Cross Dissolve (Legacy) stay in
//! `legacy.rs`, whose output the golden images pin). Cross Dissolve itself renders here, through
//! [`cross_dissolve`], with its own copy of the straight mix, so changes to the Legacy ids (#6351)
//! don't reach it.

use rayon::prelude::*;

use super::{Tx, add_light, bell, blurred, fbm, hash, luma, mid_mix, mix, paint, scale4, smoothstep};
use crate::image::Image;

/// Cross Dissolve at the progress in `t` (strictly between 0 and 1, same-size layers).
///
/// - Mix Eased (a new instance, [`filmcraft_project::vtransition::cross_dissolve_eased`]): the
///   Ease In / Ease Out curve of Premiere 26's (#4477), mixing the encoded pictures in a plain
///   Rec. 709 sequence (`plain`) and linear light in an HDR or wide-gamut one.
/// - Mix Straight (Linear Light), which an instance saved before #4477 has: a straight line in
///   linear light, the same pixels as before #4477 (the arithmetic of the old `legacy()` arm).
pub(crate) fn cross_dissolve(t: &Tx, plain: bool) -> Image {
    if !filmcraft_project::vtransition::cross_dissolve_eased(t.e) {
        return straight_mix(t.a, t.b, t.p);
    }
    let k = cross_dissolve_curve(t.p, t.num("ease_in"), t.num("ease_out"));
    if plain { encoded_mix(t.a, t.b, k) } else { t.a.clone().lerp(t.b, k) }
}

/// `a·(1 − k) + b·k` per value, in linear light: Cross Dissolve's mix before #4477, kept to the
/// bit (the same expression as the `legacy()` arm it came from).
fn straight_mix(a: &Image, b: &Image, k: f32) -> Image {
    let k = k.clamp(0.0, 1.0);
    let mut out = Image::new(a.w, a.h);
    out.px.par_iter_mut().zip(a.px.par_iter().zip(b.px.par_iter())).for_each(|(o, (x, y))| *o = x * (1.0 - k) + y * k);
    out
}

/// `a` and `b` mixed `k` of the way in the encoded signal: each unpremultiplied colour encoded with
/// the Rec. 709 curve FilmCraft decodes and encodes with, the premultiplied encoded values and the
/// alphas mixed, the result decoded again. A fully transparent pixel's values pass through as they
/// are. Shared: an encoded mix for other dissolves (#6351) should call this rather than add a second one.
pub(crate) fn encoded_mix(a: &Image, b: &Image, k: f32) -> Image {
    use filmcraft_color::{Transfer, from_linear, to_linear};
    let encoded = |c: f32, alpha: f32| if alpha > 0.0 { from_linear(c / alpha, Transfer::Bt709) * alpha } else { c };
    let mut out = Image::new(a.w, a.h);
    out.px.par_chunks_exact_mut(4).zip(a.px.par_chunks_exact(4)).zip(b.px.par_chunks_exact(4)).for_each(|((o, pa), pb)| {
        let alpha = pa[3] + (pb[3] - pa[3]) * k;
        for c in 0..3 {
            let (ea, eb) = (encoded(pa[c], pa[3]), encoded(pb[c], pb[3]));
            let m = ea + (eb - ea) * k;
            o[c] = if alpha > 0.0 { to_linear(m / alpha, Transfer::Bt709) * alpha } else { m };
        }
        o[3] = alpha;
    });
    out
}

/// Perceptual (≈ gamma 2.2) luma of a premultiplied linear pixel, 0..1.
pub(crate) fn perceptual_luma(c: [f32; 4]) -> f32 {
    luma(c).clamp(0.0, 1.0).powf(1.0 / 2.2)
}

/// How far Premiere 26's Cross Dissolve has mixed into B at progress `p`: a cubic Bézier ease from
/// (0, 0) to (1, 1) whose handles are the Ease In and Ease Out values (0-100) of its Visual Curve
/// Editor. Measured on Premiere Pro 26.5.2 exports with eases 0/0 (a straight line), 34/34
/// (default), 70/0 and 100/100: the handles reach `CROSS_DISSOLVE_HANDLE` of the ease value
/// along the time axis (#4477).
pub(crate) fn cross_dissolve_curve(p: f32, ease_in: f32, ease_out: f32) -> f32 {
    let p = if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 };
    if p <= 0.0 || p >= 1.0 {
        return p;
    }
    let handle = |v: f32| if v.is_finite() { (v / 100.0).clamp(0.0, 1.0) * CROSS_DISSOLVE_HANDLE } else { 0.0 };
    let (x1, x2) = (handle(ease_in), 1.0 - handle(ease_out));
    // x(s) = 3(1-s)²s·x1 + 3(1-s)s²·x2 + s³ rises monotonically from 0 to 1: find s with x(s) = p
    let x = |s: f32| 3.0 * (1.0 - s) * (1.0 - s) * s * x1 + 3.0 * (1.0 - s) * s * s * x2 + s * s * s;
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..30 {
        let mid = 0.5 * (lo + hi);
        if x(mid) < p {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let s = 0.5 * (lo + hi);
    3.0 * (1.0 - s) * s * s + s * s * s
}

/// The handle length per unit of ease that fits Premiere 26.5.2's Cross Dissolve (0.915 of the
/// ease value; 1.0 left 2-3 times the residual on the 70/0 and 100/100 exports).
const CROSS_DISSOLVE_HANDLE: f32 = 0.915;

/// The dissolve-family transition `id` at the progress in `t`; `None` for ids of other families.
pub(super) fn apply(id: &str, t: &Tx) -> Option<Image> {
    let p = t.p;
    Some(match id {
        "blur_dissolve" => {
            let sigma = t.px("blur") * 0.5;
            let k = smoothstep(0.25, 0.75, p);
            let sa = sigma * smoothstep(0.0, 0.6, p);
            let sb = sigma * (1.0 - smoothstep(0.4, 1.0, p));
            let ba = if k < 1.0 { blurred(t.a, sa) } else { t.a.clone() };
            let bb = if k > 0.0 { blurred(t.b, sb) } else { t.b.clone() };
            ba.lerp(&bb, k)
        }
        "burn_alpha" => {
            let col = t.color("burn_color");
            let soft = t.frac("softness").clamp(0.01, 1.0) * 0.3;
            let seed = t.seed();
            let scale = (220.0 * t.unit()).max(1.0);
            let thr = -soft + p * (1.0 + 2.0 * soft);
            let fade = (p * 10.0).min((1.0 - p) * 10.0).min(1.0);
            paint(t.w, t.h, |x, y| {
                let a = t.pa(x, y);
                // burn order: dark areas of A and the noise go first
                let g = 0.55 * fbm(x / scale, y / scale, seed) + 0.45 * (1.0 - perceptual_luma(a));
                let d = g - thr; // < 0 burnt through
                let k = 1.0 - smoothstep(-soft * 0.3, soft * 0.3, d);
                let base = mix(a, t.pb(x, y), k);
                let edge = (-(d / (soft * 0.6)).powi(2)).exp() * fade;
                let charred = if d > 0.0 { 1.0 - 0.6 * (-(d / soft).powi(2)).exp() * fade } else { 1.0 };
                add_light([base[0] * charred, base[1] * charred, base[2] * charred, base[3]], col, edge * 2.0)
            })
        }
        "dip_to_color" => {
            let col = t.color("color");
            let hold = t.frac("hold").clamp(0.0, 0.9);
            let half = (1.0 - hold) / 2.0;
            paint(t.w, t.h, |x, y| {
                if p < half {
                    mix(t.pa(x, y), col, p / half)
                } else if p > 1.0 - half {
                    mix(col, t.pb(x, y), (p - (1.0 - half)) / half)
                } else {
                    col
                }
            })
        }
        // a jump cut smoothed by morphing: both frames are warped along the dense optical flow
        // between them and blended, so the subject moves from its place in the outgoing shot to
        // its place in the incoming one instead of showing twice; where the frames do not
        // correspond (no consistent motion) it is the cross dissolve
        "morph_cut" => crate::flow::interpolate(t.a, t.b, p),
        "luma_fade" => {
            let soft = t.frac("softness").clamp(0.005, 1.0) * 0.5;
            let from_b = t.choice("source") == 1;
            let inv = t.flag("invert");
            let thr = -soft + p * (1.0 + 2.0 * soft);
            paint(t.w, t.h, |x, y| {
                let (a, b) = (t.pa(x, y), t.pb(x, y));
                let l = perceptual_luma(if from_b { b } else { a });
                let g = if inv { l } else { 1.0 - l };
                mix(a, b, smoothstep(-soft, soft, thr - g))
            })
        }
        "mosaic_transition" if t.choice("grid") == 1 => super::mosaic::apply(t),
        "mosaic_transition" => {
            let max = t.px("block_size").max(1.0);
            let bs = 1.0 + (max - 1.0) * bell(p);
            let k = mid_mix(p);
            let per_block = t.flag("dissolve");
            paint(t.w, t.h, |x, y| {
                if bs < 1.5 {
                    return mix(t.pa(x, y), t.pb(x, y), k);
                }
                let (bx, by) = ((x / bs).floor(), (y / bs).floor());
                let (sx, sy) = ((bx + 0.5) * bs, (by + 0.5) * bs);
                let kk = if per_block {
                    let r = hash(bx as i32, by as i32, 7);
                    smoothstep(r - 0.15, r + 0.15, k * 1.3 - 0.15)
                } else {
                    k
                };
                mix(t.sac(sx, sy), t.sbc(sx, sy), kk)
            })
        }
        "non_additive_dissolve" => {
            let (ka, kb) = ((2.0 * (1.0 - p)).min(1.0), (2.0 * p).min(1.0));
            paint(t.w, t.h, |x, y| {
                let a = scale4(t.pa(x, y), ka);
                let b = scale4(t.pb(x, y), kb);
                if luma(a) >= luma(b) { a } else { b }
            })
        }
        _ => return None,
    })
}
