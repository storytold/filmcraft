//! Planar mask motion. Fit in local coordinates so pixel offsets and frame sizes
//! don't swamp the projective terms. The homogeneous scale at the feature centroid is one.

use super::{RANSAC_ITERS, RANSAC_THRESHOLD, Rng, Vec2};
use filmcraft_project::MaskPath;

#[derive(Clone, Debug)]
pub struct Homography {
    src: Vec2,
    dst: Vec2,
    scale: f64,
    h: [f64; 8],
}

impl Homography {
    pub fn apply(&self, point: Vec2) -> Option<Vec2> {
        let [a, b, c, d, e, f, g, h] = self.h;
        let Vec2 { x, y } = (point - self.src) * self.scale.recip();
        let w = 1.0 + g * x + h * y;
        // Reject points at, beyond or very close to the horizon. A nearly singular
        // sample can otherwise throw a handle far outside the picture in one step.
        if !w.is_finite() || w < 0.1 {
            return None;
        }
        let p = self.dst + Vec2::new(a * x + b * y + c, d * x + e * y + f) * (self.scale / w);
        (p.x.is_finite() && p.y.is_finite()).then_some(p)
    }

    /// Project absolute control points as well as vertices, then restore relative tangents.
    /// This preserves straight edges exactly and approximates projected Bezier curves.
    pub fn map_path(&self, path: &MaskPath, from_scale: f64, to_scale: f64) -> Option<MaskPath> {
        if !from_scale.is_finite() || !to_scale.is_finite() || from_scale <= 0.0 || to_scale <= 0.0 {
            return None;
        }
        let map = |p| {
            let q = self.apply(p * from_scale)? * to_scale.recip();
            (q.x.is_finite() && q.y.is_finite()).then_some(q)
        };
        let mut out = path.clone();
        for v in &mut out.vertices {
            let p = map(v.p)?;
            v.t_in = map(v.p + v.t_in)? - p;
            v.t_out = map(v.p + v.t_out)? - p;
            v.p = p;
        }
        Some(out)
    }
}

// Two linear equations per feature. Fold each row into a fixed-size triangular
// system using Givens rotations, so a refit needs no matrix sized by the picture.
fn solve(src: &[Vec2], dst: &[Vec2], ids: &[usize]) -> Option<Homography> {
    if ids.len() < 4 {
        return None;
    }
    let mean = |points: &[Vec2]| ids.iter().fold(Vec2::ZERO, |sum, &i| sum + points[i]) * (ids.len() as f64).recip();
    let (origin, target) = (mean(src), mean(dst));
    let scale = ids.iter().map(|&i| (src[i] - origin).length()).sum::<f64>() / ids.len() as f64;
    if !scale.is_finite() || scale < 1e-6 {
        return None;
    }
    let mut rows = [[0.0_f64; 9]; 8];
    for &i in ids {
        let Vec2 { x, y } = (src[i] - origin) * scale.recip();
        let Vec2 { x: u, y: v } = (dst[i] - target) * scale.recip();
        for mut row in [[x, y, 1., 0., 0., 0., -u * x, -u * y, u], [0., 0., 0., x, y, 1., -v * x, -v * y, v]] {
            for (j, pivot) in rows.iter_mut().enumerate() {
                if row[j] == 0.0 {
                    continue;
                }
                let norm = pivot[j].hypot(row[j]);
                let (c, s) = (pivot[j] / norm, row[j] / norm);
                for k in j..9 {
                    (pivot[k], row[k]) = (c * pivot[k] + s * row[k], c * row[k] - s * pivot[k]);
                }
            }
        }
    }
    let mut h = [0.; 8];
    for (i, row) in rows.iter().enumerate().rev() {
        // Insufficient independent constraints (for example three collinear corners).
        if !row[i].is_finite() || row[i].abs() < 1e-7 {
            return None;
        }
        h[i] = (row[8] - (i + 1..8).map(|j| row[j] * h[j]).sum::<f64>()) / row[i];
    }
    let [a, b, c, d, e, f, g, k] = h;
    let det = a * (e - f * k) - b * (d - f * g) + c * (d * k - e * g);
    if !det.is_finite() || det <= 1e-7 {
        return None;
    }
    Some(Homography { src: origin, dst: target, scale, h })
}

pub(super) fn fit(src: &[Vec2], dst: &[Vec2]) -> Option<(Homography, usize)> {
    let n = src.len();
    if n < 4 || n != dst.len() {
        return None;
    }
    let inliers =
        |model: &Homography| -> Vec<usize> { (0..n).filter(|&i| model.apply(src[i]).is_some_and(|p| (p - dst[i]).length() < RANSAC_THRESHOLD)).collect() };
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ n as u64);
    let mut best = Vec::new();
    for _ in 0..RANSAC_ITERS {
        // Draw four distinct indices without retries, even with just four matches.
        let mut sample = [0; 4];
        for i in 0..4 {
            let mut next = rng.below(n - i);
            for &prior in &sample[..i] {
                if prior <= next {
                    next += 1;
                }
            }
            sample[i] = next;
            sample[..=i].sort_unstable();
        }
        let Some(model) = solve(src, dst, &sample) else { continue };
        let hits = inliers(&model);
        if hits.len() > best.len() {
            best = hits;
            if best.len() == n {
                break;
            }
        }
    }
    let model = solve(src, dst, &best)?;
    let count = inliers(&model).len();
    (count >= 4).then_some((model, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perspective_ignores_outliers_and_projects_handles_at_decoder_scale() {
        let source = [Vec2::ZERO, Vec2::new(80., 0.), Vec2::new(80., 80.), Vec2::new(0., 80.), Vec2::new(31., 58.), Vec2::new(54., 17.), Vec2::new(24., 24.)];
        let project = |p: Vec2| p * (1. + 0.002 * p.x).recip();
        let mut target = source.map(project);
        target[6] = Vec2::new(300., 400.);
        let (h, count) = fit(&source, &target).unwrap();
        assert_eq!(count, 6);
        let mut path = MaskPath::ellipse(Vec2::new(70., 70.), Vec2::new(40., 30.));
        let mapped = h.map_path(&path, 0.5, 0.25).unwrap();
        for (v, q) in path.vertices.iter().zip(&mapped.vertices) {
            for (before, after) in [(v.p, q.p), (v.p + v.t_in, q.p + q.t_in), (v.p + v.t_out, q.p + q.t_out)] {
                assert!((project(before * 0.5) * 4. - after).length() < 1e-6);
            }
        }
        path.vertices[0].t_out = Vec2::new(-1300., 0.);
        assert!(h.map_path(&path, 0.5, 0.25).is_none(), "reject a handle beyond the horizon");
    }
}
