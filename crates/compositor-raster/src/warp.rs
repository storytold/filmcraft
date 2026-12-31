//! Projective warps composited straight into a destination (the layer transform step).

use effectcraft_color::{BlendMode, blend_pixel};
use effectcraft_geom::{Mat3, Rect, vec2};
use rayon::prelude::*;

use crate::{Image, Px, hash_noise};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sampling {
    Nearest,
    #[default]
    Bilinear,
    Bicubic,
}

#[derive(Clone, Copy, Debug)]
pub struct WarpOpts {
    pub sampling: Sampling,
    pub opacity: f32,
    pub mode: BlendMode,
    pub seed: u32,
    /// Only touch destination pixels inside this rect (dst pixel coords).
    pub clip: Option<Rect>,
}

impl Default for WarpOpts {
    fn default() -> Self {
        WarpOpts { sampling: Sampling::Bilinear, opacity: 1.0, mode: BlendMode::Normal, seed: 0, clip: None }
    }
}

#[cfg(test)]
thread_local! {
    static HALF_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Box-filter halving (for minification).
fn half(src: &Image) -> Image {
    #[cfg(test)]
    HALF_CALLS.set(HALF_CALLS.get() + 1);
    let w = src.width.div_ceil(2).max(1);
    let h = src.height.div_ceil(2).max(1);
    let mut out = Image::new(w, h);
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (sx, sy) = (2 * x as i64, 2 * y as i64);
            let mut acc = [0.0f32; 4];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = src.get_clamped(sx + dx, sy + dy);
                for c in 0..4 {
                    acc[c] += p[c];
                }
            }
            *px = acc.map(|v| v * 0.25);
        }
    });
    out
}

/// Draw `src` transformed by `m` (src pixel space → dst pixel space) onto `dst` with blending.
///
/// Affine transforms with non-stencil modes take a fast path (per-row span clipping, interior
/// bilinear without bounds checks, integer-translation copies, inlined Normal blending); it
/// matches [`composite_warp_reference`] to float rounding.
pub fn composite_warp(dst: &mut Image, src: &Image, m: &Mat3, opts: &WarpOpts) {
    composite_warp_impl(dst, &mut WarpSource::new(src), m, opts, true, None, None);
}

/// [`composite_warp`], also returning the destination pixels it changed when it knows them:
/// `Some([x0, y0, x1, y1])` (half-open, empty when nothing was drawn) on the fast affine path,
/// `None` otherwise. With `quantize` (an 8/16 bpc destination's levels), the fast path also
/// quantises each pixel it blends ([`crate::quantize_px`]): exactly when this returns `Some`.
pub fn composite_warp_changed(dst: &mut Image, src: &Image, m: &Mat3, opts: &WarpOpts, quantize: Option<f32>) -> Option<[u32; 4]> {
    composite_warp_impl(dst, &mut WarpSource::new(src), m, opts, true, None, quantize)
}

/// `dst += warp(src) · weight` (plain sum, no blending): motion-blur sub-samples accumulate
/// straight into one buffer instead of one full-size image per sample.
pub fn accumulate_warp(dst: &mut Image, src: &Image, m: &Mat3, sampling: Sampling, weight: f32) {
    WarpSource::new(src).accumulate(dst, m, sampling, weight);
}

/// Choose the box-filter depth and map the inverse into that level's pixel space.
/// CPU and GPU halve once below half scale, then stop when either side reaches one.
pub fn warp_level(m: &Mat3, inv: &mut Mat3, mut width: u32, mut height: u32) -> usize {
    let mut depth = 0;
    let mut scale = m.mean_scale();
    if scale < 0.5 && m.is_affine() {
        let mut factor = 1.0;
        loop {
            depth += 1;
            factor *= 0.5;
            scale *= 2.0;
            width = width.div_ceil(2);
            height = height.div_ceil(2);
            if scale >= 0.5 || width <= 1 || height <= 1 {
                break;
            }
        }
        *inv = Mat3::scale(vec2(factor, factor)) * *inv;
    }
    depth
}

/// A single placement's source and lazily filtered levels. Each level has its own
/// transparency map because the shutter can span several sampling scales.
pub struct WarpSource<'a> {
    src: &'a Image,
    clear: Option<ClearTiles>,
    reduced: Vec<(Image, Option<ClearTiles>)>,
}

impl<'a> WarpSource<'a> {
    pub fn new(src: &'a Image) -> Self {
        Self { src, clear: None, reduced: Vec::new() }
    }

    fn level(&mut self, m: &Mat3, inv: &mut Mat3) -> (&Image, &mut Option<ClearTiles>) {
        let depth = warp_level(m, inv, self.src.width, self.src.height);
        if depth == 0 {
            return (self.src, &mut self.clear);
        }
        while self.reduced.len() < depth {
            let prev = self.reduced.last().map_or(self.src, |(img, _)| img);
            self.reduced.push((half(prev), None));
        }
        let (img, clear) = &mut self.reduced[depth - 1];
        (img, clear)
    }

    /// Like [`accumulate_warp`], reusing levels across samples of this source.
    pub fn accumulate(&mut self, dst: &mut Image, m: &Mat3, sampling: Sampling, weight: f32) {
        let opts = WarpOpts { sampling, ..Default::default() };
        if m.is_affine() && m.inverse().is_some_and(|i| i.is_affine()) {
            composite_warp_impl(dst, self, m, &opts, true, Some(weight), None);
            return;
        }
        let mut tmp = Image::new(dst.width, dst.height);
        composite_warp(&mut tmp, self.src, m, &opts);
        dst.data.par_iter_mut().zip(tmp.data.par_iter()).for_each(|(d, s)| {
            for c in 0..4 {
                d[c] += s[c] * weight;
            }
        });
    }
}

/// The straightforward per-pixel implementation (reference for the fast path's tests).
pub fn composite_warp_reference(dst: &mut Image, src: &Image, m: &Mat3, opts: &WarpOpts) {
    composite_warp_impl(dst, &mut WarpSource::new(src), m, opts, false, None, None);
}

/// Bilinear blend of four taps (same operation order as [`Image::sample_bilinear`]).
#[inline(always)]
fn bilerp(a: Px, b: Px, c: Px, d: Px, tx: f32, ty: f32) -> Px {
    let mut o = [0.0; 4];
    for i in 0..4 {
        let top = a[i] + (b[i] - a[i]) * tx;
        let bot = c[i] + (d[i] - c[i]) * tx;
        o[i] = top + (bot - top) * ty;
    }
    o
}

/// Side of the square source tiles of [`ClearTiles`].
const TILE: usize = 16;

/// Which `TILE`×`TILE` source tiles are fully transparent, the one-pixel apron to their right
/// and below included: the four taps of a bilinear sample whose top-left tap lies in such a
/// tile all have zero alpha, so the sample is transparent and draws nothing.
struct ClearTiles {
    cols: usize,
    clear: Vec<bool>,
}

impl ClearTiles {
    fn new(img: &Image) -> ClearTiles {
        let (w, h) = (img.width as usize, img.height as usize);
        let (cols, rows) = (w.div_ceil(TILE), h.div_ceil(TILE));
        let clear = (0..rows)
            .into_par_iter()
            .flat_map_iter(|ty| {
                let mut row_clear = vec![true; cols];
                for y in ty * TILE..(ty * TILE + TILE + 1).min(h) {
                    let row = &img.data[y * w..(y + 1) * w];
                    for (tx, c) in row_clear.iter_mut().enumerate() {
                        if *c {
                            *c = row[tx * TILE..(tx * TILE + TILE + 1).min(w)].iter().all(|p| p[3] == 0.0);
                        }
                    }
                }
                row_clear
            })
            .collect();
        ClearTiles { cols, clear }
    }

    #[inline(always)]
    fn is_clear(&self, x: usize, y: usize) -> bool {
        self.clear.get((y / TILE) * self.cols + x / TILE).copied().unwrap_or(false)
    }
}

/// Bilinear sample with an unchecked interior fast path; `None` when every interior tap is in a
/// [`ClearTiles`] tile (the sample would have zero alpha).
#[inline(always)]
fn sample_bilinear_fast(img: &Image, clear: &ClearTiles, x: f64, y: f64) -> Option<Px> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = fx.floor();
    let y0 = fy.floor();
    let (xi, yi) = (x0 as i64, y0 as i64);
    let (w, h) = (img.width as i64, img.height as i64);
    if xi >= 0 && yi >= 0 && xi + 1 < w && yi + 1 < h {
        if clear.is_clear(xi as usize, yi as usize) {
            return None;
        }
        let tx = (fx - x0) as f32;
        let ty = (fy - y0) as f32;
        let i = yi as usize * w as usize + xi as usize;
        let row0 = &img.data[i..i + 2];
        let row1 = &img.data[i + w as usize..i + w as usize + 2];
        return Some(bilerp(row0[0], row0[1], row1[0], row1[1], tx, ty));
    }
    Some(img.sample_bilinear(x, y))
}

/// Index range `[lo, hi)` of `i` in `0..n` for which `p0 + i·s` may lie in `[min, max]`
/// (conservative by one step on each side; callers still check per pixel).
fn span(p0: f64, s: f64, min: f64, max: f64, n: usize) -> (usize, usize) {
    if s.abs() < 1e-12 {
        return if p0 >= min - 1e-9 && p0 <= max + 1e-9 { (0, n) } else { (0, 0) };
    }
    let (a, b) = ((min - p0) / s, (max - p0) / s);
    let (a, b) = if a < b { (a, b) } else { (b, a) };
    let lo = (a.floor() - 1.0).max(0.0);
    let hi = (b.ceil() + 2.0).min(n as f64);
    if hi <= lo { (0, 0) } else { (lo as usize, hi as usize) }
}

/// Columns `[a, b)` of one destination row that a warp changed (`a == b`: none).
#[derive(Clone, Copy)]
struct RowSpan {
    a: usize,
    b: usize,
}

impl RowSpan {
    const NONE: RowSpan = RowSpan { a: usize::MAX, b: 0 };
    #[inline(always)]
    fn add(&mut self, x: usize) {
        self.a = self.a.min(x);
        self.b = x + 1;
    }
}

/// Union of changed pixels as `[x0, y0, x1, y1]` (half-open; `x0 >= x1` when empty).
fn union(r: [usize; 4], q: [usize; 4]) -> [usize; 4] {
    match (r[0] < r[2], q[0] < q[2]) {
        (false, _) => q,
        (_, false) => r,
        _ => [r[0].min(q[0]), r[1].min(q[1]), r[2].max(q[2]), r[3].max(q[3])],
    }
}

/// Sampling, blending and destination bounds for an affine row operation.
struct AffineRows {
    sampling: Sampling,
    opacity: f32,
    quantize: Option<f32>,
    bounds: [usize; 4],
}

/// Blend visible source samples and return the rectangle of changed pixels.
fn affine_rows(
    dst: &mut Image,
    img: &Image,
    tiles: &mut Option<ClearTiles>,
    inv: &Mat3,
    rows: AffineRows,
    blend: impl Fn(Px, Px, u32, u32) -> Px + Sync,
) -> [usize; 4] {
    let AffineRows { sampling, opacity: op, quantize, bounds: [x0, x1, y0, y1] } = rows;
    let levels = quantize.map(|l| (l, 1.0 / l));
    let w = dst.width as usize;
    let m = inv.0;
    let (iw, ih) = (img.width as f64, img.height as f64);
    let step = vec2(m[0][0], m[1][0]);
    // Pure integer translation: every sample lands on a pixel centre, so all filters return the
    // source pixel itself (bicubic still clamps negatives, as in the reference).
    let int_tx = m[0][0] == 1.0 && m[1][1] == 1.0 && m[0][1] == 0.0 && m[1][0] == 0.0 && m[0][2].fract() == 0.0 && m[1][2].fract() == 0.0;
    // Bilinear samples skip the transparent parts of the source (most of a thin shape's or a
    // glow-padded layer's buffer) without reading them.
    let clear = (sampling == Sampling::Bilinear && !int_tx).then(|| &*tiles.get_or_insert_with(|| ClearTiles::new(img)));
    let empty = [usize::MAX, usize::MAX, 0, 0];
    dst.data
        .par_chunks_mut(w)
        .enumerate()
        .skip(y0)
        .take(y1 - y0)
        .map(|(y, row)| {
            let mut changed = RowSpan::NONE;
            let fy = y as f64 + 0.5;
            let p0 = vec2(m[0][0] * (x0 as f64 + 0.5) + m[0][1] * fy + m[0][2], m[1][0] * (x0 as f64 + 0.5) + m[1][1] * fy + m[1][2]);
            let n = x1 - x0;
            let (ax, bx) = span(p0.x, step.x, -1.0, iw + 1.0, n);
            let (ay, by) = span(p0.y, step.y, -1.0, ih + 1.0, n);
            let (lo, hi) = (ax.max(ay), bx.min(by));
            if lo >= hi {
                return empty;
            }
            if int_tx {
                let sy = y as i64 + m[1][2] as i64;
                if sy < 0 || sy >= img.height as i64 {
                    return empty;
                }
                let dx = m[0][2] as i64;
                let srow = &img.data[sy as usize * img.width as usize..(sy as usize + 1) * img.width as usize];
                let xa = (x0 as i64 + lo as i64).max(-dx).max(0) as usize;
                let xb = ((x0 + hi) as i64).min(img.width as i64 - dx).max(0) as usize;
                for x in xa..xb.max(xa) {
                    let mut s = srow[(x as i64 + dx) as usize];
                    if sampling == Sampling::Bicubic {
                        s = [s[0].max(0.0), s[1].max(0.0), s[2].max(0.0), s[3].max(0.0)];
                    }
                    if s[3] <= 0.0 {
                        continue;
                    }
                    if op < 1.0 {
                        for c in s.iter_mut() {
                            *c *= op;
                        }
                    }
                    row[x] = blend(row[x], s, x as u32, y as u32);
                    if let Some((l, inv)) = levels {
                        crate::quantize_px(&mut row[x], l, inv);
                    }
                    changed.add(x);
                }
            } else {
                for i in lo..hi {
                    let x = x0 + i;
                    let p = vec2(p0.x + step.x * i as f64, p0.y + step.y * i as f64);
                    if p.x < -1.0 || p.y < -1.0 || p.x > iw + 1.0 || p.y > ih + 1.0 {
                        continue;
                    }
                    let mut s = match (sampling, clear) {
                        (Sampling::Nearest, _) => img.get(p.x.floor() as i64, p.y.floor() as i64),
                        (Sampling::Bilinear, Some(clear)) => match sample_bilinear_fast(img, clear, p.x, p.y) {
                            Some(s) => s,
                            None => continue,
                        },
                        (Sampling::Bilinear, None) => img.sample_bilinear(p.x, p.y),
                        (Sampling::Bicubic, _) => img.sample_bicubic(p.x, p.y),
                    };
                    if s[3] <= 0.0 {
                        continue;
                    }
                    if op < 1.0 {
                        for c in s.iter_mut() {
                            *c *= op;
                        }
                    }
                    row[x] = blend(row[x], s, x as u32, y as u32);
                    if let Some((l, inv)) = levels {
                        crate::quantize_px(&mut row[x], l, inv);
                    }
                    changed.add(x);
                }
            }
            if changed.a < changed.b { [changed.a, y, changed.b, y + 1] } else { empty }
        })
        .reduce(|| empty, union)
}

/// What a warp that lands on no pixel of `dst` leaves there. A stencil clears what lies below it
/// (the layer covers nothing, so nothing shows through), inside `clip` when one is set, so it
/// changes the whole destination (`None`); any other mode keeps the destination.
fn miss(dst: &mut Image, mode: BlendMode, clip: Option<Rect>) -> Option<[u32; 4]> {
    if matches!(mode, BlendMode::StencilAlpha | BlendMode::StencilLuma) {
        let (w, h) = (dst.width as f64, dst.height as f64);
        let area = clip.map_or(Rect::from_size(w, h), |c| c.intersect(&Rect::from_size(w, h)));
        let x0 = area.x0.clamp(0.0, w) as usize;
        let x1 = (area.x1.clamp(0.0, w) as usize).max(x0);
        let y0 = area.y0.clamp(0.0, h) as usize;
        let y1 = (area.y1.clamp(0.0, h) as usize).max(y0);
        let stride = dst.width as usize;
        dst.data.par_chunks_mut(stride.max(1)).enumerate().skip(y0).take(y1.saturating_sub(y0)).for_each(|(_, row)| {
            row[x0..x1].fill([0.0; 4]);
        });
        return None;
    }
    Some([0; 4])
}

fn composite_warp_impl(
    dst: &mut Image,
    source: &mut WarpSource<'_>,
    m: &Mat3,
    opts: &WarpOpts,
    allow_fast: bool,
    accumulate: Option<f32>,
    quantize: Option<f32>,
) -> Option<[u32; 4]> {
    if dst.is_empty() || opts.opacity <= 0.0 {
        return Some([0; 4]);
    }
    let src = source.src;
    if src.is_empty() {
        return miss(dst, opts.mode, opts.clip);
    }
    let Some(mut inv) = m.inverse() else { return miss(dst, opts.mode, opts.clip) };
    let bounds = m.map_rect(&Rect::from_size(src.width as f64, src.height as f64)).inflate(1.0).round_out();
    let full = Rect::from_size(dst.width as f64, dst.height as f64);
    let mut area = bounds.intersect(&full);
    if let Some(c) = opts.clip {
        area = area.intersect(&c);
    }
    if area.is_empty() {
        return miss(dst, opts.mode, opts.clip);
    }
    let (img, tiles) = source.level(m, &mut inv);
    let (x0, x1) = (area.x0.max(0.0) as usize, area.x1.min(dst.width as f64) as usize);
    let (y0, y1) = (area.y0.max(0.0) as usize, area.y1.min(dst.height as f64) as usize);
    let w = dst.width as usize;
    let affine = inv.is_affine();
    let mode = opts.mode;
    let op = opts.opacity;
    let changed = |r: [usize; 4]| Some(r.map(|v| v.min(u32::MAX as usize) as u32));
    if let Some(k) = accumulate
        && affine
    {
        let r =
            affine_rows(dst, img, tiles, &inv, AffineRows { sampling: opts.sampling, opacity: 1.0, quantize: None, bounds: [x0, x1, y0, y1] }, |d, s, _, _| {
                [d[0] + s[0] * k, d[1] + s[1] * k, d[2] + s[2] * k, d[3] + s[3] * k]
            });
        return changed(r);
    }
    if allow_fast && affine && !mode.is_stencil() {
        let r = match mode {
            BlendMode::Normal => {
                affine_rows(dst, img, tiles, &inv, AffineRows { sampling: opts.sampling, opacity: op, quantize, bounds: [x0, x1, y0, y1] }, |d, s, _, _| {
                    let k = 1.0 - s[3];
                    [s[0] + d[0] * k, s[1] + d[1] * k, s[2] + d[2] * k, s[3] + d[3] * k]
                })
            }
            BlendMode::Dissolve | BlendMode::DancingDissolve => {
                let seed = opts.seed;
                affine_rows(dst, img, tiles, &inv, AffineRows { sampling: opts.sampling, opacity: op, quantize, bounds: [x0, x1, y0, y1] }, |d, s, x, y| {
                    blend_pixel(mode, d, s, hash_noise(x, y, seed))
                })
            }
            _ => affine_rows(dst, img, tiles, &inv, AffineRows { sampling: opts.sampling, opacity: op, quantize, bounds: [x0, x1, y0, y1] }, |d, s, _, _| {
                blend_pixel(mode, d, s, 0.5)
            }),
        };
        return changed(r);
    }
    dst.data.par_chunks_mut(w).enumerate().skip(y0).take(y1 - y0).for_each(|(y, row)| {
        let fy = y as f64 + 0.5;
        let mut sp = inv.apply(vec2(x0 as f64 + 0.5, fy));
        let step = inv.apply_vec(vec2(1.0, 0.0));
        for x in x0..x1 {
            let p = if affine {
                let p = sp;
                sp += step;
                p
            } else {
                inv.apply(vec2(x as f64 + 0.5, fy))
            };
            if p.x < -1.0 || p.y < -1.0 || p.x > img.width as f64 + 1.0 || p.y > img.height as f64 + 1.0 {
                if mode.is_stencil() {
                    row[x] = blend_pixel(mode, row[x], [0.0; 4], 0.5);
                }
                continue;
            }
            let mut s = match opts.sampling {
                Sampling::Nearest => img.get(p.x.floor() as i64, p.y.floor() as i64),
                Sampling::Bilinear => img.sample_bilinear(p.x, p.y),
                Sampling::Bicubic => img.sample_bicubic(p.x, p.y),
            };
            if s[3] <= 0.0 && !mode.is_stencil() {
                continue;
            }
            if op < 1.0 {
                for c in s.iter_mut() {
                    *c *= op;
                }
            }
            let n = if matches!(mode, BlendMode::Dissolve | BlendMode::DancingDissolve) { hash_noise(x as u32, y as u32, opts.seed) } else { 0.5 };
            row[x] = blend_pixel(mode, row[x], s, n);
        }
    });
    // Stencil modes also clear everything outside the layer bounds.
    if mode.is_stencil() && matches!(mode, BlendMode::StencilAlpha | BlendMode::StencilLuma) {
        for (y, row) in dst.data.chunks_mut(w).enumerate() {
            for (x, px) in row.iter_mut().enumerate() {
                if x < x0 || x >= x1 || y < y0 || y >= y1 {
                    *px = [0.0; 4];
                }
            }
        }
    }
    None
}

/// Resize with bilinear filtering (box pre-filter when shrinking).
pub fn resample(src: &Image, w: u32, h: u32) -> Image {
    let mut out = Image::new(w, h);
    if src.is_empty() || w == 0 || h == 0 {
        return out;
    }
    let m = Mat3::scale(vec2(w as f64 / src.width as f64, h as f64 / src.height as f64));
    composite_warp(&mut out, src, &m, &WarpOpts::default());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_warp_copies() {
        let mut src = Image::new(4, 4);
        src.set(1, 2, [0.5, 0.5, 0.5, 1.0]);
        let mut dst = Image::new(4, 4);
        composite_warp(&mut dst, &src, &Mat3::IDENTITY, &WarpOpts::default());
        assert_eq!(dst.get(1, 2), [0.5, 0.5, 0.5, 1.0]);
        assert_eq!(dst.get(0, 0), [0.0; 4]);
    }

    #[test]
    fn translate_by_integer() {
        let mut src = Image::new(4, 4);
        src.set(0, 0, [1.0; 4]);
        let mut dst = Image::new(8, 8);
        composite_warp(&mut dst, &src, &Mat3::translate(vec2(3.0, 2.0)), &WarpOpts::default());
        assert_eq!(dst.get(3, 2), [1.0; 4]);
    }

    #[test]
    fn a_stencil_whose_source_misses_the_canvas_clears_it() {
        let mut src = Image::new(4, 4);
        src.set(0, 0, [1.0; 4]);
        let off = Mat3::translate(vec2(-100.0, -100.0));
        let mut kept = Image::new(8, 8);
        kept.set(5, 5, [0.5, 0.5, 0.5, 1.0]);
        composite_warp(&mut kept, &src, &off, &WarpOpts::default());
        assert_eq!(kept.get(5, 5), [0.5, 0.5, 0.5, 1.0], "a Normal layer that misses the canvas leaves it");
        let mut cleared = Image::new(8, 8);
        cleared.set(5, 5, [0.5, 0.5, 0.5, 1.0]);
        let stencil = WarpOpts { mode: BlendMode::StencilAlpha, ..Default::default() };
        composite_warp(&mut cleared, &src, &off, &stencil);
        assert_eq!(cleared.get(5, 5), [0.0; 4], "a stencil that misses the canvas covers nothing");
    }

    #[test]
    fn bicubic_ringing_stays_a_valid_premultiplied_pixel() {
        // Three opaque pixels then a transparent one: Catmull-Rom rings to 17/16 at the edge.
        let mut img = Image::new(4, 1);
        for x in 0..3 {
            img.set(x, 0, [1.0; 4]);
        }
        let p = img.sample_bicubic(2.0, 0.5);
        assert!(p[3] <= 1.0 && p[3] > 0.0, "coverage {p:?}");
        assert!(p[0] <= p[3], "colour above coverage {p:?}");
        // An HDR edge keeps its straight colour: coverage scales back to 1, colour does not
        // clamp to alpha.
        for x in 0..3 {
            img.set(x, 0, [2.0, 2.0, 2.0, 1.0]);
        }
        let p = img.sample_bicubic(2.0, 0.5);
        assert!((p[3] - 1.0).abs() < 1e-6 && (p[0] - 2.0).abs() < 1e-6, "HDR edge {p:?}");
    }

    fn test_image(w: u32, h: u32, seed: u32) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let a = if (x + y) % 7 == 0 { 0.0 } else { hash_noise(x, y, seed) };
                img.set(x, y, [hash_noise(x, y, seed + 1) * a, hash_noise(x, y, seed + 2) * a, hash_noise(x, y, seed + 3) * a, a]);
            }
        }
        img
    }

    /// The fast affine path equals the reference per-pixel path (modes, filters, transforms).
    #[test]
    fn fast_path_matches_reference() {
        let src = test_image(37, 23, 5);
        let mats = [
            Mat3::IDENTITY,
            Mat3::translate(vec2(5.0, -3.0)),
            Mat3::translate(vec2(-40.0, 2.0)),
            Mat3::translate(vec2(3.25, 7.5)),
            Mat3::translate(vec2(20.0, 10.0)) * Mat3::rotate_deg(23.0) * Mat3::scale(vec2(1.3, 0.8)),
            Mat3::translate(vec2(30.0, 5.0)) * Mat3::rotate_deg(-120.0) * Mat3::scale(vec2(0.7, 0.7)),
            Mat3::translate(vec2(10.0, 10.0)) * Mat3::scale(vec2(-1.0, 1.0)),
            Mat3::scale(vec2(0.3, 0.3)),
        ];
        let modes = [BlendMode::Normal, BlendMode::Multiply, BlendMode::Dissolve];
        for (mi, m) in mats.iter().enumerate() {
            for mode in modes {
                for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
                    for opacity in [1.0, 0.6] {
                        let opts = WarpOpts { sampling, opacity, mode, seed: 9, clip: None };
                        let mut a = test_image(48, 40, 77);
                        let mut b = a.clone();
                        composite_warp(&mut a, &src, m, &opts);
                        composite_warp_reference(&mut b, &src, m, &opts);
                        for (i, (p, q)) in a.data.iter().zip(&b.data).enumerate() {
                            for c in 0..4 {
                                assert!((p[c] - q[c]).abs() < 1e-4, "mat {mi} {mode:?} {sampling:?} op {opacity} px {i}: {p:?} vs {q:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    /// A mostly transparent source: a thin ring with a few stray pixels (one with negative zero alpha).
    fn sparse_image(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        let (cx, cy, r) = (w as f32 / 2.0, h as f32 / 2.0, w.min(h) as f32 * 0.4);
        for y in 0..h {
            for x in 0..w {
                let d = ((x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy) - r).abs();
                if d < 1.5 {
                    let a = 1.0 - d / 1.5;
                    img.set(x, y, [0.2 * a, 0.6 * a, a, a]);
                }
            }
        }
        img.set(3, 2, [0.5, 0.5, 0.5, 0.5]);
        img.set(w - 1, h - 1, [1.0; 4]);
        img.set(w / 2, 1, [0.0, 0.0, 0.0, -0.0]);
        img
    }

    #[test]
    fn clear_tiles_hold_only_transparent_taps() {
        let img = sparse_image(150, 97);
        let clear = ClearTiles::new(&img);
        let mut skipped = 0;
        for y in 0..img.height as usize - 1 {
            for x in 0..img.width as usize - 1 {
                if clear.is_clear(x, y) {
                    skipped += 1;
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        assert_eq!(img.get(x as i64 + dx, y as i64 + dy)[3], 0.0, "tap ({}, {}) of a clear tile", x as i64 + dx, y as i64 + dy);
                    }
                }
            }
        }
        assert!(skipped > 100 * 70, "the ring's empty middle is skipped: {skipped}");
    }

    /// The changed rectangle holds every pixel a warp changed, and the skipped transparent
    /// samples leave the result as the reference path draws it.
    #[test]
    fn changed_rect_covers_the_changed_pixels() {
        let src = sparse_image(90, 70);
        let mats = [
            Mat3::translate(vec2(7.0, 3.0)),
            Mat3::translate(vec2(10.25, 4.5)),
            Mat3::translate(vec2(60.0, 50.0)) * Mat3::rotate_deg(33.0) * Mat3::scale(vec2(0.9, 1.2)) * Mat3::translate(vec2(-45.0, -35.0)),
            Mat3::translate(vec2(-30.0, -20.0)),
            Mat3::scale(vec2(0.3, 0.3)),
        ];
        for (mi, m) in mats.iter().enumerate() {
            for mode in [BlendMode::Normal, BlendMode::Dissolve] {
                let opts = WarpOpts { mode, seed: 3, ..Default::default() };
                let before = test_image(120, 100, 4);
                let mut a = before.clone();
                let r = composite_warp_changed(&mut a, &src, m, &opts, None);
                let Some([x0, y0, x1, y1]) = r else { panic!("mat {mi}: the fast path tracks what it changed") };
                for (i, (p, q)) in a.data.iter().zip(&before.data).enumerate() {
                    let (x, y) = (i as u32 % a.width, i as u32 / a.width);
                    if p != q {
                        assert!(x >= x0 && x < x1 && y >= y0 && y < y1, "mat {mi} {mode:?}: ({x}, {y}) changed outside {r:?}");
                    }
                }
                let mut b = before.clone();
                composite_warp_reference(&mut b, &src, m, &opts);
                for (i, (p, q)) in a.data.iter().zip(&b.data).enumerate() {
                    for c in 0..4 {
                        assert!((p[c] - q[c]).abs() < 1e-4, "mat {mi} {mode:?} px {i}: {p:?} vs {q:?}");
                    }
                }
            }
        }
        let mut dst = Image::new(10, 10);
        assert_eq!(composite_warp_changed(&mut dst, &Image::new(4, 4), &Mat3::IDENTITY, &WarpOpts::default(), None), Some([u32::MAX, u32::MAX, 0, 0]));
        let stencil = WarpOpts { mode: BlendMode::StencilAlpha, ..Default::default() };
        assert_eq!(composite_warp_changed(&mut dst, &src, &Mat3::IDENTITY, &stencil, Some(255.0)), None, "stencils change the whole destination");
    }

    /// Quantising while blending equals blending, then quantising the changed rectangle of an
    /// already quantised destination (what an 8/16 bpc comp did after every layer), bit for bit.
    #[test]
    fn quantize_while_blending_matches_quantizing_after() {
        let src = sparse_image(90, 70);
        let mats = [Mat3::translate(vec2(7.0, 3.0)), Mat3::translate(vec2(60.0, 50.0)) * Mat3::rotate_deg(33.0) * Mat3::translate(vec2(-45.0, -35.0))];
        for m in &mats {
            for mode in [BlendMode::Normal, BlendMode::Dissolve] {
                for (levels, opacity) in [(255.0f32, 1.0), (32_768.0, 0.7)] {
                    let mut before = test_image(120, 100, 8);
                    for p in &mut before.data {
                        crate::quantize_px(p, levels, 1.0 / levels);
                    }
                    let opts = WarpOpts { mode, opacity, seed: 5, ..Default::default() };
                    let mut after = before.clone();
                    let Some([x0, y0, x1, y1]) = composite_warp_changed(&mut after, &src, m, &opts, None) else { panic!("fast path") };
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let i = after.idx(x, y);
                            crate::quantize_px(&mut after.data[i], levels, 1.0 / levels);
                        }
                    }
                    let mut fused = before.clone();
                    let r = composite_warp_changed(&mut fused, &src, m, &opts, Some(levels));
                    assert_eq!(r, Some([x0, y0, x1, y1]));
                    for (i, (p, q)) in fused.data.iter().zip(&after.data).enumerate() {
                        assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "{mode:?} {levels} px {i}");
                    }
                }
            }
        }
    }

    /// Accumulating sub-samples equals warping each into its own image and summing.
    #[test]
    fn accumulate_matches_per_sample_images() {
        let src = test_image(30, 20, 11);
        let persp = Mat3::square_to_quad([vec2(5.0, 4.0), vec2(40.0, 2.0), vec2(44.0, 30.0), vec2(2.0, 35.0)]) * Mat3::scale(vec2(1.0 / 30.0, 1.0 / 20.0));
        let mats = [Mat3::translate(vec2(3.0, 4.0)), Mat3::translate(vec2(5.5, 4.25)) * Mat3::rotate_deg(12.0), persp];
        let k = 1.0 / mats.len() as f32;
        let mut fast = Image::new(48, 40);
        let mut slow = Image::new(48, 40);
        for m in &mats {
            accumulate_warp(&mut fast, &src, m, Sampling::Bilinear, k);
            let mut img = Image::new(48, 40);
            composite_warp_reference(&mut img, &src, m, &WarpOpts::default());
            for (a, b) in slow.data.iter_mut().zip(&img.data) {
                for c in 0..4 {
                    a[c] += b[c] * k;
                }
            }
        }
        for (p, q) in fast.data.iter().zip(&slow.data) {
            for c in 0..4 {
                assert!((p[c] - q[c]).abs() < 1e-4, "{p:?} vs {q:?}");
            }
        }
    }

    #[test]
    fn shutter_reuses_visible_levels_across_scale_changes() {
        let src = test_image(129, 73, 11);
        let mut source = WarpSource::new(&src);
        let mut acc = Image::new(41, 31);
        let scale = |s| Mat3::scale(vec2(s, s));
        HALF_CALLS.set(0);
        for m in [Mat3::translate(vec2(1e20, 0.0)) * scale(0.01), scale(0.0)] {
            source.accumulate(&mut acc, &m, Sampling::Bilinear, 0.1);
        }
        assert_eq!(HALF_CALLS.get(), 0);
        let mats = [0.1, 0.25, 0.5, 0.249, 0.499, 0.1].map(|s| Mat3::translate(vec2(-2.3, 1.2)) * scale(s));
        source.accumulate(&mut acc, &mats[0], Sampling::Bilinear, 0.1);
        let built = HALF_CALLS.get();
        assert!(built > 0);
        for m in &mats[1..] {
            source.accumulate(&mut acc, m, Sampling::Bilinear, 0.1);
        }
        assert_eq!(HALF_CALLS.get(), built);

        let mut fresh = Image::new(acc.width, acc.height);
        for m in &mats {
            accumulate_warp(&mut fresh, &src, m, Sampling::Bilinear, 0.1);
        }
        for (p, q) in acc.data.iter().zip(&fresh.data) {
            assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits));
        }
    }

    #[test]
    fn downscale_preserves_average() {
        let src = Image::filled(64, 64, [0.25, 0.5, 0.75, 1.0]);
        let out = resample(&src, 8, 8);
        let p = out.get(4, 4);
        assert!((p[1] - 0.5).abs() < 1e-4 && (p[3] - 1.0).abs() < 1e-4, "{p:?}");
    }
}
