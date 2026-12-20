//! Mask tracking: frame-to-frame motion of the picture inside a mask.
//!
//! The method (all textbook, implemented from the papers' equations):
//!
//! 1. **Features** — Shi–Tomasi "good features to track" (Shi & Tomasi, CVPR 1994): the smaller
//!    eigenvalue of the 2×2 gradient structure tensor summed over a 7×7 window, kept above 1 % of
//!    the strongest response inside the mask (shrunk by the window radius), with non-maximum
//!    suppression and a minimum spacing; at most [`MAX_FEATURES`].
//! 2. **Tracking** — pyramidal Lucas–Kanade (Bouguet's formulation of Lucas & Kanade 1981):
//!    a 4-level image pyramid (5-tap binomial blur + 2× decimation), a 15×15 window, Gauss–Newton
//!    iterations per level with bilinear sampling, the estimate doubled down the pyramid.
//!    Each feature is tracked forward and then backward; it is kept only when the backward track
//!    returns within 0.5 px of where it started (forward–backward error, Kalal et al. 2010).
//! 3. **Fit** — RANSAC (Fischler & Bolles 1981) over minimal samples (1 point for Position,
//!    2 for Position & Rotation and Position, Scale & Rotation) with a 1 px inlier threshold and
//!    a fixed-seed generator (deterministic), then a least-squares refit on the inliers:
//!    translation = mean displacement, similarity = the closed-form 2D Umeyama / Procrustes
//!    solution, rigid = the same with the scale normalised away.
//!
//! The result is the transform mapping frame A's pixels to frame B's; the engine applies it to
//! the mask path to write the next Mask Path keyframe.

use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::TrackMethod;
use rayon::prelude::*;

/// Most features tracked per frame.
pub const MAX_FEATURES: usize = 480;
const WIN: i32 = 7;
const LEVELS: usize = 4;
const FB_MAX: f32 = 0.5;
const RANSAC_THRESHOLD: f64 = 1.0;
const RANSAC_ITERS: usize = 300;

/// Profiling of the stabilizer analysis, on with `FILMCRAFT_STAB_PROFILE=1`: thread-wall time
/// summed over calls per stage, in nanoseconds, and call counters. Print with [`prof::report`].
pub mod prof {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var("FILMCRAFT_STAB_PROFILE").is_ok_and(|v| v == "1"))
    }
    pub static DECODE_NS: AtomicU64 = AtomicU64::new(0);
    pub static GRAY_NS: AtomicU64 = AtomicU64::new(0);
    pub static PREFILTER_NS: AtomicU64 = AtomicU64::new(0);
    pub static PYRAMID_NS: AtomicU64 = AtomicU64::new(0);
    pub static FEATURES_NS: AtomicU64 = AtomicU64::new(0);
    pub static LK_NS: AtomicU64 = AtomicU64::new(0);
    pub static FIT_NS: AtomicU64 = AtomicU64::new(0);
    pub static REFINE_NS: AtomicU64 = AtomicU64::new(0);
    pub static FRAMES: AtomicU64 = AtomicU64::new(0);
    pub static PAIRS: AtomicU64 = AtomicU64::new(0);
    pub static FEATURES_FOUND: AtomicU64 = AtomicU64::new(0);
    pub static TRACKED: AtomicU64 = AtomicU64::new(0);
    /// analysis frame size, `w << 32 | h`
    pub static GRID: AtomicU64 = AtomicU64::new(0);

    /// Starts a stage timer only when profiling is on: `web_time::Instant` works on wasm too,
    /// and a disabled profile constructs no clock reads at all.
    pub fn start() -> Option<web_time::Instant> {
        on().then(web_time::Instant::now)
    }
    pub fn add(c: &AtomicU64, t: Option<web_time::Instant>) {
        if let Some(t) = t {
            c.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
        }
    }
    pub fn report() {
        if !on() {
            return;
        }
        let ms = |c: &AtomicU64| c.load(Relaxed) as f64 / 1e6;
        let frames = FRAMES.load(Relaxed).max(1) as f64;
        let pairs = PAIRS.load(Relaxed).max(1) as f64;
        let g = GRID.load(Relaxed);
        let stages = [
            ("decode+scale", ms(&DECODE_NS), frames),
            ("gray", ms(&GRAY_NS), frames),
            ("prefilter", ms(&PREFILTER_NS), frames),
            ("pyramid", ms(&PYRAMID_NS), frames),
            ("features", ms(&FEATURES_NS), pairs),
            ("lk", ms(&LK_NS), pairs),
            ("fit", ms(&FIT_NS), pairs),
            ("refine", ms(&REFINE_NS), pairs),
        ];
        let total: f64 = stages.iter().map(|s| s.1).sum();
        eprintln!(
            "[stab-prof] grid {}x{} frames {} pairs {} features avg {:.0} tracked avg {:.0}",
            (g >> 32) as u32,
            g as u32,
            FRAMES.load(Relaxed),
            PAIRS.load(Relaxed),
            FEATURES_FOUND.load(Relaxed) as f64 / pairs,
            TRACKED.load(Relaxed) as f64 / pairs
        );
        for (name, v, n) in stages {
            eprintln!("[stab-prof] {:>13}: {:9.1} ms total  {:7.1} ms/unit  {:5.1}%", name, v, v / n, 100.0 * v / total.max(1e-9));
        }
        eprintln!("[stab-prof] summed stage time {:.1} s", total / 1000.0);
    }
}

/// A single-channel f32 image (0..1, display-referred luma).
#[derive(Clone, Debug, PartialEq)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub px: Vec<f32>,
}

impl Gray {
    pub fn new(w: usize, h: usize, px: Vec<f32>) -> Self {
        assert_eq!(px.len(), w * h);
        Self { w, h, px }
    }
    /// Luma of 8-bit RGBA (Rec. 709 weights on the encoded values).
    pub fn from_rgba8(w: usize, h: usize, rgba: &[u8]) -> Self {
        let px = rgba.as_chunks::<4>().0.iter().map(|p| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 255.0).collect();
        Self { w, h, px }
    }
    #[inline]
    fn at(&self, x: i32, y: i32) -> f32 {
        let x = x.clamp(0, self.w as i32 - 1) as usize;
        let y = y.clamp(0, self.h as i32 - 1) as usize;
        self.px[y * self.w + x]
    }
    /// Bilinear sample at continuous coordinates (pixel centres at integers), clamped.
    #[inline]
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i32, y0 as i32);
        let a = self.at(x0, y0);
        let b = self.at(x0 + 1, y0);
        let c = self.at(x0, y0 + 1);
        let d = self.at(x0 + 1, y0 + 1);
        let top = a + (b - a) * fx;
        let bot = c + (d - c) * fx;
        top + (bot - top) * fy
    }
    /// 5-tap binomial blur then 2× decimation.
    pub(crate) fn down(&self) -> Gray {
        let k = [1.0, 4.0, 6.0, 4.0, 1.0].map(|v: f32| v / 16.0);
        let (w, h) = (self.w, self.h);
        let mut tmp = vec![0.0f32; w * h];
        tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for (x, o) in row.iter_mut().enumerate() {
                *o = (0..5).map(|i| k[i] * self.at(x as i32 + i as i32 - 2, y as i32)).sum();
            }
        });
        let t = Gray { w, h, px: tmp };
        let (nw, nh) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
        let mut px = vec![0.0f32; nw * nh];
        px.par_chunks_mut(nw).enumerate().for_each(|(y, row)| {
            for (x, o) in row.iter_mut().enumerate() {
                *o = (0..5).map(|i| k[i] * t.at(2 * x as i32, 2 * y as i32 + i as i32 - 2)).sum();
            }
        });
        Gray { w: nw, h: nh, px }
    }
    fn pyramid(&self) -> Vec<Gray> {
        let mut v = vec![self.clone()];
        while v.len() < LEVELS && v.last().is_some_and(|g| g.w >= 32 && g.h >= 32) {
            let Some(n) = v.last().map(Gray::down) else { break };
            v.push(n);
        }
        v
    }
    /// Central-difference gradient.
    #[inline]
    fn grad(&self, x: i32, y: i32) -> (f32, f32) {
        ((self.at(x + 1, y) - self.at(x - 1, y)) * 0.5, (self.at(x, y + 1) - self.at(x, y - 1)) * 0.5)
    }
}

fn point_in(poly: &[Vec2], x: f64, y: f64) -> bool {
    let n = poly.len();
    let mut w = 0;
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + 1) % n]);
        if (a.y <= y) != (b.y <= y) && a.x + (b.x - a.x) * (y - a.y) / (b.y - a.y) < x {
            w += if b.y > a.y { 1 } else { -1 };
        }
    }
    w != 0
}

fn dist_to_poly(poly: &[Vec2], p: Vec2) -> f64 {
    let n = poly.len();
    (0..n)
        .map(|i| {
            let (a, b) = (poly[i], poly[(i + 1) % n]);
            let d = b - a;
            let l2 = d.x * d.x + d.y * d.y;
            let t = if l2 > 0.0 { (((p - a).x * d.x + (p - a).y * d.y) / l2).clamp(0.0, 1.0) } else { 0.0 };
            (p - (a + d * t)).length()
        })
        .fold(f64::INFINITY, f64::min)
}

/// Shi–Tomasi corners inside `region` (a polygon in `g`'s pixels), strongest first.
pub fn features(g: &Gray, region: &[Vec2], max: usize, min_dist: f32) -> Vec<[f32; 2]> {
    if region.len() < 3 {
        return Vec::new();
    }
    let lo = region.iter().fold(Vec2::new(f64::INFINITY, f64::INFINITY), |a, p| Vec2::new(a.x.min(p.x), a.y.min(p.y)));
    let hi = region.iter().fold(Vec2::new(f64::NEG_INFINITY, f64::NEG_INFINITY), |a, p| Vec2::new(a.x.max(p.x), a.y.max(p.y)));
    let margin = WIN + 2;
    let x0 = (lo.x.floor() as i32).max(margin);
    let y0 = (lo.y.floor() as i32).max(margin);
    let x1 = (hi.x.ceil() as i32).min(g.w as i32 - 1 - margin);
    let y1 = (hi.y.ceil() as i32).min(g.h as i32 - 1 - margin);
    if x1 <= x0 || y1 <= y0 {
        return Vec::new();
    }
    let (bw, bh) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize);
    // structure tensor response (min eigenvalue) over a 7×7 window, at pixels inside the region
    let r = 3;
    let resp: Vec<f32> = (0..bw * bh)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (x0 + (i % bw) as i32, y0 + (i / bw) as i32);
            let p = Vec2::new(x as f64, y as f64);
            if !point_in(region, p.x, p.y) || dist_to_poly(region, p) < r as f64 {
                return 0.0;
            }
            let (mut a, mut b, mut c) = (0.0f32, 0.0f32, 0.0f32);
            for dy in -r..=r {
                for dx in -r..=r {
                    let (gx, gy) = g.grad(x + dx, y + dy);
                    a += gx * gx;
                    b += gx * gy;
                    c += gy * gy;
                }
            }
            let tr = (a + c) * 0.5;
            tr - ((a - c) * (a - c) * 0.25 + b * b).sqrt()
        })
        .collect();
    let best = resp.iter().copied().fold(0.0f32, f32::max);
    if best <= 1e-9 {
        return Vec::new();
    }
    let thr = best * 0.01;
    // 3×3 non-maximum suppression
    let mut cand: Vec<(f32, i32, i32)> = Vec::new();
    for yy in 1..bh.saturating_sub(1) {
        for xx in 1..bw.saturating_sub(1) {
            let v = resp[yy * bw + xx];
            if v < thr {
                continue;
            }
            let mut is_max = true;
            'n: for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if (dx != 0 || dy != 0) && resp[(yy as i32 + dy) as usize * bw + (xx as i32 + dx) as usize] > v {
                        is_max = false;
                        break 'n;
                    }
                }
            }
            if is_max {
                cand.push((v, x0 + xx as i32, y0 + yy as i32));
            }
        }
    }
    pick_features(cand, max, min_dist)
}

/// From candidates `(response, x, y)` (already past the threshold and the 3×3 non-maximum
/// suppression, in any order): strongest first, ties by position, greedily keeping at least
/// `min_dist` apart, at most `max` points. Shared by the CPU features and the GPU backend, which
/// only computes the response and the suppression.
pub fn pick_features(mut cand: Vec<(f32, i32, i32)>, max: usize, min_dist: f32) -> Vec<[f32; 2]> {
    cand.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut out: Vec<[f32; 2]> = Vec::new();
    let md2 = min_dist * min_dist;
    for (_, x, y) in cand {
        let p = [x as f32, y as f32];
        if out.iter().all(|q| (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) >= md2) {
            out.push(p);
            if out.len() >= max {
                break;
            }
        }
    }
    out
}

/// Pyramidal Lucas–Kanade: where `p` in `a` moved to in `b` (pyramids from [`Gray::pyramid`]).
fn lk(pa: &[Gray], pb: &[Gray], p: [f32; 2]) -> Option<[f32; 2]> {
    let levels = pa.len().min(pb.len());
    let mut d = [0.0f32; 2];
    for lvl in (0..levels).rev() {
        let s = (1u32 << lvl) as f32;
        let (a, b) = (&pa[lvl], &pb[lvl]);
        let (px, py) = (p[0] / s, p[1] / s);
        // spatial gradient matrix and template over the window (bilinear at sub-pixel p)
        let n = (2 * WIN + 1) as usize;
        let mut tpl = Vec::with_capacity(n * n);
        let mut grads = Vec::with_capacity(n * n);
        let (mut gxx, mut gxy, mut gyy) = (0.0f32, 0.0f32, 0.0f32);
        for wy in -WIN..=WIN {
            for wx in -WIN..=WIN {
                let (x, y) = (px + wx as f32, py + wy as f32);
                let ix = (a.sample(x + 1.0, y) - a.sample(x - 1.0, y)) * 0.5;
                let iy = (a.sample(x, y + 1.0) - a.sample(x, y - 1.0)) * 0.5;
                gxx += ix * ix;
                gxy += ix * iy;
                gyy += iy * iy;
                tpl.push(a.sample(x, y));
                grads.push((ix, iy));
            }
        }
        let det = gxx * gyy - gxy * gxy;
        if det < 1e-7 {
            return None;
        }
        let mut v = [0.0f32; 2];
        for _ in 0..30 {
            let (mut bx, mut by) = (0.0f32, 0.0f32);
            let mut k = 0;
            for wy in -WIN..=WIN {
                for wx in -WIN..=WIN {
                    let (x, y) = (px + wx as f32 + d[0] + v[0], py + wy as f32 + d[1] + v[1]);
                    let diff = tpl[k] - b.sample(x, y);
                    let (ix, iy) = grads[k];
                    bx += diff * ix;
                    by += diff * iy;
                    k += 1;
                }
            }
            let ex = (gyy * bx - gxy * by) / det;
            let ey = (gxx * by - gxy * bx) / det;
            v[0] += ex;
            v[1] += ey;
            if ex * ex + ey * ey < 1e-6 {
                break;
            }
        }
        d = [d[0] + v[0], d[1] + v[1]];
        if lvl > 0 {
            d = [d[0] * 2.0, d[1] * 2.0];
        }
    }
    let q = [p[0] + d[0], p[1] + d[1]];
    let (w, h) = (pa[0].w as f32, pa[0].h as f32);
    (q[0].is_finite() && q[1].is_finite() && q[0] >= 0.0 && q[1] >= 0.0 && q[0] < w && q[1] < h).then_some(q)
}

/// Weighted least-squares fit of `method` mapping `src` → `dst` (2D weighted Procrustes:
/// `[a −b; b a]` minimising Σ wᵢ |R sᵢ + t − dᵢ|²).
fn fit_ls_w(method: TrackMethod, src: &[Vec2], dst: &[Vec2], w: &[f64]) -> Option<Affine> {
    let n = src.len();
    if n == 0 || w.len() != n || (method != TrackMethod::Position && n < 2) {
        return None;
    }
    let sw: f64 = w.iter().sum();
    if sw < 1e-12 {
        return None;
    }
    let inv = 1.0 / sw;
    let cs = src.iter().zip(w).fold(Vec2::ZERO, |a, (p, wi)| a + *p * *wi) * inv;
    let cd = dst.iter().zip(w).fold(Vec2::ZERO, |a, (p, wi)| a + *p * *wi) * inv;
    if method == TrackMethod::Position {
        let t = cd - cs;
        return Some(Affine::translate(t.x, t.y));
    }
    let (mut sa, mut sb, mut ss) = (0.0, 0.0, 0.0);
    for ((s, d), wi) in src.iter().zip(dst).zip(w) {
        let (x, y) = (s.x - cs.x, s.y - cs.y);
        let (u, v) = (d.x - cd.x, d.y - cd.y);
        sa += wi * (x * u + y * v);
        sb += wi * (x * v - y * u);
        ss += wi * (x * x + y * y);
    }
    if ss < 1e-12 {
        return None;
    }
    let (mut a, mut b) = (sa / ss, sb / ss);
    if method == TrackMethod::PositionRotation {
        let l = (a * a + b * b).sqrt();
        if l < 1e-12 {
            return None;
        }
        a /= l;
        b /= l;
    }
    let lin = Affine { a, b, c: -b, d: a, e: 0.0, f: 0.0 };
    let t = cd - lin.apply(cs);
    Some(Affine { e: t.x, f: t.y, ..lin })
}

/// Least-squares fit of `method` mapping `src` → `dst`.
pub fn fit_ls(method: TrackMethod, src: &[Vec2], dst: &[Vec2]) -> Option<Affine> {
    let w = vec![1.0f64; src.len()];
    fit_ls_w(method, src, dst, &w)
}

/// Deterministic xorshift for RANSAC sampling.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// RANSAC + least-squares refit. Returns (transform, inlier count).
pub fn fit_robust(method: TrackMethod, src: &[Vec2], dst: &[Vec2]) -> Option<(Affine, usize)> {
    let n = src.len();
    let k = if method == TrackMethod::Position { 1 } else { 2 };
    if n < k {
        return None;
    }
    let inliers_of = |m: &Affine| -> Vec<usize> { (0..n).filter(|&i| (m.apply(src[i]) - dst[i]).length() < RANSAC_THRESHOLD).collect() };
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ n as u64);
    let mut best: Vec<usize> = Vec::new();
    for _ in 0..RANSAC_ITERS {
        let i = rng.below(n);
        let mut idx = vec![i];
        if k == 2 {
            let mut j = rng.below(n);
            let mut guard = 0;
            while (j == i || (src[j] - src[i]).length() < 4.0) && guard < 16 {
                j = rng.below(n);
                guard += 1;
            }
            if j == i {
                continue;
            }
            idx.push(j);
        }
        let (s, d): (Vec<Vec2>, Vec<Vec2>) = idx.iter().map(|&q| (src[q], dst[q])).unzip();
        let Some(m) = fit_ls(method, &s, &d) else { continue };
        let inl = inliers_of(&m);
        if inl.len() > best.len() {
            best = inl;
            if best.len() == n {
                break;
            }
        }
    }
    if best.len() < k {
        return None;
    }
    // refit on inliers, then once more on the refit's inliers
    for _ in 0..2 {
        let (s, d): (Vec<Vec2>, Vec<Vec2>) = best.iter().map(|&q| (src[q], dst[q])).unzip();
        let m = fit_ls(method, &s, &d)?;
        let inl = inliers_of(&m);
        if inl.len() < best.len() {
            break;
        }
        best = inl;
    }
    let (s, d): (Vec<Vec2>, Vec<Vec2>) = best.iter().map(|&q| (src[q], dst[q])).unzip();
    let mut model = fit_ls(method, &s, &d)?;
    // Robust refinement over every tracked match. RANSAC draws a finite random sample, so on
    // borderline frames two runs can land on different near-equal consensus sets (measured:
    // steps differing by 0.2–0.5 px at analysis resolution, i.e. 1–2 px at 6K). A deterministic
    // iteratively reweighted fit with Cauchy weights settles on one smooth solution.
    const C: f64 = 0.6; // px: residuals beyond this lose weight as 1 / (1 + (r/C)²)
    let mut w = vec![1.0f64; n];
    for _ in 0..15 {
        for (i, wi) in w.iter_mut().enumerate() {
            let r = (model.apply(src[i]) - dst[i]).length();
            let u = r / C;
            *wi = 1.0 / (1.0 + u * u);
        }
        let next = fit_ls_w(method, src, dst, &w)?;
        let d = ((next.a - model.a).powi(2) + (next.b - model.b).powi(2) + (next.e - model.e).powi(2) + (next.f - model.f).powi(2)).sqrt();
        model = next;
        if d < 1e-9 {
            break;
        }
    }
    // Final plain least-squares refit on the support of that solution: every match within the
    // consensus radius, so exact data is recovered exactly and gross outliers keep zero say.
    let support: Vec<usize> = (0..n).filter(|&i| (model.apply(src[i]) - dst[i]).length() < RANSAC_THRESHOLD).collect();
    if support.len() >= k {
        let (s, d): (Vec<Vec2>, Vec<Vec2>) = support.iter().map(|&q| (src[q], dst[q])).unzip();
        if let Some(m) = fit_ls(method, &s, &d) {
            model = m;
        }
    }
    let inliers = inliers_of(&model).len();
    Some((model, inliers))
}

/// Grid points of the step refinement: `step` px apart (4 px on a frame larger than 400 000 px,
/// 2 px on a smaller one), inside `region` and more than 4 px from its boundary — the border the
/// photometric fit cannot sample across. Shared by the CPU refinement and the GPU backend so both
/// fit the same points.
pub fn refine_points(w: usize, h: usize, region: &[Vec2]) -> Vec<[f32; 2]> {
    if w < 32 || h < 32 || region.len() < 3 {
        return Vec::new();
    }
    let step = if w * h > 400_000 { 4i32 } else { 2i32 };
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for v in region {
        x0 = x0.min(v.x);
        y0 = y0.min(v.y);
        x1 = x1.max(v.x);
        y1 = y1.max(v.y);
    }
    let (x0, y0) = ((x0.floor() as i32).max(0), (y0.floor() as i32).max(0));
    let (x1, y1) = ((x1.ceil() as i32).min(w as i32 - 1), (y1.ceil() as i32).min(h as i32 - 1));
    let mut pts = Vec::new();
    let mut y = y0;
    while y <= y1 {
        let mut x = x0;
        while x <= x1 {
            let pt = Vec2::new(x as f64, y as f64);
            if point_in(region, pt.x, pt.y) && dist_to_poly(region, pt) > 4.0 && x >= 2 && y >= 2 && x <= w as i32 - 3 && y <= h as i32 - 3 {
                pts.push([x as f32, y as f32]);
            }
            x += step;
        }
        y += step;
    }
    pts
}

/// Dense photometric (ECC-like) refinement of a similarity step: Gauss–Newton over (tx, ty, θ,
/// ln scale) on the grid points [`refine_points`] gives, with Cauchy weights on the luma residual
/// and guards on how far the fit may move from `init`. The CPU reference of the GPU backend.
pub fn refine_similarity(a: &Gray, b: &Gray, region: &[Vec2], init: Affine) -> Option<Affine> {
    if a.w != b.w || a.h != b.h || a.w < 32 || a.h < 32 || region.len() < 3 {
        return None;
    }
    let (w, h) = (a.w as f64, a.h as f64);
    let (cx, cy) = (w / 2.0, h / 2.0);
    let s0 = (init.a * init.a + init.b * init.b).sqrt();
    if !(s0.is_finite() && s0 > 1e-6) {
        return None;
    }
    let th0 = init.b.atan2(init.a);
    let phi0 = s0.ln();
    let c0 = init.apply(Vec2::new(cx, cy));
    let (ax, ay) = (c0.x - cx, c0.y - cy);
    let mut p = [ax, ay, th0, phi0];
    let pts = refine_points(a.w, a.h, region);
    let (mut av, mut gx, mut gy) = (Vec::with_capacity(pts.len()), Vec::with_capacity(pts.len()), Vec::with_capacity(pts.len()));
    for q in pts {
        av.push(a.sample(q[0], q[1]));
        gx.push(q[0] as f64);
        gy.push(q[1] as f64);
    }
    if av.len() < 100 {
        return None;
    }
    for _ in 0..12 {
        let s = p[3].exp();
        let (sn, cs) = p[2].sin_cos();
        let (ra, rb) = (s * cs, s * sn);
        let mut hm = [[0.0f64; 4]; 4];
        let mut gv = [0.0f64; 4];
        let mut used = 0usize;
        for i in 0..av.len() {
            let (ux, uy) = (gx[i] - cx, gy[i] - cy);
            let vx = ra * ux - rb * uy;
            let vy = rb * ux + ra * uy;
            let qx = cx + vx + p[0];
            let qy = cy + vy + p[1];
            if qx < 2.0 || qy < 2.0 || qx > w - 3.0 || qy > h - 3.0 {
                continue;
            }
            let r = b.sample(qx as f32, qy as f32) - av[i];
            let bx = 0.5 * (b.sample((qx + 1.0) as f32, qy as f32) - b.sample((qx - 1.0) as f32, qy as f32));
            let by = 0.5 * (b.sample(qx as f32, (qy + 1.0) as f32) - b.sample(qx as f32, (qy - 1.0) as f32));
            let (bxf, byf) = (bx as f64, by as f64);
            let j = [bxf, byf, -bxf * vy + byf * vx, bxf * vx + byf * vy];
            let u = r as f64 / 0.06;
            let wt = 1.0 / (1.0 + u * u);
            for r0 in 0..4 {
                gv[r0] += wt * j[r0] * r as f64;
                for c0 in 0..4 {
                    hm[r0][c0] += wt * j[r0] * j[c0];
                }
            }
            used += 1;
        }
        if used < 100 {
            return None;
        }
        let d = solve4(hm, [-gv[0], -gv[1], -gv[2], -gv[3]])?;
        p[0] += d[0];
        p[1] += d[1];
        p[2] += d[2];
        p[3] += d[3];
        if !p.iter().all(|v| v.is_finite()) || (p[2] - th0).abs() > 0.03 || (p[3] - phi0).abs() > 0.02 || (p[0] - ax).hypot(p[1] - ay) > 6.0 {
            return None;
        }
        if d[0].abs() + d[1].abs() < 1e-4 && d[2].abs() < 1e-6 && d[3].abs() < 1e-6 {
            break;
        }
    }
    let s = p[3].exp();
    let (sn, cs) = p[2].sin_cos();
    let (a_, b_) = (s * cs, s * sn);
    // Recount the samples the final transform keeps inside the frame: an update that pushed the
    // support below the minimum is refused like one that started there.
    let mut used = 0usize;
    for i in 0..av.len() {
        let (ux, uy) = (gx[i] - cx, gy[i] - cy);
        let qx = cx + a_ * ux - b_ * uy + p[0];
        let qy = cy + b_ * ux + a_ * uy + p[1];
        if (2.0..=w - 3.0).contains(&qx) && (2.0..=h - 3.0).contains(&qy) {
            used += 1;
        }
    }
    if used < 100 {
        return None;
    }
    let e = cx + p[0] - (a_ * cx - b_ * cy);
    let f = cy + p[1] - (b_ * cx + a_ * cy);
    Some(Affine { a: a_, b: b_, c: -b_, d: a_, e, f })
}

pub fn solve4(mut a: [[f64; 4]; 4], mut b: [f64; 4]) -> Option<[f64; 4]> {
    for c in 0..4 {
        let mut piv = c;
        for r in c + 1..4 {
            if a[r][c].abs() > a[piv][c].abs() {
                piv = r;
            }
        }
        if a[piv][c].abs() < 1e-14 {
            return None;
        }
        a.swap(c, piv);
        b.swap(c, piv);
        for r in c + 1..4 {
            let f = a[r][c] / a[c][c];
            for k in c..4 {
                a[r][k] -= f * a[c][k];
            }
            b[r] -= f * b[c];
        }
    }
    let mut x = [0.0; 4];
    for r in (0..4).rev() {
        let mut s = b[r];
        for k in r + 1..4 {
            s -= a[r][k] * x[k];
        }
        x[r] = s / a[r][r];
    }
    x.into_iter().all(|v| v.is_finite()).then_some(x)
}

/// One tracking step's result.
#[derive(Clone, Debug)]
pub struct Step {
    /// Maps frame A pixels to frame B pixels.
    pub transform: Affine,
    pub features: usize,
    pub tracked: usize,
    pub inliers: usize,
}

/// A frame prepared for tracking (its pyramid), or a frame that lives on the GPU in a resident
/// slot (`gpu` set, no CPU copy — the analysis path of D2, §11.4 of the plan).
#[derive(Clone)]
pub struct Prepared {
    levels: Vec<Gray>,
    gpu: Option<u64>,
    dims: (usize, usize),
}

impl Prepared {
    pub fn new(g: Gray) -> Self {
        let dims = (g.w, g.h);
        Self { levels: g.pyramid(), gpu: None, dims }
    }
    /// The frame without its pyramid: the GPU block LK (`StabGpu::lk_block`) builds the levels
    /// from this base level itself, so the analysis does not pay the CPU pyramid (30 ms a frame
    /// on the 6K clip, §7.17 of the plan). The base level is all the refinement and the features
    /// read; the CPU LK path builds the pyramid when it is reached (`full`).
    pub fn flat(g: Gray) -> Self {
        let dims = (g.w, g.h);
        Self { levels: vec![g], gpu: None, dims }
    }
    /// A frame that lives in a resident GPU slot (prefiltered there by `StabGpu::resident_frame`):
    /// no CPU copy; the block stages read the slot, and the CPU fallbacks download the gray
    /// through `StabGpu::resident_gray` when they are reached.
    pub fn resident(id: u64, w: usize, h: usize) -> Self {
        Self { levels: Vec::new(), gpu: Some(id), dims: (w, h) }
    }
    /// The frame size, with or without a CPU copy.
    pub fn size(&self) -> (usize, usize) {
        self.dims
    }
    /// The frame as the GPU block stages take it: the resident slot, or the gray to upload.
    pub fn frame(&self) -> crate::stab_gpu::BlockFrame<'_> {
        match self.gpu {
            Some(id) => crate::stab_gpu::BlockFrame::Resident(id),
            None => crate::stab_gpu::BlockFrame::Gray(&self.levels[0]),
        }
    }
    pub fn base(&self) -> Option<&Gray> {
        self.levels.first()
    }
    /// The pyramid levels, level 0 first.
    pub fn levels(&self) -> &[Gray] {
        &self.levels
    }
}

/// The base gray of a frame: its own, or read back from its resident GPU slot. `None` when the
/// frame is resident and there is no backend to read it (cannot happen in a run that made it
/// resident; a safety for tests).
fn base_gray(p: &Prepared) -> Option<std::borrow::Cow<'_, Gray>> {
    if !p.levels.is_empty() {
        return Some(std::borrow::Cow::Borrowed(&p.levels[0]));
    }
    let id = p.gpu?;
    let f = crate::stab_gpu::get().and_then(|g| g.resident_gray)?;
    f(id).map(std::borrow::Cow::Owned)
}

/// `p` with its pyramid for the CPU LK (both frames' levels are needed): a flat or resident
/// frame gets them here (levels 1.. built as `Prepared::new` does).
fn full(p: &Prepared) -> Option<std::borrow::Cow<'_, Prepared>> {
    if p.levels.len() > 1 { Some(std::borrow::Cow::Borrowed(p)) } else { Some(std::borrow::Cow::Owned(Prepared::new(base_gray(p)?.into_owned()))) }
}

/// The forward–backward LK matches of `feats` from `a` to `b` — the CPU reference of the GPU LK
/// (`stab_gpu::StabGpu::lk_pairs`): each feature tracked forward, then back, kept when the
/// backward track lands within [`FB_MAX`] of where it started.
pub fn track_pairs_cpu(a: &Prepared, b: &Prepared, feats: &[[f32; 2]]) -> Vec<(Vec2, Vec2)> {
    // Flat and resident frames have no CPU pyramid (a resident one has no levels at all): build
    // it here (the resident base is read back through the backend) instead of indexing an empty
    // level slice; an unreadable resident frame yields no matches.
    let (Some(fa), Some(fb)) = (full(a), full(b)) else { return Vec::new() };
    let (a, b) = (&*fa, &*fb);
    feats
        .par_iter()
        .filter_map(|&p| {
            let q = lk(&a.levels, &b.levels, p)?;
            let back = lk(&b.levels, &a.levels, q)?;
            let fb = ((back[0] - p[0]).powi(2) + (back[1] - p[1]).powi(2)).sqrt();
            (fb < FB_MAX).then(|| (Vec2::new(p[0] as f64, p[1] as f64), Vec2::new(q[0] as f64, q[1] as f64)))
        })
        .collect()
}

/// Track the picture inside `region` (polygon in frame pixels) from `a` to `b`.
pub fn track_step(a: &Prepared, b: &Prepared, region: &[Vec2], method: TrackMethod) -> Option<Step> {
    let ga = base_gray(a)?;
    let t = prof::start();
    let feats = crate::stab_gpu::get()
        .and_then(|g| g.features.and_then(|f| f(&ga, region, MAX_FEATURES, 5.0)))
        .unwrap_or_else(|| features(&ga, region, MAX_FEATURES, 5.0));
    if prof::on() {
        prof::add(&prof::FEATURES_NS, t);
        prof::PAIRS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        prof::FEATURES_FOUND.fetch_add(feats.len() as u64, std::sync::atomic::Ordering::Relaxed);
    }
    if feats.len() < 3 {
        return None;
    }
    let t = prof::start();
    let pairs: Vec<(Vec2, Vec2)> = match crate::stab_gpu::get().and_then(|g| g.lk_pairs.and_then(|f| f(a, b, &feats))) {
        Some(v) => v,
        None => {
            let (fa, fb) = (full(a)?, full(b)?);
            track_pairs_cpu(&fa, &fb, &feats)
        }
    };
    prof::add(&prof::LK_NS, t);
    let (src, dst): (Vec<Vec2>, Vec<Vec2>) = pairs.into_iter().unzip();
    if prof::on() {
        prof::TRACKED.fetch_add(src.len() as u64, std::sync::atomic::Ordering::Relaxed);
    }
    let t = prof::start();
    let (transform, inliers) = fit_robust(method, &src, &dst)?;
    prof::add(&prof::FIT_NS, t);
    if inliers < 3 {
        return None;
    }
    // Dense photometric refinement (Gauss-Newton similarity over the whole frame) for the
    // stabilizer's Position/Scale/Rotation steps: it cuts the frame-to-frame noise of the
    // tracked angle and shift, which the sparse LK fit leaves at about half a pixel at 6K.
    let transform = if method == TrackMethod::PositionScaleRotation {
        let t = prof::start();
        // The GPU backend refines the same grid points with the same Gauss–Newton; the CPU code is
        // the reference and the fallback (no backend, no adapter, or a fit it refuses).
        let gb = base_gray(b)?;
        let gpu = crate::stab_gpu::get().and_then(|g| (g.refine_similarity?)(&ga, &gb, region, transform));
        let r = gpu.unwrap_or_else(|| refine_similarity(&ga, &gb, region, transform).unwrap_or(transform));
        prof::add(&prof::REFINE_NS, t);
        r
    } else {
        transform
    };
    Some(Step { transform, features: feats.len(), tracked: src.len(), inliers })
}

/// Whether a frame's pixels are still reachable (its own CPU copy, or a resident slot the backend
/// can read back). A resident frame whose backend latched `FAILED` is unavailable: the analysis
/// must not turn that into identity transforms and publish a path from untracked pairs.
pub fn frame_available(p: &Prepared) -> bool {
    if !p.levels.is_empty() {
        return true;
    }
    match p.gpu {
        Some(id) => match crate::stab_gpu::get().and_then(|g| g.resident_live) {
            Some(live) => live(id),
            None => base_gray(p).is_some(),
        },
        None => false,
    }
}

/// Whether every frame a block needs is readable (CPU copy or live resident slot).
fn block_inputs_available(pairs: &[(&Prepared, &Prepared)]) -> bool {
    pairs.iter().all(|(a, b)| frame_available(a) && frame_available(b))
}

/// Track a block of consecutive pairs at once (`pairs[i]` is the step from frame i to frame i+1
/// of the block): the GPU backend takes the whole block in one call — its LK runs one submission
/// over all pairs, the pyramids of the block's distinct frames built on the GPU from their base
/// levels (`StabGpu::lk_block`) — with the features, the fit and the refinement per pair as in
/// `track_step`. Without a backend the pairs go through `track_step` in parallel. Returns `None`
/// when a frame needed by the block cannot be read (its resident slot and no backend): the
/// analysis must fail and be retried on the CPU, not treat the pairs as identity. One affine per
/// pair, the identity where a readable pair could not be tracked.
pub fn track_block(pairs: &[(&Prepared, &Prepared)], region: &[Vec2], method: TrackMethod) -> Option<Vec<Affine>> {
    if pairs.is_empty() {
        return Some(Vec::new());
    }
    if !block_inputs_available(pairs) {
        return None;
    }
    if crate::stab_gpu::get().and_then(|g| g.lk_block).is_some()
        && let Some(v) = track_block_gpu(pairs, region, method)
    {
        return Some(v);
    }
    // the backend may have latched FAILED while the block was running: the check above was
    // before the GPU stages, so re-check before the per-pair fallback turns unreadable into identity
    if !block_inputs_available(pairs) {
        return None;
    }
    let out: Vec<Affine> = pairs.par_iter().map(|(a, b)| track_step(a, b, region, method).map(|s| s.transform).unwrap_or(Affine::IDENTITY)).collect();
    // the fallback itself can lose the backend (FAILED) halfway through: re-check before publishing
    if !block_inputs_available(pairs) {
        return None;
    }
    Some(out)
}

/// The block path of [`track_block`]: features of every pair from the block's frames, one
/// batched LK over the distinct frames of the block, the fit per pair, then one batched
/// refinement of the pairs. The stages share one block token, so the frames go up to the GPU once
/// (the first stage uploads them); the frames only carry their base level (`Prepared::flat`) —
/// the pyramids are built on the GPU from it. Returns `None` when the batch path refuses the
/// block (then the caller runs `track_step` pair by pair).
fn track_block_gpu(pairs: &[(&Prepared, &Prepared)], region: &[Vec2], method: TrackMethod) -> Option<Vec<Affine>> {
    let g = crate::stab_gpu::get()?;
    let lk = g.lk_block?;
    // The distinct frames of the block (the pairs share them: pair i ends where pair i+1 starts)
    // are uploaded once each: consecutive addresses of the same `Prepared`.
    fn intern<'a>(keys: &mut Vec<usize>, frames: &mut Vec<crate::stab_gpu::BlockFrame<'a>>, p: &'a Prepared) -> usize {
        let k = p as *const Prepared as usize;
        match keys.iter().position(|&x| x == k) {
            Some(i) => i,
            None => {
                keys.push(k);
                frames.push(p.frame());
                frames.len() - 1
            }
        }
    }
    let mut keys: Vec<usize> = Vec::new();
    let mut frames: Vec<crate::stab_gpu::BlockFrame<'_>> = Vec::new();
    let mut ids: Vec<(usize, usize)> = Vec::with_capacity(pairs.len());
    for &(a, b) in pairs {
        ids.push((intern(&mut keys, &mut frames, a), intern(&mut keys, &mut frames, b)));
    }
    let token = next_block_token();
    let all_feats: Vec<Vec<[f32; 2]>> = match g.features_block {
        Some(fb) => {
            let t = prof::start();
            let f = fb(token, &frames, &ids, region, MAX_FEATURES, 5.0)?;
            prof::add(&prof::FEATURES_NS, t);
            f
        }
        None => pairs
            .par_iter()
            .map(|(a, _)| {
                let t = prof::start();
                let ga = base_gray(a)?;
                let f = g.features.and_then(|f| f(&ga, region, MAX_FEATURES, 5.0)).unwrap_or_else(|| features(&ga, region, MAX_FEATURES, 5.0));
                prof::add(&prof::FEATURES_NS, t);
                Some(f)
            })
            .collect::<Option<Vec<_>>>()?,
    };
    if prof::on() {
        prof::PAIRS.fetch_add(all_feats.len() as u64, std::sync::atomic::Ordering::Relaxed);
        for f in &all_feats {
            prof::FEATURES_FOUND.fetch_add(f.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let mut out = vec![Affine::IDENTITY; pairs.len()];
    let active: Vec<usize> = (0..pairs.len()).filter(|&i| all_feats[i].len() >= 3).collect();
    if active.is_empty() {
        return block_inputs_available(pairs).then_some(out);
    }
    let feats_ref: Vec<&[[f32; 2]]> = active.iter().map(|&i| all_feats[i].as_slice()).collect();
    let active_ids: Vec<(usize, usize)> = active.iter().map(|&i| ids[i]).collect();
    let t = prof::start();
    let matches = lk(token, &frames, &active_ids, &feats_ref)?;
    prof::add(&prof::LK_NS, t);
    // The fit of every pair in parallel (the whole block is one call, so the parallelism of the
    // sixteen pairs is inside it).
    let fitted: Vec<(usize, Affine)> = active
        .par_iter()
        .zip(matches)
        .filter_map(|(&i, pairs_xy)| {
            let (src, dst): (Vec<Vec2>, Vec<Vec2>) = pairs_xy.into_iter().unzip();
            if prof::on() {
                prof::TRACKED.fetch_add(src.len() as u64, std::sync::atomic::Ordering::Relaxed);
            }
            let t = prof::start();
            let (transform, inliers) = fit_robust(method, &src, &dst)?;
            prof::add(&prof::FIT_NS, t);
            (inliers >= 3).then_some((i, transform))
        })
        .collect();
    if method != TrackMethod::PositionScaleRotation {
        for (i, transform) in fitted {
            out[i] = transform;
        }
        return block_inputs_available(pairs).then_some(out);
    }
    // Dense photometric refinement: one batched call for the pairs whose fit held, else the
    // per-pair path (CPU reference, or the single-pair GPU hook when it is installed).
    let inits: Vec<Affine> = fitted.iter().map(|&(_, t)| t).collect();
    let ref_ids: Vec<(usize, usize)> = fitted.iter().map(|&(i, _)| ids[i]).collect();
    let batch = g.refine_block.and_then(|rb| {
        let t = prof::start();
        let r = rb(token, &frames, &ref_ids, region, &inits);
        prof::add(&prof::REFINE_NS, t);
        r
    });
    match batch {
        Some(vals) => {
            for ((i, fit), refined) in fitted.into_iter().zip(vals) {
                out[i] = if let Some(t) = refined {
                    t
                } else {
                    // a frame that cannot be read back is unavailable input, not an untrackable
                    // pair: refuse the block instead of keeping the sparse fit (the caller retries
                    // on the CPU or fails), while readable frames keep the sparse-fit fallback
                    let (Some(ga), Some(gb)) = (base_gray(pairs[i].0), base_gray(pairs[i].1)) else {
                        return None;
                    };
                    let t = prof::start();
                    let r = refine_similarity(&ga, &gb, region, fit).unwrap_or(fit);
                    prof::add(&prof::REFINE_NS, t);
                    r
                };
            }
        }
        None => {
            let refined: Vec<(usize, Affine)> = fitted
                .par_iter()
                .map(|&(i, fit)| {
                    let t = prof::start();
                    let (a, b) = pairs[i];
                    let (ga, gb) = (base_gray(a)?, base_gray(b)?);
                    let gpu = g.refine_similarity.and_then(|f| f(&ga, &gb, region, fit));
                    let r = gpu.unwrap_or_else(|| refine_similarity(&ga, &gb, region, fit).unwrap_or(fit));
                    prof::add(&prof::REFINE_NS, t);
                    Some((i, r))
                })
                .collect::<Option<Vec<_>>>()?;
            for (i, transform) in refined {
                out[i] = transform;
            }
        }
    }
    // the backend may latch FAILED or lose resident slots while refinement ran: do not publish
    // a block whose inputs are no longer readable
    block_inputs_available(pairs).then_some(out)
}

/// A fresh block token: the stages of one block share it so the GPU keeps its frames across them.
fn next_block_token() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic texture: smooth blobs + fine detail.
    fn texture(u: f64, v: f64) -> f32 {
        let s = (u * 0.21).sin() * (v * 0.17).cos() + 0.5 * ((u + v) * 0.43).sin() + 0.35 * ((u * 0.9 - v * 0.6).sin() * (v * 0.75).cos());
        let h = {
            let (iu, iv) = ((u / 6.0).floor() as i64, (v / 6.0).floor() as i64);
            let mut x = (iu.wrapping_mul(73_856_093) ^ iv.wrapping_mul(19_349_663)) as u64;
            x ^= x >> 13;
            x = x.wrapping_mul(0x5bd1_e995);
            (x >> 40) as f64 / (1u64 << 24) as f64
        };
        (0.5 + 0.22 * s + 0.12 * h).clamp(0.0, 1.0) as f32
    }

    /// Frame with a textured disc (radius 70, object coords centred) under `pose`, over a static
    /// differently-textured background.
    fn frame(w: usize, h: usize, pose: &Affine) -> Gray {
        let inv = pose.inverse().unwrap();
        let px = (0..w * h)
            .into_par_iter()
            .map(|i| {
                // 2×2 supersampling
                let mut acc = 0.0;
                for (ox, oy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                    let p = Vec2::new((i % w) as f64 + ox - 0.5, (i / w) as f64 + oy - 0.5);
                    let o = inv.apply(p);
                    acc += if o.length() < 70.0 { texture(o.x + 200.0, o.y + 300.0) } else { 0.25 + 0.1 * texture(p.x * 0.5 + 900.0, p.y * 0.5) };
                }
                acc / 4.0
            })
            .collect();
        Gray::new(w, h, px)
    }

    fn pose(t: f64, rot_per: f64, scale_per: f64) -> Affine {
        Affine::motion(Vec2::new(150.0 + 3.2 * t, 120.0 - 1.7 * t), Vec2::new(1.0 + scale_per * t, 1.0 + scale_per * t), rot_per * t, Vec2::ZERO)
    }

    fn circle(c: Vec2, r: f64) -> Vec<Vec2> {
        (0..48).map(|i| c + Vec2::new((i as f64 / 48.0 * std::f64::consts::TAU).cos() * r, (i as f64 / 48.0 * std::f64::consts::TAU).sin() * r)).collect()
    }

    fn run(method: TrackMethod, rot: f64, scale: f64, frames: usize) -> f64 {
        let (w, h) = (320, 240);
        let mut region = circle(Vec2::new(150.0, 120.0), 50.0);
        let mut prev = Prepared::new(frame(w, h, &pose(0.0, rot, scale)));
        let mut worst = 0.0f64;
        let probe = [Vec2::new(30.0, 0.0), Vec2::new(-20.0, 25.0), Vec2::new(0.0, -40.0)];
        let mut tracked: Vec<Vec2> = probe.iter().map(|o| pose(0.0, rot, scale).apply(*o)).collect();
        for k in 1..=frames {
            let next = Prepared::new(frame(w, h, &pose(k as f64, rot, scale)));
            let st = track_step(&prev, &next, &region, method).expect("tracked");
            region = region.iter().map(|p| st.transform.apply(*p)).collect();
            tracked = tracked.iter().map(|p| st.transform.apply(*p)).collect();
            for (o, t) in probe.iter().zip(&tracked) {
                let truth = pose(k as f64, rot, scale).apply(*o);
                worst = worst.max((truth - *t).length());
            }
            prev = next;
        }
        worst
    }

    #[test]
    fn tracks_translation() {
        let e = run(TrackMethod::Position, 0.0, 0.0, 10);
        assert!(e < 0.5, "max drift {e} px");
    }

    #[test]
    fn tracks_rotation() {
        let e = run(TrackMethod::PositionRotation, 2.0, 0.0, 10);
        assert!(e < 0.75, "max drift {e} px");
    }

    #[test]
    fn tracks_similarity() {
        let e = run(TrackMethod::PositionScaleRotation, -1.5, 0.012, 10);
        assert!(e < 0.75, "max drift {e} px");
    }

    #[test]
    fn ransac_rejects_outliers() {
        let truth = Affine::motion(Vec2::new(5.0, -3.0), Vec2::new(1.1, 1.1), 7.0, Vec2::ZERO);
        let mut src = Vec::new();
        let mut dst = Vec::new();
        for i in 0..40 {
            let p = Vec2::new((i * 37 % 100) as f64, (i * 61 % 90) as f64);
            src.push(p);
            dst.push(if i % 4 == 0 { p + Vec2::new(20.0, -13.0) } else { truth.apply(p) });
        }
        let (m, inl) = fit_robust(TrackMethod::PositionScaleRotation, &src, &dst).unwrap();
        assert_eq!(inl, 30);
        for p in &src {
            assert!((m.apply(*p) - truth.apply(*p)).length() < 1e-6);
        }
    }
}
