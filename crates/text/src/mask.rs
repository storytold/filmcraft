//! Coverage-mask operations used for text and shape appearance: strokes (outer / centre / inner)
//! from an exact Euclidean distance transform, Gaussian-like blur for shadows, offsets.

use crate::raster::Mask;

/// Where a stroke sits relative to the shape's edge (Premiere's stroke types).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StrokeKind {
    #[default]
    Outer,
    Center,
    Inner,
}

const INF: f32 = 1e20;

/// 1-D squared distance transform (Felzenszwalb & Huttenlocher) of `f` into `d`, with the index
/// each distance was measured to in `from`.
fn edt_1d(f: &[f32], d: &mut [f32], from: &mut [usize], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    if n == 0 {
        return;
    }
    let mut k = 0usize;
    v[0] = 0;
    z[0] = -INF;
    z[1] = INF;
    for q in 1..n {
        let fq = f[q] + (q * q) as f32;
        let mut s;
        loop {
            let p = v[k];
            s = (fq - (f[p] + (p * p) as f32)) / (2.0 * (q as f32 - p as f32));
            if s <= z[k] && k > 0 {
                k -= 1;
            } else {
                break;
            }
        }
        if s <= z[k] {
            // k == 0: q dominates everything so far
            v[0] = q;
            z[0] = -INF;
            z[1] = INF;
            continue;
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = INF;
    }
    k = 0;
    for q in 0..n {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let p = v[k];
        let dq = q as f32 - p as f32;
        d[q] = (dq * dq + f[p]).min(INF);
        from[q] = p;
    }
}

/// The pixel where `seed` is true that is nearest to each pixel, with the Euclidean distance (in
/// pixels, between pixel centres) to it. Without any seed the distances are huge.
fn edt(w: usize, h: usize, seed: impl Fn(usize) -> bool) -> Vec<(f32, u32)> {
    let mut g: Vec<(f32, u32)> = (0..w * h).map(|i| (if seed(i) { 0.0 } else { INF }, i as u32)).collect();
    let n = w.max(h);
    let mut f = vec![0.0f32; n];
    let mut d = vec![0.0f32; n];
    let mut from = vec![0usize; n];
    let mut v = vec![0usize; n];
    let mut z = vec![0.0f32; n + 1];
    for x in 0..w {
        for y in 0..h {
            f[y] = g[y * w + x].0;
        }
        edt_1d(&f[..h], &mut d[..h], &mut from[..h], &mut v[..h], &mut z[..h + 1]);
        for y in 0..h {
            g[y * w + x] = (d[y], (from[y] * w + x) as u32);
        }
    }
    let mut above = vec![0u32; w];
    for row in g.chunks_exact_mut(w.max(1)) {
        for (x, &(distance, nearest)) in row.iter().enumerate() {
            f[x] = distance;
            above[x] = nearest;
        }
        edt_1d(&f[..w], &mut d[..w], &mut from[..w], &mut v[..w], &mut z[..w + 1]);
        for (x, out) in row.iter_mut().enumerate() {
            *out = (d[x].sqrt(), above[from[x]]);
        }
    }
    g
}

/// Distance from each pixel centre outside the shape to its edge. Every touched pixel counts, with
/// the edge where its coverage puts it. Farther than `reach` the distance is only roughly right.
fn distance_outside(w: usize, h: usize, reach: f32, coverage: impl Fn(usize) -> f32) -> Vec<f32> {
    let distance_to_edge = |from: usize, touched: usize| {
        let (dx, dy) = ((touched % w) as f32 - (from % w) as f32, (touched / w) as f32 - (from / w) as f32);
        let ahead = |at: usize, d: f32, len: usize| at.checked_add_signed((d / dx.abs().max(dy.abs())).round() as isize).filter(|&next| next < len);
        let behind = ahead(touched % w, dx, w).zip(ahead(touched / w, dy, h)).map_or(0.0, |(x, y)| coverage(y * w + x));
        // The shape goes on behind this pixel and covers its far side, or it is a line inside it.
        let edge = if behind > 0.0 { 0.5 - coverage(touched) } else { -coverage(touched) / 2.0 };
        dx.hypot(dy) + edge
    };
    let edge = |(i, (distance, touched)): (usize, (f32, u32))| {
        let touched = touched as usize;
        let far = distance == 0.0 || distance > reach + 2.0;
        (if far { distance + 0.5 - coverage(touched) } else { distance_to_edge(i, touched) }, touched)
    };
    let mut edges: Vec<(f32, usize)> = edt(w, h, |i| coverage(i) > 0.0).into_iter().enumerate().map(edge).collect();
    compare_with_neighbours(w, h, reach, &mut edges, distance_to_edge);
    edges.into_iter().map(|(distance, _)| distance).collect()
}

/// A pixel farther away can have the nearer edge: let each pixel within `reach` try the ones its
/// neighbours measure to. `edges` holds the distance and the touched pixel it was measured to.
fn compare_with_neighbours(w: usize, h: usize, reach: f32, edges: &mut [(f32, usize)], distance_to_edge: impl Fn(usize, usize) -> f32) {
    let mut compare = |i: usize, neighbours: &[usize]| {
        for &n in neighbours {
            let ((distance, touched), (_, other)) = (edges[i], edges[n]);
            if touched == i || distance > reach + 2.0 {
                return;
            }
            let nearer = if other == touched { distance } else { distance_to_edge(i, other) };
            if nearer < distance {
                edges[i] = (nearer, other);
            }
        }
    };
    let down = (0..h).map(|y| (y, y.saturating_sub(1)));
    let up = (0..h).rev().map(|y| (y, (y + 1).min(h - 1)));
    for (row, before) in down.chain(up).map(|(y, before)| (y * w, before * w)) {
        for x in 0..w {
            let (left, right) = (x.saturating_sub(1), (x + 1).min(w - 1));
            compare(row + x, &[before + left, before + x, before + right, row + left]);
        }
        for x in (1..w).rev() {
            compare(row + x - 1, &[row + x]);
        }
    }
}

/// Stroke coverage of width `width` pixels around the shape in `m`.
pub fn stroke(m: &Mask, width: f32, kind: StrokeKind) -> Mask {
    let reach = if kind == StrokeKind::Center { width / 2.0 } else { width };
    let outside = || distance_outside(m.w, m.h, reach, |i| m.a[i]);
    let inside = || distance_outside(m.w, m.h, reach, |i| 1.0 - m.a[i]);
    let within = |d: f32| (reach + 0.5 - d).clamp(0.0, 1.0);
    let a = match kind {
        StrokeKind::Outer => outside().iter().zip(&m.a).map(|(&d, &c)| within(d).max(c)).collect(),
        StrokeKind::Inner => inside().iter().zip(&m.a).map(|(&d, &c)| within(d).min(c)).collect(),
        StrokeKind::Center => outside().iter().zip(inside()).map(|(&o, i)| within(o.max(i))).collect(),
    };
    Mask { w: m.w, h: m.h, a }
}

/// How a box-filter pass walks a mask: `lanes` independent lines of `count` samples, `stride`
/// apart within a line and `lane_stride` apart between lines.
#[derive(Clone, Copy)]
struct Lines {
    stride: usize,
    count: usize,
    lanes: usize,
    lane_stride: usize,
}

/// One running-sum box filter of radius `r` along every line of `src` into `dst`.
fn box_pass(src: &[f32], dst: &mut [f32], lines: Lines, r: usize) {
    let Lines { stride, count, lanes, lane_stride } = lines;
    let norm = 1.0 / (2 * r + 1) as f32;
    for l in 0..lanes {
        let base = l * lane_stride;
        let at = |i: isize| -> f32 { if i < 0 || i as usize >= count { 0.0 } else { src[base + i as usize * stride] } };
        let mut acc = 0.0f32;
        for i in -(r as isize)..=(r as isize) {
            acc += at(i);
        }
        for i in 0..count {
            dst[base + i * stride] = acc * norm;
            acc += at(i as isize + r as isize + 1) - at(i as isize - r as isize);
        }
    }
}

/// Blur a mask with three box passes per axis (≈ Gaussian of standard deviation `sigma`).
pub fn blur(m: &Mask, sigma: f32) -> Mask {
    if sigma < 0.3 || m.w == 0 || m.h == 0 {
        return m.clone();
    }
    // box radius for 3 passes ≈ sigma * sqrt(3)
    let r = ((sigma * sigma + 1.0).sqrt().round() as usize).max(1);
    let mut a = m.a.clone();
    let mut b = vec![0.0f32; a.len()];
    for _ in 0..3 {
        box_pass(&a, &mut b, Lines { stride: 1, count: m.w, lanes: m.h, lane_stride: m.w }, r);
        std::mem::swap(&mut a, &mut b);
        box_pass(&a, &mut b, Lines { stride: m.w, count: m.h, lanes: m.w, lane_stride: 1 }, r);
        std::mem::swap(&mut a, &mut b);
    }
    Mask { w: m.w, h: m.h, a }
}

/// Shift a mask by whole pixels (content moving out is dropped).
pub fn offset(m: &Mask, dx: i32, dy: i32) -> Mask {
    let mut o = Mask::new(m.w, m.h);
    o.add(m, dx, dy);
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::{Path, fill};

    #[test]
    fn distance_transform_is_euclidean() {
        let d = edt(9, 9, |i| i == 4 * 9 + 4);
        assert_eq!(d[4 * 9 + 4].0, 0.0);
        assert!((d[4 * 9 + 7].0 - 3.0).abs() < 1e-5);
        assert!((d[0].0 - (32.0f32).sqrt()).abs() < 1e-4);
        assert!(d.iter().all(|&(_, nearest)| nearest == 4 * 9 + 4));
        let none = edt(3, 3, |_| false);
        assert!(none.iter().all(|&(v, _)| v > 1e5));
    }

    #[test]
    fn strokes_sit_outside_centre_and_inside() {
        let m = fill(&Path::rect(10.0, 10.0, 30.0, 30.0), 40, 40, 0.0, 0.0);
        let outer = stroke(&m, 4.0, StrokeKind::Outer);
        assert!(outer.get(7, 20) > 0.99, "outer covers 3px outside");
        assert!(outer.get(4, 20) < 0.01);
        assert!(outer.get(20, 20) > 0.99, "outer includes the fill area");
        let inner = stroke(&m, 4.0, StrokeKind::Inner);
        assert!(inner.get(12, 20) > 0.99 && inner.get(7, 20) < 0.01 && inner.get(20, 20) < 0.01);
        let centre = stroke(&m, 4.0, StrokeKind::Center);
        assert!(centre.get(9, 20) > 0.99 && centre.get(11, 20) > 0.99 && centre.get(20, 20) < 0.01 && centre.get(5, 20) < 0.01);
    }

    /// Width of `kind`'s 10 px stroke across a 1 px line at `x`, everything drawn at `scale`.
    fn stroked_line_width(x: f32, scale: f32, kind: StrokeKind) -> f32 {
        let line = fill(&Path::rect(x, 10.0, x + scale, 30.0), 60, 40, 0.0, 0.0);
        let stroked = stroke(&line, 10.0 * scale, kind);
        (0..60).map(|x| stroked.get(x, 20)).sum()
    }

    #[test]
    fn a_thin_line_keeps_its_stroke_wherever_it_lies() {
        for scale in [1.0, 0.6, 0.45, 0.25] {
            for x in [30.0, 30.2, 30.5, 30.7, 30.9] {
                let outer = stroked_line_width(x, scale, StrokeKind::Outer);
                assert!((outer - 21.0 * scale).abs() < 0.05, "outer {outer} at {x}, scale {scale}");
                let centre = stroked_line_width(x, scale, StrokeKind::Center);
                assert!((centre - 11.0 * scale).abs() < 0.05, "centre {centre} at {x}, scale {scale}");
            }
        }
    }

    #[test]
    fn a_rectangle_between_pixels_keeps_its_stroke_width() {
        for x in [10.0, 10.3, 10.5, 10.8] {
            let m = fill(&Path::rect(x, x, x + 20.0, x + 20.0), 42, 42, 0.0, 0.0);
            let width = |kind| (0..42).map(|x| stroke(&m, 4.0, kind).get(x, 20)).sum::<f32>();
            let widths = [StrokeKind::Outer, StrokeKind::Inner, StrokeKind::Center].map(width);
            assert!(widths.iter().zip([28.0, 8.0, 8.0]).all(|(got, want)| (got - want).abs() < 0.01), "{widths:?} at {x}");
        }
    }

    /// The second shape's faint edge pixels are nearer to some places than the full ones of the first.
    #[test]
    fn a_second_shape_takes_nothing_from_the_stroke_of_the_first() {
        let opposite = [[5.0, 10.0, 11.0, 35.0], [29.9, 24.0, 35.0, 35.0]];
        let side_by_side = [[5.0, 20.0, 15.0, 35.0], [17.0, 19.9, 27.0, 35.0]];
        for (rects, width) in [(opposite, 9.5), (side_by_side, 10.0)] {
            let [first, second] = rects.map(|[x0, y0, x1, y1]| fill(&Path::rect(x0, y0, x1, y1), 40, 40, 0.0, 0.0));
            let both = Mask { w: 40, h: 40, a: first.a.iter().zip(&second.a).map(|(a, b)| a.max(*b)).collect() };
            for kind in [StrokeKind::Outer, StrokeKind::Center] {
                let (alone, together) = (stroke(&first, width, kind), stroke(&both, width, kind));
                let lost = (0..40 * 40).filter(|&i| both.a[i] == 0.0).map(|i| alone.a[i] - together.a[i]).fold(0.0, f32::max);
                assert!(lost < 0.01, "{kind:?} loses {lost} beside {:?}", rects[1]);
            }
        }
    }

    #[test]
    fn an_empty_mask_has_no_stroke() {
        for (w, h) in [(0, 0), (0, 5), (5, 0), (1, 1), (7, 3)] {
            assert!(stroke(&Mask::new(w, h), 4.0, StrokeKind::Outer).a.iter().all(|&a| a == 0.0));
        }
    }

    #[test]
    fn blur_keeps_mass() {
        let m = fill(&Path::rect(20.0, 20.0, 30.0, 30.0), 50, 50, 0.0, 0.0);
        let b = blur(&m, 3.0);
        let (s0, s1): (f32, f32) = (m.a.iter().sum(), b.a.iter().sum());
        assert!((s0 - s1).abs() < 0.5, "{s0} {s1}");
        assert!(b.get(18, 25) > 0.05 && b.get(25, 25) < 1.0);
        let o = offset(&m, 5, -5);
        assert!(o.get(33, 18) > 0.9);
    }
}
