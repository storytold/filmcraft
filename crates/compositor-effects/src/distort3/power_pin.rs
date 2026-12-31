//! Shared CPU/GPU extent of Perspective Pin's extrapolated source rectangle.

use effectcraft_geom::{Mat3, vec2};

/// Relative source-plane rounding allowance, shared with the GPU uniform. Four f32
/// epsilons cover storage and the two products/additions of the three-term plane dot.
/// Only ambiguous samples in an extended source domain use this transparent boundary band.
pub const POWER_PIN_SHEET_EPSILON: f32 = 4.0 * f32::EPSILON;

/// `(min u, min v, max u, max v)` retaining the quad and layer content a negative expansion reveals.
/// Crossed and zero-size source axes keep their existing unit-domain behavior.
pub fn power_pin_domain(rect: [f64; 4], size: [f64; 2]) -> [f64; 4] {
    let mut uv = [0.0, 0.0, 1.0, 1.0];
    for axis in 0..2 {
        let (lo, hi) = (rect[axis], rect[axis + 2]);
        let span = hi - lo;
        if span > 1e-9 && [lo, hi, size[axis]].iter().all(|v| v.is_finite()) {
            uv[axis] = (-lo / span).min(0.0);
            uv[axis + 2] = ((size[axis] - lo) / span).max(1.0);
        }
    }
    uv
}

/// Symmetric buffer padding for the original and extended quad, in buffer pixels.
/// The exact partial-perspective path can also return directional padding below.
/// Perspective poles can make extrapolation unbounded; retain the existing 4096-pixel
/// extent limit and one-pixel guard. The buffer's pixel budget further clamps the request.
pub fn power_pin_pad(q: [[f64; 2]; 4], uv: [f64; 4], perspective: f64, size: [u32; 2]) -> u32 {
    if let Some(sides) = power_pin_partial_padding(q, uv, perspective, size) {
        return sides.into_iter().max().unwrap_or(0);
    }
    let mut need = 0.0_f64;
    let mut include = |p: [f64; 2]| {
        need = need.max(-p[0]).max(-p[1]).max(p[0] - f64::from(size[0])).max(p[1] - f64::from(size[1]));
    };
    for p in q {
        include(p);
    }
    if uv != [0.0, 0.0, 1.0, 1.0] {
        let m = Mat3::square_to_quad(q.map(|p| vec2(p[0], p[1])));
        if m.inverse().is_some() {
            let corners = [[uv[0], uv[1]], [uv[2], uv[1]], [uv[2], uv[3]], [uv[0], uv[3]]];
            let denominators = corners.map(|p| m.0[2][0] * p[0] + m.0[2][1] * p[1] + m.0[2][2]);
            if perspective > 0.0
                && (denominators.iter().any(|d| !d.is_finite())
                    || (denominators.iter().copied().fold(f64::INFINITY, f64::min) <= 0.0
                        && denominators.iter().copied().fold(f64::NEG_INFINITY, f64::max) >= 0.0))
            {
                return 4097;
            }
            for [u, v] in corners {
                if perspective > 0.0 {
                    let p = m.apply(vec2(u, v));
                    include([p.x, p.y]);
                }
                if perspective < 1.0 {
                    let bil = |axis: usize| {
                        let top = q[0][axis] + (q[1][axis] - q[0][axis]) * u;
                        let bottom = q[3][axis] + (q[2][axis] - q[3][axis]) * u;
                        top + (bottom - top) * v
                    };
                    include([bil(0), bil(1)]);
                }
            }
        }
    }
    if need > 0.0 { need.ceil().min(4096.0) as u32 + 1 } else { 0 }
}

/// Exact finite bounds for a partial inverse blend when either pair of opposite edges is
/// parallel. Other quads retain the established bounded projective fallback.
pub fn power_pin_partial_padding(q: [[f64; 2]; 4], uv: [f64; 4], perspective: f64, size: [u32; 2]) -> Option<[u32; 4]> {
    if !(0.0 < perspective && perspective < 1.0) || uv == [0.0, 0.0, 1.0, 1.0] {
        return None;
    }
    let m = Mat3::square_to_quad(q.map(|p| vec2(p[0], p[1])));
    m.inverse()?;
    // A nearly parallel quad must keep the fallback, not an approximate finite bound.
    let axis = if m.0[2][0] == 0.0 && m.0[2][1] != 0.0 {
        1
    } else if m.0[2][1] == 0.0 && m.0[2][0] != 0.0 {
        0
    } else {
        return None;
    };
    let h = m.0[2][axis];
    let k = 1.0 / (1.0 + h);
    if !k.is_finite() || k <= 0.0 {
        return None;
    }
    let (mut low, mut high) = (uv[axis] - 1e-9, uv[axis + 2] + 1e-9);
    let pole = -1.0 / h;
    // The sampling guard retains only the source's front projective sheet.
    if h > 0.0 {
        low = low.max(pole);
    } else {
        high = high.min(pole);
    }
    if low > high {
        return None;
    }
    // In bilinear coordinates b, the projective coordinate is k*b/(1+(k-1)*b).
    // On the front output sheet its partial inverse blend is strictly increasing:
    // (1-p) + p*k/(1+(k-1)*b)^2 > 0. Solve its endpoint quadratics, not a
    // forward interpolation of corners (the renderer interpolates inverse UVs).
    let inverse_blend = |value: f64| {
        let a = (1.0 - perspective) * (k - 1.0);
        let b = 1.0 - perspective + perspective * k - value * (k - 1.0);
        let disc = b * b + 4.0 * a * value;
        if !disc.is_finite() || disc < 0.0 {
            return None;
        }
        let root = disc.sqrt();
        let out = if b >= 0.0 { 2.0 * value / (b + root) } else { (-b + root) / (2.0 * a) };
        (out.is_finite() && 1.0 + (k - 1.0) * out > 0.0).then_some(out)
    };
    let mut bounds = [uv[0] - 1e-9, uv[1] - 1e-9, uv[2] + 1e-9, uv[3] + 1e-9];
    bounds[axis] = inverse_blend(low)?;
    bounds[axis + 2] = inverse_blend(high)?;
    let mut lo = [0.0_f64; 2];
    let mut hi = size.map(f64::from);
    for [u, v] in [[bounds[0], bounds[1]], [bounds[2], bounds[1]], [bounds[2], bounds[3]], [bounds[0], bounds[3]]] {
        for d in 0..2 {
            let top = q[0][d] + (q[1][d] - q[0][d]) * u;
            let bottom = q[3][d] + (q[2][d] - q[3][d]) * u;
            let p = top + (bottom - top) * v;
            if !p.is_finite() {
                return None;
            }
            lo[d] = lo[d].min(p);
            hi[d] = hi[d].max(p);
        }
    }
    // Preserve the existing extent cap and pixel guard, and let the shared helper apply
    // the directional side/area budget before either backend allocates a buffer.
    let growth = |v: f64| {
        if v > 0.0 { v.ceil().min(4096.0) + 1.0 } else { 0.0 }
    };
    let lo = lo.map(|v| -growth(-v));
    let hi = [hi[0] - f64::from(size[0]), hi[1] - f64::from(size[1])];
    let hi = [f64::from(size[0]) + growth(hi[0]), f64::from(size[1]) + growth(hi[1])];
    Some(crate::grow_sides(lo, hi, size[0], size[1]).unwrap_or([0; 4]))
}
