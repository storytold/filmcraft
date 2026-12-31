//! Shared helpers for effect implementations: single-channel float planes (separable box /
//! Gaussian blur, O(1)-per-pixel min/max filters, box means for guided filtering), channel
//! pickers, a small deterministic RNG and per-pixel helpers.

use effectcraft_color::{luminance, rgb_to_hsl};
use effectcraft_keyframe::Value;
use effectcraft_project::build::Ids;
use effectcraft_project::{ParamUi, Property};
use effectcraft_raster::{Image, Px};
use rayon::prelude::*;

use crate::warp_stab::param;
use crate::{Buf, EffectCtx, Params};

/// Below this many pixels, `Plane::transpose` and `Plane::map_rows` run on the calling thread:
/// the rayon dispatch costs more than the work on small crops (the Match Grain sample boxes).
const PAR_MIN: usize = 4096;

/// A single-channel `f32` image (row-major).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plane {
    pub w: usize,
    pub h: usize,
    pub data: Vec<f32>,
}

impl Plane {
    pub fn new(w: usize, h: usize) -> Plane {
        Plane { w, h, data: vec![0.0; w * h] }
    }
    /// Build from an image by mapping every (premultiplied) pixel.
    pub fn from_image(img: &Image, f: impl Fn(Px) -> f32 + Sync) -> Plane {
        Plane { w: img.width as usize, h: img.height as usize, data: img.data.par_iter().map(|&p| f(p)).collect() }
    }
    pub fn alpha(img: &Image) -> Plane {
        Plane::from_image(img, |p| p[3])
    }
    /// Straight-colour Rec. 709 luminance (0 where transparent).
    pub fn luma(img: &Image) -> Plane {
        Plane::from_image(img, |p| {
            let (c, _) = unpremul(p);
            luminance(c[0], c[1], c[2])
        })
    }
    #[inline]
    pub fn get(&self, x: usize, y: usize) -> f32 {
        self.data[y * self.w + x]
    }
    #[inline]
    pub fn get_clamped(&self, x: i64, y: i64) -> f32 {
        let x = x.clamp(0, self.w as i64 - 1) as usize;
        let y = y.clamp(0, self.h as i64 - 1) as usize;
        self.data[y * self.w + x]
    }
    /// Bilinear sample at continuous pixel coordinates (centres at +0.5), edges clamped.
    pub fn sample(&self, x: f64, y: f64) -> f32 {
        let fx = x - 0.5;
        let fy = y - 0.5;
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = (fx - x0) as f32;
        let ty = (fy - y0) as f32;
        let (x0, y0) = (x0 as i64, y0 as i64);
        let a = self.get_clamped(x0, y0);
        let b = self.get_clamped(x0 + 1, y0);
        let c = self.get_clamped(x0, y0 + 1);
        let d = self.get_clamped(x0 + 1, y0 + 1);
        let top = a + (b - a) * tx;
        let bot = c + (d - c) * tx;
        top + (bot - top) * ty
    }
    pub fn transpose(&self) -> Plane {
        let (w, h) = (self.w, self.h);
        let mut out = Plane::new(h, w);
        if w.saturating_mul(h) < PAR_MIN {
            // Small planes: the rayon dispatch costs more than the copy itself.
            for (x, col) in out.data.chunks_mut(h.max(1)).enumerate() {
                for y in 0..h {
                    col[y] = self.data[y * w + x];
                }
            }
            return out;
        }
        out.data.par_chunks_mut(h.max(1)).enumerate().for_each(|(x, col)| {
            for y in 0..h {
                col[y] = self.data[y * w + x];
            }
        });
        out
    }
    /// Apply `f(src_row, dst_row)` to every row in parallel.
    pub fn map_rows(&self, f: impl Fn(&[f32], &mut [f32]) + Sync) -> Plane {
        let mut out = Plane::new(self.w, self.h);
        if self.w == 0 {
            return out;
        }
        if self.w.saturating_mul(self.h) < PAR_MIN {
            // Small planes: the rayon dispatch costs more than the rows themselves.
            out.data.chunks_mut(self.w).zip(self.data.chunks(self.w)).for_each(|(o, s)| f(s, o));
            return out;
        }
        out.data.par_chunks_mut(self.w).zip(self.data.par_chunks(self.w)).for_each(|(o, s)| f(s, o));
        out
    }
    /// Element-wise combination with another plane of the same size.
    pub fn zip_map(&self, other: &Plane, f: impl Fn(f32, f32) -> f32 + Sync) -> Plane {
        Plane { w: self.w, h: self.h, data: self.data.par_iter().zip(other.data.par_iter()).map(|(&a, &b)| f(a, b)).collect() }
    }
    pub fn map(&self, f: impl Fn(f32) -> f32 + Sync) -> Plane {
        Plane { w: self.w, h: self.h, data: self.data.par_iter().map(|&a| f(a)).collect() }
    }
}

/// Box mean of radius `r` along each row (window 2r+1, edge pixels repeated).
fn box_row(src: &[f32], dst: &mut [f32], r: usize) {
    let n = src.len();
    if n == 0 {
        return;
    }
    if r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    // Past the row the window only adds more copies of the edge pixels; the radius is clamped
    // so the index arithmetic below cannot overflow (the means are unchanged in practice).
    let r = r.min(MAX_BOX_RADIUS);
    let (last, ri) = (n - 1, r as i64);
    let get = |i: i64| src[i.clamp(0, last as i64) as usize];
    let norm = 1.0 / (2.0 * r as f64 + 1.0);
    // The first window, -r..=r: the edge pixels it repeats are counted, not visited, so the
    // work depends on the row length and not on the radius.
    let inside = r.min(last);
    let mut acc = (r as f64 + 1.0) * src[0] as f64 + src[1..=inside].iter().map(|v| *v as f64).sum::<f64>();
    // Only when the window actually repeats the last pixel: 0 * inf would be NaN otherwise.
    if r > inside {
        acc += (r - inside) as f64 * src[last] as f64;
    }
    for x in 0..n {
        dst[x] = (acc * norm) as f32;
        let xi = x as i64;
        acc += get(xi + ri + 1) as f64 - get(xi - ri) as f64;
    }
}

/// Largest box radius [`box_row`] uses (larger radii come from absurd blur amounts in a
/// project, such as a Mocha shape's feather).
const MAX_BOX_RADIUS: usize = 1 << 30;

/// Largest sigma [`box_radii`] spreads into boxes (see [`MAX_BOX_RADIUS`]).
const MAX_BOX_SIGMA: f64 = 1e8;

/// Separable box mean with radii `rx`, `ry` (edges repeated).
pub fn box_plane(p: &Plane, rx: usize, ry: usize) -> Plane {
    let mut cur = if rx > 0 { p.map_rows(|s, d| box_row(s, d, rx)) } else { p.clone() };
    if ry > 0 {
        cur = cur.transpose().map_rows(|s, d| box_row(s, d, ry)).transpose();
    }
    cur
}

/// Box radii for `n` passes approximating a Gaussian of `sigma`.
pub fn box_radii(sigma: f64, n: usize) -> Vec<usize> {
    if sigma.is_nan() || sigma <= 0.0 || n == 0 {
        return vec![0; n];
    }
    let sigma = sigma.min(MAX_BOX_SIGMA);
    let w_ideal = (12.0 * sigma * sigma / n as f64 + 1.0).sqrt();
    let mut wl = w_ideal.floor() as i64;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wu = wl + 2;
    let m_ideal = (12.0 * sigma * sigma - (n as i64 * wl * wl) as f64 - 4.0 * n as f64 * wl as f64 - 3.0 * n as f64) / (-4.0 * wl as f64 - 4.0);
    let m = m_ideal.round() as i64;
    (0..n as i64).map(|i| (((if i < m { wl } else { wu }) - 1) / 2).max(0) as usize).collect()
}

/// Approximate Gaussian blur of a plane (3 box passes per axis, edges repeated).
pub fn gauss_plane(p: &Plane, sigma_x: f64, sigma_y: f64) -> Plane {
    let mut cur = p.clone();
    if sigma_x > 0.05 {
        for r in box_radii(sigma_x, 3) {
            cur = cur.map_rows(|s, d| box_row(s, d, r));
        }
    }
    if sigma_y > 0.05 {
        let mut t = cur.transpose();
        for r in box_radii(sigma_y, 3) {
            t = t.map_rows(|s, d| box_row(s, d, r));
        }
        cur = t.transpose();
    }
    cur
}

/// Running min/max over a window of radius `r` (van Herk / Gil-Werman, O(1) per pixel; edges
/// repeated).
pub fn minmax_row(src: &[f32], dst: &mut [f32], r: usize, max: bool) {
    let n = src.len();
    if n == 0 {
        return;
    }
    if r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let k = 2 * r + 1;
    let len = n + 2 * r;
    let get = |i: usize| src[(i as isize - r as isize).clamp(0, n as isize - 1) as usize];
    let op = |a: f32, b: f32| if max { a.max(b) } else { a.min(b) };
    let mut g = vec![0.0f32; len];
    let mut hh = vec![0.0f32; len];
    for i in 0..len {
        let v = get(i);
        g[i] = if i % k == 0 { v } else { op(g[i - 1], v) };
    }
    for i in (0..len).rev() {
        let v = get(i);
        hh[i] = if i == len - 1 || (i + 1) % k == 0 { v } else { op(hh[i + 1], v) };
    }
    for x in 0..n {
        dst[x] = op(hh[x], g[x + k - 1]);
    }
}

/// Grey-scale erosion (`max = false`) or dilation (`max = true`) with a (2rx+1)×(2ry+1) box.
pub fn morph_plane(p: &Plane, rx: usize, ry: usize, max: bool) -> Plane {
    let mut cur = if rx > 0 { p.map_rows(|s, d| minmax_row(s, d, rx, max)) } else { p.clone() };
    if ry > 0 {
        cur = cur.transpose().map_rows(|s, d| minmax_row(s, d, ry, max)).transpose();
    }
    cur
}

/// Morphology with a fractional radius (linear blend between the two nearest integer radii).
pub fn morph_frac(p: &Plane, radius: f64, max: bool) -> Plane {
    if radius <= 0.0 {
        return p.clone();
    }
    let r0 = radius.floor() as usize;
    let t = (radius - r0 as f64) as f32;
    let a = morph_plane(p, r0, r0, max);
    if t < 1e-4 {
        return a;
    }
    let b = morph_plane(p, r0 + 1, r0 + 1, max);
    a.zip_map(&b, |x, y| x + (y - x) * t)
}

/// He et al. guided filter: smooth `p` while following edges of guide `g` (radius `r`, regulariser `eps`).
pub fn guided_filter(g: &Plane, p: &Plane, r: usize, eps: f32) -> Plane {
    let mean_g = box_plane(g, r, r);
    let mean_p = box_plane(p, r, r);
    let gp = g.zip_map(p, |a, b| a * b);
    let gg = g.map(|a| a * a);
    let corr_gp = box_plane(&gp, r, r);
    let corr_gg = box_plane(&gg, r, r);
    let n = g.data.len();
    let mut a = Plane::new(g.w, g.h);
    let mut b = Plane::new(g.w, g.h);
    a.data.par_iter_mut().zip(b.data.par_iter_mut()).enumerate().for_each(|(i, (av, bv))| {
        let var = corr_gg.data[i] - mean_g.data[i] * mean_g.data[i];
        let cov = corr_gp.data[i] - mean_g.data[i] * mean_p.data[i];
        *av = cov / (var + eps);
        *bv = mean_p.data[i] - *av * mean_g.data[i];
    });
    debug_assert_eq!(n, a.data.len());
    let ma = box_plane(&a, r, r);
    let mb = box_plane(&b, r, r);
    Plane { w: g.w, h: g.h, data: (0..n).into_par_iter().map(|i| ma.data[i] * g.data[i] + mb.data[i]).collect() }
}

/// Split an image into its four premultiplied channel planes.
pub fn split(img: &Image) -> [Plane; 4] {
    [0, 1, 2, 3].map(|c| Plane::from_image(img, |p| p[c]))
}

/// Join four planes into an image.
pub fn join(ch: &[Plane; 4]) -> Image {
    let (w, h) = (ch[0].w, ch[0].h);
    let mut img = Image::new(w as u32, h as u32);
    img.data.par_iter_mut().enumerate().for_each(|(i, px)| {
        *px = [ch[0].data[i], ch[1].data[i], ch[2].data[i], ch[3].data[i]];
    });
    img
}

/// Premultiplied → (straight colour, alpha).
#[inline]
pub fn unpremul(p: Px) -> ([f32; 3], f32) {
    let a = p[3];
    if a > 1e-6 { ([p[0] / a, p[1] / a, p[2] / a], a) } else { ([0.0; 3], a.max(0.0)) }
}

#[inline]
pub fn premul(c: [f32; 3], a: f32) -> Px {
    [c[0] * a, c[1] * a, c[2] * a, a]
}

#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t)]
}

#[inline]
pub fn lerp4(a: Px, b: Px, t: f32) -> Px {
    [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t), lerp(a[3], b[3], t)]
}

#[inline]
pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if (e1 - e0).abs() < 1e-9 {
        return if x < e0 { 0.0 } else { 1.0 };
    }
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub fn rgb3(c: [f32; 4]) -> [f32; 3] {
    [c[0], c[1], c[2]]
}

/// Channel sources used by Set Channels, Shift Channels, Set Matte, Displacement Map, …
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    Red,
    Green,
    Blue,
    Alpha,
    Luminance,
    Hue,
    Lightness,
    Saturation,
    Full,
    Half,
    Off,
}

/// Value of a channel source for a straight colour `c` with alpha `a`.
#[inline]
pub fn pick(src: Src, c: [f32; 3], a: f32) -> f32 {
    match src {
        Src::Red => c[0],
        Src::Green => c[1],
        Src::Blue => c[2],
        Src::Alpha => a,
        Src::Luminance => luminance(c[0], c[1], c[2]),
        Src::Hue => rgb_to_hsl(c[0], c[1], c[2]).0,
        Src::Lightness => rgb_to_hsl(c[0], c[1], c[2]).2,
        Src::Saturation => rgb_to_hsl(c[0], c[1], c[2]).1,
        Src::Full => 1.0,
        Src::Half => 0.5,
        Src::Off => 0.0,
    }
}

/// The common source list in AE order: Red, Green, Blue, Alpha, Luminance, Hue, Lightness,
/// Saturation, Full, Half, Off.
pub const SRC_ORDER: [Src; 11] =
    [Src::Red, Src::Green, Src::Blue, Src::Alpha, Src::Luminance, Src::Hue, Src::Lightness, Src::Saturation, Src::Full, Src::Half, Src::Off];
pub const SRC_NAMES: [&str; 11] = ["Red", "Green", "Blue", "Alpha", "Luminance", "Hue", "Lightness", "Saturation", "Full", "Half", "Off"];

pub fn src_at(i: u32) -> Src {
    SRC_ORDER[(i as usize).min(SRC_ORDER.len() - 1)]
}

/// Tiny deterministic RNG (xorshift*), for procedural generators.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03 | 1)
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform in [0, 1).
    pub fn f(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// Uniform in [-1, 1).
    pub fn s(&mut self) -> f64 {
        self.f() * 2.0 - 1.0
    }
}

/// Integer hash → [0, 1).
#[inline]
pub fn hash1(a: u32, b: u32, seed: u32) -> f32 {
    effectcraft_raster::hash_noise(a, b, seed)
}

/// Map every pixel with its coordinates (row-parallel).
pub fn map_xy(img: &mut Image, f: impl Fn(usize, usize, Px) -> Px + Sync) {
    img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            *px = f(x, y, *px);
        }
    });
}

/// Build a new image of size `w`×`h` from `f(x, y)` (row-parallel).
pub fn gen_image(w: u32, h: u32, f: impl Fn(usize, usize) -> Px + Sync) -> Image {
    let mut img = Image::new(w, h);
    map_xy(&mut img, |x, y, _| f(x, y));
    img
}

/// Replace the alpha of `img` with `new_a`, keeping straight colour. Pixels that were (nearly)
/// transparent take their colour from a small blur of the surroundings.
pub fn set_alpha(img: &mut Image, new_a: &Plane) {
    let needs_fill = img.data.par_iter().zip(new_a.data.par_iter()).any(|(p, &a)| p[3] <= 1e-4 && a > 1e-4);
    let fill = if needs_fill {
        let blurred = effectcraft_raster::gaussian_blur(img, 3.0, 3.0, true);
        Some(blurred)
    } else {
        None
    };
    img.data.par_iter_mut().zip(new_a.data.par_iter()).enumerate().for_each(|(i, (p, &na))| {
        let na = na.clamp(0.0, 1.0);
        let (c, a) = unpremul(*p);
        let c = if a > 1e-4 {
            c
        } else if let Some(f) = &fill {
            unpremul(f.data[i]).0
        } else {
            c
        };
        *p = premul(c, na);
    });
}

/// Normalised kernel-free resampling helper: sample an image with bilinear filtering, either
/// transparent or clamped outside.
#[inline]
pub fn sample(img: &Image, x: f64, y: f64, clamp: bool) -> Px {
    if clamp { img.sample_bilinear_clamped(x, y) } else { img.sample_bilinear(x, y) }
}

/// Inverse-mapped warp: each output pixel samples the source at `f(x, y)` (pixel centres +0.5).
pub fn remap(src: &Image, clamp: bool, f: impl Fn(f64, f64) -> Option<(f64, f64)> + Sync) -> Image {
    let mut out = Image::new(src.width, src.height);
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            *px = match f(x as f64 + 0.5, y as f64 + 0.5) {
                Some((sx, sy)) => sample(src, sx, sy, clamp),
                None => [0.0; 4],
            };
        }
    });
    out
}

/// [`remap`] with an optional Best Quality antialiasing pass: when `high`, every output pixel
/// averages a 2x2 grid of sub-pixel samples (premultiplied), which smooths the jagged edges of
/// steep warps. A pixel the warp leaves in place at its centre (a pinned edge, or outside the
/// warp) keeps its exact value, as with `high` off. With `high` off this is exactly [`remap`].
pub fn remap_q(src: &Image, clamp: bool, high: bool, f: impl Fn(f64, f64) -> Option<(f64, f64)> + Sync) -> Image {
    if !high {
        return remap(src, clamp, f);
    }
    let mut out = Image::new(src.width, src.height);
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (cx, cy) = (x as f64 + 0.5, y as f64 + 0.5);
            if let Some((sx, sy)) = f(cx, cy)
                && (sx - cx).abs() < 1e-9
                && (sy - cy).abs() < 1e-9
            {
                *px = src.get(x as i64, y as i64);
                continue;
            }
            let mut acc = [0.0f32; 4];
            for (ox, oy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                if let Some((sx, sy)) = f(x as f64 + ox, y as f64 + oy) {
                    // Pixels the warp leaves alone keep their exact value.
                    let (px_x, px_y) = (x as f64 + ox, y as f64 + oy);
                    let (sx, sy) = if (sx - px_x).abs() < 1e-9 && (sy - px_y).abs() < 1e-9 { (x as f64 + 0.5, y as f64 + 0.5) } else { (sx, sy) };
                    let s = sample(src, sx, sy, clamp);
                    for (a, v) in acc.iter_mut().zip(s) {
                        *a += v * 0.25;
                    }
                }
            }
            *px = acc;
        }
    });
    out
}

/// The comp's first light as an effect with its own light settings uses it (buffer pixels).
#[derive(Clone, Copy, Debug)]
pub struct AeLight {
    /// Colour x intensity.
    pub color: [f32; 3],
    /// A point or spot light (else parallel).
    pub point: bool,
    /// Position in buffer pixels.
    pub pos: (f64, f64),
    /// Height above the layer plane in buffer pixels.
    pub height_px: f64,
    /// Unit vector towards a parallel light (x, y in the image plane, z out of it).
    pub to_light: [f64; 3],
}

/// Where an effect with a `Using` popup (Effect Light / AE Lights) takes its light from.
pub enum LightSource {
    /// The effect's own light controls.
    Effect,
    /// The comp's first light; `None` when the comp has none (the effect is unlit).
    Comp(Option<AeLight>),
}

/// Resolve the light source selected by the popup `using_id` (1 = AE Lights).
pub fn light_source(ctx: &crate::EffectCtx, b: &crate::Buf, using_id: &str) -> LightSource {
    if ctx.params.e(using_id) != 1 {
        return LightSource::Effect;
    }
    let light = ctx.env.host.and_then(|h| h.comp_scene()).and_then(|sc| sc.light).filter(|l| l.kind < 2);
    LightSource::Comp(light.map(|l| {
        let n = (l.dir[0] * l.dir[0] + l.dir[1] * l.dir[1] + l.dir[2] * l.dir[2]).sqrt().max(1e-9);
        AeLight {
            color: l.color,
            point: l.kind == 1,
            pos: (l.pos[0] * b.scale + b.offset[0], l.pos[1] * b.scale + b.offset[1]),
            height_px: -l.pos[2] * b.scale,
            to_light: [-l.dir[0] / n, -l.dir[1] / n, l.dir[2] / n],
        }
    }))
}

/// Layer rectangle in buffer pixels: (x0, y0, width, height).
pub fn layer_rect(ctx: &crate::EffectCtx, b: &crate::Buf) -> (f64, f64, f64, f64) {
    layer_rect_at(ctx, b.offset, b.scale)
}

/// [`layer_rect`] in the pixels of a buffer with `offset` and `scale` (see [`crate::Buf`];
/// GPU buffers): the layer bounds start at effect-space (0, 0).
pub fn layer_rect_at(ctx: &crate::EffectCtx, offset: [f64; 2], scale: f64) -> (f64, f64, f64, f64) {
    (offset[0], offset[1], ctx.layer_size[0] * scale, ctx.layer_size[1] * scale)
}

/// Transparent pixels to add on every side ([`crate::Buf::pad`]) of a buffer `size` pixels big,
/// with `offset` and `scale`, so it covers the whole layer rectangle (at most 4096). A text or
/// shape layer's buffer only surrounds its content, but its layer bounds are comp-sized (see
/// the renderer's `effect_bounds`): an effect that fills the layer, such as CC Tiler, fills
/// those as in After Effects (#659).
pub fn layer_cover_pad(ctx: &crate::EffectCtx, size: [u32; 2], offset: [f64; 2], scale: f64) -> u32 {
    let (x0, y0, w, h) = layer_rect_at(ctx, offset, scale);
    let need = [-x0, -y0, x0 + w - f64::from(size[0]), y0 + h - f64::from(size[1])].into_iter().fold(0.0, f64::max);
    need.ceil().min(4096.0) as u32
}

/// Resample another layer (a layer parameter) into `b`'s pixel grid. With `stretch` the other
/// layer is scaled to this layer's size ("Stretch to Fit"); otherwise it is centred.
pub fn fit_layer(ctx: &crate::EffectCtx, b: &crate::Buf, other: &crate::LayerPixels, stretch: bool) -> Image {
    let ls = ctx.layer_size;
    let os = other.size;
    let (sx, sy) = if stretch && ls[0] > 0.0 && ls[1] > 0.0 { (os[0] / ls[0], os[1] / ls[1]) } else { (1.0, 1.0) };
    let (dx, dy) = if stretch { (0.0, 0.0) } else { ((os[0] - ls[0]) * 0.5, (os[1] - ls[1]) * 0.5) };
    let inv = 1.0 / b.scale.max(1e-9);
    gen_image(b.img.width, b.img.height, |x, y| {
        let px = (x as f64 + 0.5 - b.offset[0]) * inv;
        let py = (y as f64 + 0.5 - b.offset[1]) * inv;
        let qx = px * sx + dx;
        let qy = py * sy + dy;
        other.buf.img.sample_bilinear(qx * other.buf.scale + other.buf.offset[0], qy * other.buf.scale + other.buf.offset[1])
    })
}

/// Resample a buffer into another buffer's pixel grid without stretching its layer space.
/// Used to composite the pre-effect image after earlier effects expand or shift the bounds.
pub fn fit_buffer(source: &crate::Buf, width: u32, height: u32, offset: [f64; 2], scale: f64) -> Image {
    let inv = 1.0 / scale.max(1e-9);
    gen_image(width, height, |x, y| {
        let sx = (x as f64 + 0.5 - offset[0]) * inv * source.scale + source.offset[0];
        let sy = (y as f64 + 0.5 - offset[1]) * inv * source.scale + source.offset[1];
        source.img.sample_bilinear(sx, sy)
    })
}

/// The layer chosen in layer parameter `id` fitted to `b` (see [`fit_layer`]), or a copy of
/// `b`'s own pixels when none is chosen / available (After Effects' "self" behaviour).
pub fn layer_or_self(ctx: &crate::EffectCtx, b: &crate::Buf, id: &str, masks_and_effects: bool, stretch: bool) -> Image {
    match ctx.layer_param(id, masks_and_effects) {
        Some(o) => fit_layer(ctx, b, &o, stretch),
        None => b.img.clone(),
    }
}

/// A stable hash of an effect instance's evaluated parameters, seed, layer size and buffer
/// scale (cache key for simulations).
pub fn params_key(ctx: &crate::EffectCtx, b: &crate::Buf, salt: u64) -> u64 {
    params_key_except(ctx, b, salt, &[])
}

/// Whether a flattened parameter is one of the paths in `skip`.
///
/// [`crate::flatten_params`] gives a grouped parameter both its canonical path (for example
/// `producer/position`) and a positional alias (for example `#1/position`). The aliases carry
/// the same value, so skipping only the canonical path would still let the current producer
/// position change a simulation key. Group metadata maps each alias back to its canonical path.
fn skipped_param(ctx: &crate::EffectCtx, id: &str, skip: &[&str]) -> bool {
    if skip.iter().any(|s| id.starts_with(s)) {
        return true;
    }
    if !id.contains('#') {
        return false;
    }
    let mut canonical = String::new();
    let mut prefix = String::new();
    for part in id.split('/') {
        let group = part.strip_prefix('#').filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).and_then(|_| {
            let metadata = format!("{prefix}{part}/@match");
            match ctx.params.values.get(&metadata) {
                Some(crate::Value::Str(group)) => Some(group.as_str()),
                _ => None,
            }
        });
        canonical.push_str(group.unwrap_or(part));
        canonical.push('/');
        prefix.push_str(part);
        prefix.push('/');
    }
    canonical.pop();
    skip.iter().any(|s| canonical.starts_with(s))
}

/// [`params_key`] without the parameters whose ids start with one of `skip` (ones that only
/// change how the simulation is viewed, so animating them doesn't restart it).
pub fn params_key_except(ctx: &crate::EffectCtx, b: &crate::Buf, salt: u64, skip: &[&str]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut keys: Vec<&String> = ctx.params.values.keys().filter(|k| !skipped_param(ctx, k, skip)).collect();
    keys.sort();
    for k in keys {
        k.hash(&mut h);
        format!("{:?}", ctx.params.values[k]).hash(&mut h);
    }
    ctx.seed.hash(&mut h);
    ctx.layer_size[0].to_bits().hash(&mut h);
    ctx.layer_size[1].to_bits().hash(&mut h);
    b.scale.to_bits().hash(&mut h);
    salt.hash(&mut h);
    h.finish()
}

/// Checkpointed, deterministic, time-seekable simulation cache.
///
/// A simulation is a state advanced in fixed steps from layer time 0. [`SimCache::run`] returns
/// the state after `target` steps, starting from the nearest cached checkpoint at or before it
/// (so scrubbing forward is incremental and seeking anywhere gives the same answer as
/// simulating from scratch). Entries are keyed by [`params_key`]; the least recently used key
/// is evicted beyond `cap` keys.
pub struct SimCache<S> {
    inner: std::sync::Mutex<Vec<SimEntry<S>>>,
    cap: usize,
}

struct SimEntry<S> {
    key: u64,
    used: u64,
    checkpoints: Vec<(u64, std::sync::Arc<S>)>,
}

/// Checkpoint every this many steps.
pub const SIM_CHECKPOINT: u64 = 15;

/// Most steps a simulation runs: three hours of layer time at 60 steps per second. The layer
/// time comes from the project (start time, stretch), so without a limit a tiny file could ask
/// for years of steps; past this the state stays where it is.
pub const MAX_SIM_STEPS: u64 = 60 * 60 * 60 * 3;

/// Most checkpoints kept per simulation (and made by one run, which spaces them further apart
/// as it goes).
const MAX_SIM_CHECKPOINTS: usize = 256;

impl<S: Clone> SimCache<S> {
    pub const fn new(cap: usize) -> SimCache<S> {
        SimCache { inner: std::sync::Mutex::new(Vec::new()), cap }
    }

    /// State after `target` steps (at most [`MAX_SIM_STEPS`]). `init` builds step 0;
    /// `step(state, i)` advances from step `i` to `i + 1`.
    pub fn run(&self, key: u64, target: u64, init: impl FnOnce() -> S, step: impl FnMut(&mut S, u64)) -> std::sync::Arc<S> {
        self.run_where(key, target, init, step, |_, _| true)
    }

    /// [`SimCache::run`] for a simulation whose steps also depend on inputs outside `key` (a
    /// parameter's values over time): a checkpoint after `s` steps is only resumed from when
    /// `valid(s, state)` says it was reached with the same inputs. Fresh checkpoints replace
    /// those at the same step.
    pub fn run_where(
        &self,
        key: u64,
        target: u64,
        init: impl FnOnce() -> S,
        mut step: impl FnMut(&mut S, u64),
        valid: impl Fn(u64, &S) -> bool,
    ) -> std::sync::Arc<S> {
        use std::sync::Arc;
        let target = target.min(MAX_SIM_STEPS);
        let start = {
            let mut g = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let tick = g.iter().map(|e| e.used).max().unwrap_or(0) + 1;
            g.iter_mut().find(|e| e.key == key).and_then(|e| {
                e.used = tick;
                e.checkpoints.iter().filter(|(s, st)| *s <= target && valid(*s, st)).max_by_key(|(s, _)| *s).map(|(s, st)| (*s, st.clone()))
            })
        };
        let had_start = start.is_some();
        let (mut i, mut st) = match start {
            Some((s, st)) if s == target => return st,
            Some((s, st)) => (s, (*st).clone()),
            None => (0, init()),
        };
        let mut fresh: Vec<(u64, Arc<S>)> = Vec::new();
        if !had_start {
            fresh.push((0, Arc::new(st.clone())));
        }
        let mut every = SIM_CHECKPOINT;
        while i < target {
            step(&mut st, i);
            i += 1;
            if i % every == 0 && i != target {
                fresh.push((i, Arc::new(st.clone())));
                // A long run keeps a bounded number of states: spread them twice as far apart.
                if fresh.len() > MAX_SIM_CHECKPOINTS {
                    every = every.saturating_mul(2);
                    fresh.retain(|(s, _)| s % every == 0);
                }
            }
        }
        let out = Arc::new(st);
        fresh.push((target, out.clone()));
        let mut g = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let tick = g.iter().map(|e| e.used).max().unwrap_or(0) + 1;
        let idx = match g.iter().position(|e| e.key == key) {
            Some(ix) => ix,
            None => {
                if g.len() >= self.cap.max(1) {
                    let old = g.iter().enumerate().min_by_key(|(_, e)| e.used).map(|(ix, _)| ix).unwrap_or(0);
                    g.remove(old);
                }
                g.push(SimEntry { key, used: tick, checkpoints: Vec::new() });
                g.len() - 1
            }
        };
        let e = &mut g[idx];
        e.used = tick;
        // Fresh checkpoints replace those at the same step (one pass, not one per checkpoint).
        let steps: std::collections::HashSet<u64> = fresh.iter().map(|(s, _)| *s).collect();
        e.checkpoints.retain(|(c, _)| !steps.contains(c));
        e.checkpoints.extend(fresh);
        // Keep memory bounded: drop unaligned (exact-target) checkpoints first, then thin. The
        // state just asked for keeps its slot, so asking for it again is answered from the cache.
        if e.checkpoints.len() > MAX_SIM_CHECKPOINTS {
            e.checkpoints.retain(|(s, _)| s % SIM_CHECKPOINT == 0 && *s != target);
            e.checkpoints.sort_by_key(|(s, _)| *s);
            // Drop only the excess, evenly spaced, so the rest keep their seek distance.
            let (len, excess) = (e.checkpoints.len(), (e.checkpoints.len() + 1).saturating_sub(MAX_SIM_CHECKPOINTS));
            let mut i = 0;
            e.checkpoints.retain(|_| {
                i += 1;
                (i * excess) / len == ((i - 1) * excess) / len
            });
            e.checkpoints.push((target, out.clone()));
        }
        out
    }
}

/// 1D squared-distance transform of sampled function `f` (Felzenszwalb & Huttenlocher 2012;
/// `f` is 0 at sites and +∞ elsewhere).
fn sq_dt_1d(f: &[f64], out: &mut [f64]) {
    let n = f.len();
    let sites: Vec<usize> = (0..n).filter(|&i| f[i].is_finite()).collect();
    if sites.is_empty() {
        out.iter_mut().for_each(|o| *o = f64::INFINITY);
        return;
    }
    let mut v = vec![0usize; sites.len()];
    let mut z = vec![0f64; sites.len() + 1];
    let mut k = 0usize;
    v[0] = sites[0];
    z[0] = f64::NEG_INFINITY;
    z[1] = f64::INFINITY;
    let s_of = |q: usize, p: usize| ((f[q] + (q * q) as f64) - (f[p] + (p * p) as f64)) / (2.0 * q as f64 - 2.0 * p as f64);
    for &q in &sites[1..] {
        let mut s = s_of(q, v[k]);
        while s <= z[k] {
            k -= 1;
            s = s_of(q, v[k]);
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f64::INFINITY;
    }
    k = 0;
    for (q, o) in out.iter_mut().enumerate() {
        while z[k + 1] < q as f64 {
            k += 1;
        }
        let d = q as f64 - v[k] as f64;
        *o = d * d + f[v[k]];
    }
}

/// Euclidean distance from every pixel to the nearest `true` pixel of `mask` (`w`×`h`),
/// infinite when there is none.
pub fn distance_transform(mask: &[bool], w: usize, h: usize) -> Vec<f32> {
    let mut g: Vec<f64> = mask.iter().map(|&m| if m { 0.0 } else { f64::INFINITY }).collect();
    // Columns, then rows.
    let cols: Vec<Vec<f64>> = (0..w)
        .into_par_iter()
        .map(|x| {
            let f: Vec<f64> = (0..h).map(|y| g[y * w + x]).collect();
            let mut o = vec![0.0; h];
            sq_dt_1d(&f, &mut o);
            o
        })
        .collect();
    for (x, col) in cols.iter().enumerate() {
        for y in 0..h {
            g[y * w + x] = col[y];
        }
    }
    g.par_chunks_mut(w.max(1)).for_each(|row| {
        let f = row.to_vec();
        sq_dt_1d(&f, row);
    });
    g.iter().map(|&d| d.sqrt() as f32).collect()
}

/// Signed distance to the boundary of the `inside` region: negative inside, positive outside
/// (pixel centres; ±0.5 at the boundary).
pub fn signed_distance(inside: &[bool], w: usize, h: usize) -> Plane {
    let outside: Vec<bool> = inside.iter().map(|v| !v).collect();
    let to_in = distance_transform(inside, w, h);
    let to_out = distance_transform(&outside, w, h);
    Plane { w, h, data: to_in.iter().zip(&to_out).map(|(a, b)| if *a > 0.0 { a - 0.5 } else { -(b - 0.5) }).collect() }
}

/// Point-in-polygon (even-odd) for a closed polyline.
pub fn point_in_poly(pts: &[[f64; 2]], x: f64, y: f64) -> bool {
    let n = pts.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (pts[i], pts[j]);
        if (a[1] > y) != (b[1] > y) && x < (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0] {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Like `point_in_poly` at a fixed y, queried in nondecreasing x order.
/// Reuse the crossing storage across rows, including both subpixel rows of Fill.
pub(crate) fn poly_scanline<'a>(pts: &[[f64; 2]], y: f64, crossings: &'a mut Vec<f64>) -> impl FnMut(f64) -> bool + 'a {
    crossings.clear();
    if pts.len() >= 3 {
        let mut b = pts[pts.len() - 1];
        for &a in pts {
            if (a[1] > y) != (b[1] > y) {
                let x = (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0];
                // A NaN crossing never satisfies the strict ray test.
                if !x.is_nan() {
                    crossings.push(x);
                }
            }
            b = a;
        }
    }
    crossings.sort_unstable_by(f64::total_cmp);
    let mut right = crossings.as_slice();
    move |x| {
        while right.first().is_some_and(|&edge| edge <= x) {
            right = &right[1..];
        }
        !x.is_nan() && right.len() % 2 == 1
    }
}

/// Binary coverage of a layer-space polygon at buffer pixel centres.
pub(crate) fn polygon_plane(b: &Buf, points: &[[f64; 2]], inverted: bool) -> Plane {
    let w = b.img.width as usize;
    let mut plane = Plane::new(w, b.img.height as usize);
    let inv = 1.0 / b.scale.max(1e-9);
    plane.data.par_chunks_mut(w.max(1)).enumerate().for_each_init(Vec::new, |crossings, (y, row)| {
        let ly = (y as f64 + 0.5 - b.offset[1]) * inv;
        let mut inside = poly_scanline(points, ly, crossings);
        for (x, v) in row.iter_mut().enumerate() {
            let lx = (x as f64 + 0.5 - b.offset[0]) * inv;
            *v = if inside(lx) != inverted { 1.0 } else { 0.0 };
        }
    });
    plane
}

/// Distance from a point to a polyline (closed adds the last→first segment).
pub fn dist_to_poly(pts: &[[f64; 2]], closed: bool, x: f64, y: f64) -> f64 {
    let n = pts.len();
    if n == 0 {
        return f64::INFINITY;
    }
    if n == 1 {
        return ((pts[0][0] - x).powi(2) + (pts[0][1] - y).powi(2)).sqrt();
    }
    let segs = if closed { n } else { n - 1 };
    let mut best = f64::INFINITY;
    for i in 0..segs {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l2 = dx * dx + dy * dy;
        let t = if l2 > 0.0 { (((x - a[0]) * dx + (y - a[1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
        let (px, py) = (a[0] + dx * t, a[1] + dy * t);
        best = best.min((px - x).powi(2) + (py - y).powi(2));
    }
    best.sqrt()
}

/// Total length of a polyline.
pub fn poly_length(pts: &[[f64; 2]], closed: bool) -> f64 {
    let n = pts.len();
    if n < 2 {
        return 0.0;
    }
    let segs = if closed { n } else { n - 1 };
    (0..segs)
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
        })
        .sum()
}

/// Point and unit tangent at arc length `s` along a polyline.
pub fn poly_point_at(pts: &[[f64; 2]], closed: bool, s: f64) -> ([f64; 2], [f64; 2]) {
    let n = pts.len();
    if n == 0 {
        return ([0.0; 2], [1.0, 0.0]);
    }
    if n == 1 {
        return (pts[0], [1.0, 0.0]);
    }
    let segs = if closed { n } else { n - 1 };
    let mut rem = s.max(0.0);
    for i in 0..segs {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        let l = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        if rem <= l || i == segs - 1 {
            let t = if l > 0.0 { (rem / l).min(1.0) } else { 0.0 };
            let d = if l > 0.0 { [(b[0] - a[0]) / l, (b[1] - a[1]) / l] } else { [1.0, 0.0] };
            return ([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t], d);
        }
        rem -= l;
    }
    (pts[n - 1], [1.0, 0.0])
}

/// Premultiplied "over": `src` on top of `dst`.
#[inline]
pub(crate) fn over(dst: Px, src: Px) -> Px {
    let k = 1.0 - src[3];
    [src[0] + dst[0] * k, src[1] + dst[1] * k, src[2] + dst[2] * k, src[3] + dst[3] * k]
}

pub(crate) fn norm3(v: [f64; 3]) -> [f64; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-12);
    [v[0] / l, v[1] / l, v[2] / l]
}

pub(crate) fn dims_xy(dim: u32) -> (f64, f64) {
    match dim {
        1 => (1.0, 0.0),
        2 => (0.0, 1.0),
        _ => (1.0, 1.0),
    }
}

pub(crate) fn passthrough(_: &EffectCtx, b: Buf) -> Buf {
    b
}

pub(crate) fn hidden(ids: &mut Ids, m: &str, v: Value) -> Property {
    let mut p = ids.prop(m, m, v).with_ui(ParamUi::Hidden);
    p.static_only = true;
    p
}

pub(crate) fn fnv(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= *b as u64;
        *h = h.wrapping_mul(0x0100_0000_01b3);
    }
}

pub(crate) type JsonCache<T> = std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, std::sync::Arc<T>>>>;

pub(crate) fn parsed<T>(cache: &JsonCache<T>, j: &str, cap: usize, parse: impl FnOnce(&str) -> Option<T>) -> Option<std::sync::Arc<T>> {
    let mut h = 0xcbf2_9ce4_8422_2325;
    fnv(&mut h, j.as_bytes());
    let c = cache.get_or_init(Default::default);
    if let Some(d) = c.lock().unwrap_or_else(|e| e.into_inner()).get(&h) {
        return Some(d.clone());
    }
    let d = std::sync::Arc::new(parse(j)?);
    let mut m = c.lock().unwrap_or_else(|e| e.into_inner());
    if m.len() > cap {
        m.clear();
    }
    m.insert(h, d.clone());
    Some(d)
}

pub(crate) fn f(params: &Params, id: &str) -> f64 {
    param(params, id).map(Value::as_f64).unwrap_or(0.0)
}
pub(crate) fn e(params: &Params, id: &str) -> u32 {
    param(params, id).map(Value::as_enum).unwrap_or(0)
}
pub(crate) fn b(params: &Params, id: &str) -> bool {
    param(params, id).map(Value::as_bool).unwrap_or(false)
}
pub(crate) fn s<'a>(params: &'a Params, id: &str) -> &'a str {
    match param(params, id) {
        Some(Value::Str(s)) => s,
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_cache_is_seek_consistent() {
        static C: SimCache<u64> = SimCache::new(2);
        let step = |s: &mut u64, i: u64| *s = s.wrapping_mul(6364136223846793005).wrapping_add(i);
        let direct = *C.run(1, 100, || 7, step);
        let fresh: SimCache<u64> = SimCache::new(2);
        let a = *fresh.run(1, 40, || 7, step);
        let b = *fresh.run(1, 100, || 7, step);
        let c = *fresh.run(1, 40, || 7, step);
        let d = *fresh.run(1, 77, || 7, step);
        let e = *C.run(1, 77, || 7, step);
        assert_eq!(b, direct);
        assert_eq!(a, c);
        assert_eq!(d, e);
    }

    /// Layer time from a project cannot run a simulation without end, and a long run keeps a
    /// bounded number of checkpoints that still give the same answer when seeking.
    #[test]
    fn sim_cache_bounds_steps_and_checkpoints() {
        let c: SimCache<u64> = SimCache::new(2);
        let count = |s: &mut u64, _: u64| *s += 1;
        assert_eq!(*c.run(1, u64::MAX, || 0, count), MAX_SIM_STEPS);
        let n = c.inner.lock().map(|g| g.iter().map(|e| e.checkpoints.len()).max().unwrap_or(0)).unwrap_or(0);
        assert!(n <= MAX_SIM_CHECKPOINTS + 1, "{n} checkpoints");
        let fresh: SimCache<u64> = SimCache::new(2);
        let step = |s: &mut u64, i: u64| *s = s.wrapping_mul(6364136223846793005).wrapping_add(i);
        let far = *fresh.run(1, 100_000, || 7, step);
        let mid = *fresh.run(1, 54_321, || 7, step);
        let again: SimCache<u64> = SimCache::new(2);
        assert_eq!(*again.run(1, 54_321, || 7, step), mid);
        assert_eq!(*again.run(1, 100_000, || 7, step), far);
    }

    /// A request that leaves the cache over its checkpoint cap still finds its own state there.
    #[test]
    fn sim_cache_keeps_the_requested_state_when_trimming() {
        let c: SimCache<u64> = SimCache::new(2);
        let steps = std::cell::Cell::new(0u64);
        let count = |s: &mut u64, _: u64| {
            steps.set(steps.get() + 1);
            *s += 1;
        };
        let target = SIM_CHECKPOINT * (MAX_SIM_CHECKPOINTS as u64 - 1) + SIM_CHECKPOINT - 1;
        assert_eq!(*c.run(1, target, || 0, count), target);
        let n = c.inner.lock().map(|g| g.iter().map(|e| e.checkpoints.len()).max().unwrap_or(0)).unwrap_or(0);
        assert!(n <= MAX_SIM_CHECKPOINTS, "{n} checkpoints");
        steps.set(0);
        assert_eq!(*c.run(1, target, || 0, count), target);
        assert_eq!(steps.get(), 0, "the second request is answered from the cache");
        // Only the excess is dropped: the other aligned checkpoints stay.
        let kept = c.inner.lock().map(|g| g[0].checkpoints.len()).unwrap_or(0);
        assert_eq!(kept, MAX_SIM_CHECKPOINTS, "trimmed to the cap, not halved");
    }

    #[test]
    fn polygon_plane_matches_layer_space_point_tests() {
        let b = Buf { img: Image::new(17, 9), scale: 0.75, offset: [-1.0, 2.0] };
        let points = [[2.0, -2.0], [20.0, 6.0], [2.0, 6.0], [20.0, -2.0], [f64::NAN, 1.0]];
        for n in 0..=points.len() {
            for inverted in [false, true] {
                let plane = polygon_plane(&b, &points[..n], inverted);
                for (i, &v) in plane.data.iter().enumerate() {
                    let x = ((i % plane.w) as f64 + 0.5 - b.offset[0]) * (1.0 / b.scale);
                    let y = ((i / plane.w) as f64 + 0.5 - b.offset[1]) * (1.0 / b.scale);
                    assert_eq!(v == 1.0, point_in_poly(&points[..n], x, y) != inverted);
                }
            }
        }
    }

    #[test]
    fn poly_helpers() {
        let sq = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        assert!(point_in_poly(&sq, 5.0, 5.0));
        assert!(!point_in_poly(&sq, 15.0, 5.0));
        assert!((poly_length(&sq, true) - 40.0).abs() < 1e-9);
        assert!((dist_to_poly(&sq, true, 5.0, 5.0) - 5.0).abs() < 1e-9);
        let (pt, _) = poly_point_at(&sq, true, 15.0);
        assert!((pt[0] - 10.0).abs() < 1e-9 && (pt[1] - 5.0).abs() < 1e-9);
    }

    #[test]
    fn minmax_matches_brute_force() {
        let src: Vec<f32> = (0..37).map(|i| ((i * 7919) % 31) as f32).collect();
        for r in 0..5 {
            let mut d = vec![0.0; src.len()];
            minmax_row(&src, &mut d, r, false);
            for x in 0..src.len() {
                let lo = x.saturating_sub(r);
                let hi = (x + r).min(src.len() - 1);
                let m = src[lo..=hi].iter().cloned().fold(f32::INFINITY, f32::min);
                assert_eq!(d[x], m, "r={r} x={x}");
            }
        }
    }

    #[test]
    fn gauss_plane_preserves_constant() {
        let p = Plane { w: 20, h: 10, data: vec![0.25; 200] };
        let g = gauss_plane(&p, 3.0, 2.0);
        assert!(g.data.iter().all(|v| (v - 0.25).abs() < 1e-5));
    }

    #[test]
    fn guided_filter_keeps_constant() {
        let g = Plane { w: 16, h: 16, data: (0..256).map(|i| (i % 16) as f32 / 16.0).collect() };
        let p = Plane { w: 16, h: 16, data: vec![0.7; 256] };
        let o = guided_filter(&g, &p, 2, 1e-3);
        assert!(o.data.iter().all(|v| (v - 0.7).abs() < 1e-3));
    }

    /// The box mean counts repeated edge pixels instead of visiting them: the same means as a
    /// direct sum, and a huge radius (a Mocha feather of 1e300) costs a row's worth of work.
    #[test]
    fn box_row_matches_a_direct_sum_and_bounds_the_radius() {
        let src = [1.0f32, 2.0, 3.0, 5.0, 8.0];
        for r in [0usize, 1, 2, 4, 5, 9, 40] {
            let mut dst = [0.0f32; 5];
            box_row(&src, &mut dst, r);
            for (x, d) in dst.iter().enumerate() {
                let ri = r as i64;
                let sum: f64 = (x as i64 - ri..=x as i64 + ri).map(|i| src[i.clamp(0, 4) as usize] as f64).sum();
                let want = (sum / (2 * r + 1) as f64) as f32;
                assert!((d - want).abs() < 1e-5, "r={r} x={x}: {d} vs {want}");
            }
        }
        // An infinite last pixel inside the window still yields a finite first mean.
        let mut inf = [0.0f32; 3];
        box_row(&[1.0, 2.0, f32::INFINITY], &mut inf, 1);
        assert!((inf[0] - 4.0 / 3.0).abs() < 1e-6, "{inf:?}");
        let mut one = [0.0f32];
        box_row(&[0.25], &mut one, usize::MAX);
        assert!((one[0] - 0.25).abs() < 1e-6);
        let mut dst = [0.0f32; 5];
        box_row(&src, &mut dst, usize::MAX);
        assert!(dst.iter().all(|v| v.is_finite() && (1.0..=8.0).contains(v)), "{dst:?}");
        for sigma in [1e300, f64::MAX, f64::INFINITY, f64::NAN, -1.0] {
            assert_eq!(box_radii(sigma, 3).len(), 3);
        }
        let p = Plane { w: 4, h: 3, data: vec![0.5; 12] };
        let g = gauss_plane(&p, 1e300, 1e300);
        assert!(g.data.iter().all(|v| (v - 0.5).abs() < 1e-4), "{:?}", g.data);
    }
}
