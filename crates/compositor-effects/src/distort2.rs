//! Distort effects, batch 2: Turbulent Displace, Displacement Map (self as map), Optics
//! Compensation, Magnify, Mesh Warp, Bezier Warp, Two-Point Bend, Lens Distortion, Page Curl, Scaled Tiles,
//! Tile Grid.
//!
//! Mesh Warp and Bezier Warp share a grid rasteriser: a (nx+1)×(ny+1) grid of destination points
//! and matching source points is split into triangles, bucketed per output row and filled
//! row-parallel with inverse barycentric sampling.
//!
//! Mesh Warp's distortion mesh is stored in the hidden string parameter `mesh`: whitespace (or
//! `;`) separated `dx,dy` pairs, row-major over the (rows+1)×(columns+1) vertices, giving each
//! vertex's offset in layer pixels. An empty string (or one with the wrong count) is the
//! undistorted mesh.

use std::f64::consts::{FRAC_PI_2, PI};

use effectcraft_color::{BlendMode, blend_pixel};
use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use effectcraft_raster::{Image, Px};
use rayon::prelude::*;

use crate::distort::spec;
use crate::generate::value_noise_linear_z;
use crate::util::{SRC_NAMES, Src, fit_layer, layer_cover_pad, layer_rect, lerp4, map_xy, pick, premul, remap, rgb3, smoothstep, src_at, unpremul};
use crate::{Buf, EffectCtx, EffectSpec, col, num, p, popup, pt, slider};

fn pct(max: f64) -> ParamUi {
    slider(0.0, max, 0.0, max.min(100.0), 1)
}

// Turbulent Displace

/// Fractional-octave fBm of value noise in 0..1. Evolution (`z`) is linear: with the eased z of
/// plain value noise a few degrees of Evolution barely moved the pattern (#943).
fn fbm(u: f64, v: f64, z: f64, seed: u32, octaves: f64, falloff: f32) -> f32 {
    let n = octaves.ceil().max(1.0) as usize;
    let frac = (octaves - octaves.floor()) as f32;
    let (mut sum, mut norm, mut amp, mut f) = (0.0f32, 0.0f32, 1.0f32, 1.0f32);
    for o in 0..n {
        let w = if o + 1 == n && frac > 0.0 { frac } else { 1.0 };
        sum += value_noise_linear_z(u as f32 * f, v as f32 * f, z as f32 + o as f32 * 5.17, seed.wrapping_add(o as u32 * 101)) * amp * w;
        norm += amp * w;
        amp *= falloff;
        f *= 2.0;
    }
    sum / norm.max(1e-6)
}

const TURBULENT_KINDS: [&str; 9] = [
    "Turbulent",
    "Bulge",
    "Twist",
    "Turbulent Smoother",
    "Bulge Smoother",
    "Twist Smoother",
    "Vertical Displacement",
    "Horizontal Displacement",
    "Cross Displacement",
];
/// Turbulent Displace's Pinning options. The Locked variants also keep every displaced
/// sample inside the layer (no edge pixels pulled in from outside) and ease the pinning over a
/// wider band, so the pinned edges and their neighbourhood stay put.
const TURBULENT_PINNING: [&str; 15] = [
    "None",
    "Pin All",
    "Pin Horizontal",
    "Pin Vertical",
    "Pin Left",
    "Pin Top",
    "Pin Right",
    "Pin Bottom",
    "Pin All Locked",
    "Pin Horizontal Locked",
    "Pin Vertical Locked",
    "Pin Left Locked",
    "Pin Top Locked",
    "Pin Right Locked",
    "Pin Bottom Locked",
];

/// The largest Amount, in buffer pixels, Turbulent Displace displaces by: 2^24, exact in f32.
/// Only an expression gets past the -10000..10000 hard range. At this bound nearly every sample
/// already lands far outside any buffer, and the padding and the CPU and GPU samplers' integer
/// pixel positions (the gradient kinds move up to 2.5 × Amount) stay in range.
const TURBULENT_MAX_AMOUNT_PX: f64 = 16_777_216.0;

/// Turbulent Displace's Amount at `scale`, in buffer pixels, bounded to
/// ±[`TURBULENT_MAX_AMOUNT_PX`]; `None` when nothing moves (zero, or not a number). Shared with
/// the GPU path.
pub fn turbulent_amount_px(ctx: &EffectCtx, scale: f64) -> Option<f64> {
    let amount = ctx.params.f("amount") * scale;
    (amount.abs() >= 1e-9).then(|| amount.clamp(-TURBULENT_MAX_AMOUNT_PX, TURBULENT_MAX_AMOUNT_PX))
}

fn turbulent_displace(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let Some(amount) = turbulent_amount_px(ctx, b.scale) else {
        return b;
    };
    // TURBULENT_KINDS order: the "Smoother" variants (3, 4, 5) use a gentler octave falloff.
    let kind = ctx.params.e("displacement");
    let size = (ctx.params.f("size") * b.scale).max(1.0);
    if ctx.params.b("resizeLayer") && !ctx.adjustment {
        b.pad(amount.abs().ceil() as u32 + 1);
    } else {
        // Room for pixels displaced past the content, up to the layer's edge (#1205).
        b.pad(crate::cover_pad(ctx, [b.img.width, b.img.height], b.offset, b.scale, amount.abs().ceil() as u32 + 1));
    }
    let off = b.to_px(ctx.params.v2("offset"));
    let oct = ctx.params.f("complexity").clamp(1.0, 10.0);
    let evo = ctx.params.f("evolution") / 360.0;
    // Evolution Options: Cycle Evolution loops the noise every `cycle` revolutions.
    let cycle = (ctx.params.b("evolutionOptions/cycleEvolution")).then(|| ctx.params.f("evolutionOptions/cycle").round().max(1.0));
    let pin_raw = ctx.params.e("pinning");
    let locked = pin_raw >= 8;
    let pin = if locked { pin_raw - 7 } else { pin_raw };
    let falloff = if (3..=5).contains(&kind) { 0.3 } else { 0.5 };
    let (lx, ly, lw, lh) = layer_rect(ctx, &b);
    let edge = (lw.min(lh) * if locked { 0.25 } else { 0.1 }).max(1.0);
    // Locked: samples stay between the outermost pixel centres, or at the centre of a layer under
    // a pixel across (a reduced resolution). Its bounds may still differ by rounding, so the
    // clamp is max/min, which `f64::clamp` would panic on.
    let (ix, iy) = (0.5f64.min(lw * 0.5), 0.5f64.min(lh * 0.5));
    let lock = (lx + ix, lx + lw - ix, ly + iy, ly + lh - iy);
    let seed = (ctx.seed ^ 0x7d15).wrapping_add((ctx.params.f("evolutionOptions/randomSeed") as i64 as u32).wrapping_mul(0x9e37_79b9));
    let n = |u: f64, v: f64, s: u32| {
        let s = seed.wrapping_add(s);
        match cycle {
            Some(c) => {
                // Cross-fade the noise at z and z - c so z = 0 and z = c match.
                let z = evo.rem_euclid(c);
                let t = z / c;
                (fbm(u, v, z, s, oct, falloff) as f64 * (1.0 - t) + fbm(u, v, z - c, s, oct, falloff) as f64 * t) - 0.5
            }
            None => fbm(u, v, evo, s, oct, falloff) as f64 - 0.5,
        }
    };
    b.img = crate::util::remap_q(&b.img, false, ctx.params.e("antialiasing") == 1, |x, y| {
        let (u, v) = ((x - off.0) / size, (y - off.1) / size);
        let (dx, dy) = match kind {
            1 | 2 | 4 | 5 => {
                let e = 0.05;
                let gx = (n(u + e, v, 0) - n(u - e, v, 0)) / (2.0 * e);
                let gy = (n(u, v + e, 0) - n(u, v - e, 0)) / (2.0 * e);
                let k = amount * 0.25;
                if kind == 1 || kind == 4 { (gx * k, gy * k) } else { (-gy * k, gx * k) }
            }
            6 => (0.0, n(u, v, 17) * amount),
            7 => (n(u, v, 0) * amount, 0.0),
            8 => {
                let a = n(u, v, 0) * amount;
                (a, a)
            }
            _ => (n(u, v, 0) * amount, n(u, v, 17) * amount),
        };
        // Measured from the outermost pixel centres, so pinned edges stay exactly in place.
        let (l, r) = (((x - lx - 0.5) / edge).clamp(0.0, 1.0), ((lx + lw - 0.5 - x) / edge).clamp(0.0, 1.0));
        let (t, bt) = (((y - ly - 0.5) / edge).clamp(0.0, 1.0), ((ly + lh - 0.5 - y) / edge).clamp(0.0, 1.0));
        let k = match pin {
            1 => l.min(r).min(t).min(bt),
            2 => t.min(bt),
            3 => l.min(r),
            4 => l,
            5 => t,
            6 => r,
            7 => bt,
            _ => 1.0,
        };
        let (sx, sy) = (x + dx * k, y + dy * k);
        if locked {
            return Some((sx.max(lock.0).min(lock.1), sy.max(lock.2).min(lock.3)));
        }
        Some((sx, sy))
    });
    b
}

fn displacement_map(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let hs = src_at(ctx.params.e("useForHorizontal"));
    let vs = src_at(ctx.params.e("useForVertical"));
    let mh = ctx.params.f("maxHorizontal") * b.scale;
    let mv = ctx.params.f("maxVertical") * b.scale;
    let wrap = ctx.params.b("wrapPixelsAround");
    if ctx.params.b("expandOutput") && !wrap && !ctx.adjustment {
        b.pad(mh.abs().max(mv.abs()).ceil() as u32);
    }
    // The map: the chosen layer (Center / Stretch / Tile), else the layer itself.
    let layer = ctx.layer_param("displacementMapLayer", false);
    let behavior = ctx.params.e("displacementMapBehavior");
    let map_size = layer.as_ref().map(|o| o.size);
    let map = match layer {
        Some(o) => match behavior {
            1 => fit_layer(ctx, &b, &o, true),
            2 => {
                let (os, ls) = (o.size, ctx.layer_size);
                let (dx, dy) = ((os[0] - ls[0]) * 0.5, (os[1] - ls[1]) * 0.5);
                let inv = 1.0 / b.scale.max(1e-9);
                crate::util::gen_image(b.img.width, b.img.height, |x, y| {
                    let qx = ((x as f64 + 0.5 - b.offset[0]) * inv + dx).rem_euclid(os[0].max(1.0));
                    let qy = ((y as f64 + 0.5 - b.offset[1]) * inv + dy).rem_euclid(os[1].max(1.0));
                    o.buf.img.sample_bilinear_clamped(qx * o.buf.scale + o.buf.offset[0], qy * o.buf.scale + o.buf.offset[1])
                })
            }
            _ => fit_layer(ctx, &b, &o, false),
        },
        None => b.img.clone(),
    };
    // Center Map: pixels outside the (smaller) map are not displaced.
    let (scale, offset) = (b.scale, b.offset);
    let outside = |x: usize, y: usize| -> bool {
        match map_size {
            Some(os) if behavior == 0 => {
                let inv = 1.0 / scale.max(1e-9);
                let ls = ctx.layer_size;
                let qx = (x as f64 + 0.5 - offset[0]) * inv + (os[0] - ls[0]) * 0.5;
                let qy = (y as f64 + 0.5 - offset[1]) * inv + (os[1] - ls[1]) * 0.5;
                !(0.0..os[0]).contains(&qx) || !(0.0..os[1]).contains(&qy)
            }
            _ => false,
        }
    };
    let src = b.img.clone();
    let (w, h) = (src.width as f64, src.height as f64);
    map_xy(&mut b.img, |x, y, px| {
        if outside(x, y) {
            return px;
        }
        let map_px = map.get(x as i64, y as i64);
        let (c, a) = unpremul(map_px);
        let rgb = if a > 0.0 { rgb3(map_px) } else { [0.0; 3] };
        let d = |s: Src, m: f64| {
            if s == Src::Off {
                return 0.0;
            }
            // Keep the intensity gradient of a blurred transparent stroke (#5225). `pick` gets
            // premultiplied colour here on purpose; only Hue and Saturation need straight colour.
            let color = if matches!(s, Src::Hue | Src::Saturation) { c } else { rgb };
            (pick(s, color, a) as f64 - 0.5) * 2.0 * m
        };
        let (dx, dy) = (d(hs, mh), d(vs, mv));
        if dx == 0.0 && dy == 0.0 {
            return px;
        }
        let (mut sx, mut sy) = (x as f64 + 0.5 + dx, y as f64 + 0.5 + dy);
        if wrap {
            sx = sx.rem_euclid(w);
            sy = sy.rem_euclid(h);
            src.sample_bilinear_clamped(sx, sy)
        } else {
            src.sample_bilinear(sx, sy)
        }
    });
    b
}

fn optics_compensation(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let fov = ctx.params.f("fieldOfView").clamp(0.0, 179.0).to_radians();
    if fov < 1e-6 {
        return b;
    }
    let reverse = ctx.params.b("reverseLensDistortion");
    let (lx, ly, lw, lh) = layer_rect(ctx, &b);
    let r_ref = match ctx.params.e("fovOrientation") {
        1 => lh * 0.5,
        2 => (lw * lw + lh * lh).sqrt() * 0.5,
        _ => lw * 0.5,
    }
    .max(1.0);
    let half = fov * 0.5;
    let f = r_ref / half.tan();
    // Resize (with Reverse Lens Distortion): grow the layer so the stretched corners stay
    // visible, up to 2× / 4× the layer size (Unlimited is capped at 8×).
    // Optimal Pixels (invalidates Resize): scale the result so the whole corrected picture
    // fits the layer (Reverse) or fills it with no empty corners (forward).
    let optimal = ctx.params.b("optimalPixels");
    let resize = if optimal { 0 } else { ctx.params.e("resize") };
    if reverse && resize > 0 && !ctx.adjustment {
        let c = b.to_px(ctx.params.v2("viewCenter"));
        let rc =
            [(lx, ly), (lx + lw, ly), (lx, ly + lh), (lx + lw, ly + lh)].iter().map(|p| ((p.0 - c.0).powi(2) + (p.1 - c.1).powi(2)).sqrt()).fold(0.0, f64::max);
        let th = rc / r_ref * half;
        let cap = lw.max(lh) * [0.0, 0.5, 1.5, 3.5][resize.min(3) as usize];
        let grow = if th < FRAC_PI_2 - 1e-3 { (f * th.tan() - rc).max(0.0) } else { cap };
        b.pad(grow.min(cap).min(4096.0).ceil() as u32);
    }
    let c = b.to_px(ctx.params.v2("viewCenter"));
    let fit = if optimal {
        let rc =
            [(lx, ly), (lx + lw, ly), (lx, ly + lh), (lx + lw, ly + lh)].iter().map(|p| ((p.0 - c.0).powi(2) + (p.1 - c.1).powi(2)).sqrt()).fold(1.0, f64::max);
        if reverse {
            let th = (rc / r_ref * half).min(FRAC_PI_2 - 1e-3);
            (f * th.tan() / rc).max(1.0)
        } else {
            ((rc / f).atan() / half * r_ref / rc).min(1.0)
        }
    } else {
        1.0
    };
    b.img = remap(&b.img, false, |x, y| {
        let (dx, dy) = (x - c.0, y - c.1);
        let r = (dx * dx + dy * dy).sqrt() * fit;
        if r < 1e-9 {
            return Some((x, y));
        }
        let rs = if reverse {
            (r / f).atan() / half * r_ref
        } else {
            let th = r / r_ref * half;
            if th >= FRAC_PI_2 - 1e-4 {
                return None;
            }
            f * th.tan()
        };
        let k = rs / r * fit;
        Some((c.0 + dx * k, c.1 + dy * k))
    });
    b
}

fn magnify(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let square = ctx.params.e("shape") == 1;
    let c = b.to_px(ctx.params.v2("center"));
    let mag = (ctx.params.f("magnification") / 100.0).max(0.01);
    let link = ctx.params.e("link");
    let mut size = ctx.params.f("size") * b.scale;
    let mut feather = ctx.params.f("feather") * b.scale;
    if link >= 1 {
        size *= mag;
    }
    if link == 2 {
        feather *= mag;
    }
    let op = (ctx.params.f("opacity") / 100.0) as f32;
    let scaling = ctx.params.e("scaling");
    // Blending Mode: index 0 is "None" (only the magnified area, transparent around it).
    let mode = ctx.params.e("blendingMode") as usize;
    let blend = MAGNIFY_MODES.get(mode.wrapping_sub(1)).copied();
    if ctx.params.b("resizeLayer") && link == 0 && !ctx.adjustment {
        // Let the magnified area extend past the layer edges.
        let (lx, ly, lw, lh) = layer_rect(ctx, &b);
        let reach = size.max(0.0);
        let over = [lx - (c.0 - reach), (c.0 + reach) - (lx + lw), ly - (c.1 - reach), (c.1 + reach) - (ly + lh)].into_iter().fold(0.0, f64::max);
        b.pad(over.min(4096.0).ceil() as u32);
    }
    let c = b.to_px(ctx.params.v2("center"));
    let src = b.img.clone();
    let seed = ctx.seed ^ 0x3a61;
    map_xy(&mut b.img, |x, y, px| {
        let (dx, dy) = (x as f64 + 0.5 - c.0, y as f64 + 0.5 - c.1);
        let d = if square { dx.abs().max(dy.abs()) } else { (dx * dx + dy * dy).sqrt() };
        let w = if feather > 0.01 { 1.0 - smoothstep((size - feather) as f32, size as f32, d as f32) } else { (size - d + 0.5).clamp(0.0, 1.0) as f32 } * op;
        if w <= 0.0 {
            return if blend.is_none() { [0.0; 4] } else { px };
        }
        let (sx, sy) = (c.0 + dx / mag, c.1 + dy / mag);
        let m = match scaling {
            // Soft: smooth (bicubic spline) interpolation.
            1 => src.sample_bicubic(sx, sy),
            // Scatter: jitter each sample within the enlarged source pixel.
            2 => {
                let j = |k: u32| (crate::util::hash1(x as u32, y as u32 ^ (k << 20), seed) as f64 - 0.5) * (1.0 - 1.0 / mag).max(0.0);
                src.sample_bilinear(sx.floor() + 0.5 + j(1), sy.floor() + 0.5 + j(2))
            }
            // Standard: nearest source pixel (sharp, blocky at high magnification).
            _ => src.sample_bilinear(sx.floor() + 0.5, sy.floor() + 0.5),
        };
        match blend {
            None => m.map(|v| v * w),
            Some(BlendMode::Normal) => lerp4(px, m, w),
            Some(mode) => blend_pixel(mode, px, m.map(|v| v * w), 0.5),
        }
    });
    b
}

/// Magnify's Blending Mode choices after "None".
pub const MAGNIFY_MODES: [BlendMode; 17] = [
    BlendMode::Normal,
    BlendMode::Add,
    BlendMode::Multiply,
    BlendMode::Screen,
    BlendMode::Overlay,
    BlendMode::SoftLight,
    BlendMode::HardLight,
    BlendMode::ColorDodge,
    BlendMode::ColorBurn,
    BlendMode::Darken,
    BlendMode::Lighten,
    BlendMode::Difference,
    BlendMode::Exclusion,
    BlendMode::Hue,
    BlendMode::Saturation,
    BlendMode::Color,
    BlendMode::Luminosity,
];
const MAGNIFY_MODE_NAMES: [&str; 18] = [
    "None",
    "Normal",
    "Add",
    "Multiply",
    "Screen",
    "Overlay",
    "Soft Light",
    "Hard Light",
    "Color Dodge",
    "Color Burn",
    "Darken",
    "Lighten",
    "Difference",
    "Exclusion",
    "Hue",
    "Saturation",
    "Color",
    "Luminosity",
];

// grid rasteriser

type Pt = (f64, f64);

/// Warp `src` into a `w`×`h` image: grid point `i` (row-major, (nx+1)×(ny+1)) at `dest[i]` shows
/// the source at `srcp[i]`. Uncovered pixels are transparent.
fn grid_warp(src: &Image, w: u32, h: u32, nx: usize, ny: usize, dest: &[Pt], srcp: &[Pt]) -> Image {
    let idx = |i: usize, j: usize| j * (nx + 1) + i;
    let mut tris: Vec<[usize; 3]> = Vec::with_capacity(nx * ny * 2);
    for j in 0..ny {
        for i in 0..nx {
            let (a, b2, c, d) = (idx(i, j), idx(i + 1, j), idx(i + 1, j + 1), idx(i, j + 1));
            tris.push([a, b2, c]);
            tris.push([a, c, d]);
        }
    }
    let hh = h as usize;
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); hh];
    for (t, tri) in tris.iter().enumerate() {
        let ys = tri.map(|k| dest[k].1);
        let y0 = (ys[0].min(ys[1]).min(ys[2]) - 0.5).floor().max(0.0) as usize;
        let y1 = (ys[0].max(ys[1]).max(ys[2]) + 0.5).ceil().max(0.0) as usize;
        for y in y0..y1.min(hh) {
            buckets[y].push(t);
        }
    }
    let mut out = Image::new(w, h);
    out.rows_mut().for_each(|(y, row)| {
        let py = y as f64 + 0.5;
        for &t in &buckets[y] {
            let [ia, ib, ic] = tris[t];
            let (a, bb, c) = (dest[ia], dest[ib], dest[ic]);
            let den = (bb.1 - c.1) * (a.0 - c.0) + (c.0 - bb.0) * (a.1 - c.1);
            if den.abs() < 1e-12 {
                continue;
            }
            let x0 = (a.0.min(bb.0).min(c.0) - 0.5).floor().max(0.0) as usize;
            let x1 = ((a.0.max(bb.0).max(c.0) + 0.5).ceil().max(0.0) as usize).min(row.len());
            for x in x0..x1 {
                if row[x][3] > 0.0 {
                    continue;
                }
                let px = x as f64 + 0.5;
                let l1 = ((bb.1 - c.1) * (px - c.0) + (c.0 - bb.0) * (py - c.1)) / den;
                let l2 = ((c.1 - a.1) * (px - c.0) + (a.0 - c.0) * (py - c.1)) / den;
                let l3 = 1.0 - l1 - l2;
                let e = -1e-9;
                if l1 < e || l2 < e || l3 < e {
                    continue;
                }
                let (sa, sb, sc) = (srcp[ia], srcp[ib], srcp[ic]);
                let sx = sa.0 * l1 + sb.0 * l2 + sc.0 * l3;
                let sy = sa.1 * l1 + sb.1 * l2 + sc.1 * l3;
                row[x] = src.sample_bilinear(sx, sy);
            }
        }
    });
    out
}

/// Mesh Warp's `mesh` parameter: the vertex offsets (layer pixels), row-major.
pub fn parse_mesh(s: &str) -> Vec<(f64, f64)> {
    s.split(|c: char| c.is_whitespace() || c == ';')
        .filter(|t| !t.is_empty())
        .filter_map(|t| {
            let mut it = t.split(',');
            let x = it.next()?.trim().parse::<f64>().ok()?;
            let y = it.next()?.trim().parse::<f64>().ok()?;
            Some((x, y))
        })
        .collect()
}

pub fn mesh_grid(ctx: &EffectCtx, offset: [f64; 2], scale: f64) -> Option<(usize, usize, Vec<Pt>, Vec<Pt>)> {
    let to_px = |p: [f64; 2]| (p[0] * scale + offset[0], p[1] * scale + offset[1]);
    let rows = ctx.params.f("rows").round().clamp(1.0, 31.0) as usize;
    let cols = ctx.params.f("columns").round().clamp(1.0, 31.0) as usize;
    let q = ctx.params.f("quality").round().clamp(1.0, 10.0) as usize;
    let offs = parse_mesh(ctx.params.s("mesh"));
    if offs.len() != (rows + 1) * (cols + 1) || offs.iter().all(|o| o.0 == 0.0 && o.1 == 0.0) {
        return None;
    }
    let (lw, lh) = (ctx.layer_size[0], ctx.layer_size[1]);
    let vert = |i: usize, j: usize| {
        let o = offs[j * (cols + 1) + i];
        to_px([i as f64 / cols as f64 * lw + o.0, j as f64 / rows as f64 * lh + o.1])
    };
    let (nx, ny) = (cols * q, rows * q);
    let mut dest = Vec::with_capacity((nx + 1) * (ny + 1));
    let mut srcp = Vec::with_capacity((nx + 1) * (ny + 1));
    for gj in 0..=ny {
        for gi in 0..=nx {
            let (ci, cj) = ((gi / q).min(cols - 1), (gj / q).min(rows - 1));
            let (u, v) = ((gi - ci * q) as f64 / q as f64, (gj - cj * q) as f64 / q as f64);
            let (p00, p10, p01, p11) = (vert(ci, cj), vert(ci + 1, cj), vert(ci, cj + 1), vert(ci + 1, cj + 1));
            let x = (p00.0 * (1.0 - u) + p10.0 * u) * (1.0 - v) + (p01.0 * (1.0 - u) + p11.0 * u) * v;
            let y = (p00.1 * (1.0 - u) + p10.1 * u) * (1.0 - v) + (p01.1 * (1.0 - u) + p11.1 * u) * v;
            dest.push((x, y));
            srcp.push(to_px([gi as f64 / nx as f64 * lw, gj as f64 / ny as f64 * lh]));
        }
    }
    Some((nx, ny, dest, srcp))
}

fn mesh_warp(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let Some((nx, ny, dest, srcp)) = mesh_grid(ctx, b.offset, b.scale) else { return b };
    b.img = grid_warp(&b.img, b.img.width, b.img.height, nx, ny, &dest, &srcp);
    b
}

// Bezier Warp

fn bez(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2], p3: [f64; 2], t: f64) -> [f64; 2] {
    let u = 1.0 - t;
    let (a, bb, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    [p0[0] * a + p1[0] * bb + p2[0] * c + p3[0] * d, p0[1] * a + p1[1] * bb + p2[1] * c + p3[1] * d]
}

fn bezier_warp(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let (n, dest, srcp) = bezier_grid(ctx, b.offset, b.scale);
    b.img = grid_warp(&b.img, b.img.width, b.img.height, n, n, &dest, &srcp);
    b
}

/// Bezier Warp's n×n grid: (n, destination points, source points) in buffer pixels (the GPU
/// rasterises the same grid).
pub fn bezier_grid(ctx: &EffectCtx, offset: [f64; 2], scale: f64) -> (usize, Vec<Pt>, Vec<Pt>) {
    let to_px = |p: [f64; 2]| (p[0] * scale + offset[0], p[1] * scale + offset[1]);
    let g = |id: &str| ctx.params.v2(id);
    let (tl, tlt, trt, tr) = (g("topLeftVertex"), g("topLeftTangent"), g("topRightTangent"), g("rightTopVertex"));
    let (rtt, rbt, br) = (g("rightTopTangent"), g("rightBottomTangent"), g("bottomRightVertex"));
    let (brt, blt, bl) = (g("bottomRightTangent"), g("bottomLeftTangent"), g("leftBottomVertex"));
    let (lbt, ltt) = (g("leftBottomTangent"), g("leftTopTangent"));
    let n = (ctx.params.f("quality").round().clamp(1.0, 10.0) as usize) * 4;
    let (lw, lh) = (ctx.layer_size[0], ctx.layer_size[1]);
    let mut dest = Vec::with_capacity((n + 1) * (n + 1));
    let mut srcp = Vec::with_capacity((n + 1) * (n + 1));
    for j in 0..=n {
        let v = j as f64 / n as f64;
        let d0 = bez(tl, ltt, lbt, bl, v);
        let d1 = bez(tr, rtt, rbt, br, v);
        for i in 0..=n {
            let u = i as f64 / n as f64;
            let c0 = bez(tl, tlt, trt, tr, u);
            let c1 = bez(bl, blt, brt, br, u);
            let mut s = [0.0; 2];
            for k in 0..2 {
                let bil = (1.0 - u) * (1.0 - v) * tl[k] + u * (1.0 - v) * tr[k] + (1.0 - u) * v * bl[k] + u * v * br[k];
                s[k] = (1.0 - v) * c0[k] + v * c1[k] + (1.0 - u) * d0[k] + u * d1[k] - bil;
            }
            dest.push(to_px(s));
            srcp.push(to_px([u * lw, v * lh]));
        }
    }
    (n, dest, srcp)
}

// Two-Point Bend

fn bend_it(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let mut beta = ctx.params.f("bend").to_radians();
    if beta.abs() < 1e-6 {
        return b;
    }
    let s = b.to_px(ctx.params.v2("start"));
    let e = b.to_px(ctx.params.v2("end"));
    let static_pre = ctx.params.e("renderPrestart") == 1;
    // Distort: Preserve Length keeps each fibre's own length (the outer edge no longer stretches).
    let keep_len = ctx.params.e("distort") == 1;
    let l = ((e.0 - s.0).powi(2) + (e.1 - s.1).powi(2)).sqrt();
    if l < 1e-6 {
        return b;
    }
    let a = ((e.0 - s.0) / l, (e.1 - s.1) / l);
    let mut n = (-a.1, a.0);
    if beta < 0.0 {
        beta = -beta;
        n = (-n.0, -n.1);
    }
    let rho = l / beta;
    let pe = (rho * beta.sin(), rho - rho * beta.cos());
    let (t, nn) = ((beta.cos(), beta.sin()), (-beta.sin(), beta.cos()));
    let src = b.img.clone();
    let to_src = |u: f64, w: f64| (s.0 + a.0 * u + n.0 * w, s.1 + a.1 * u + n.1 * w);
    map_xy(&mut b.img, |x, y, _| {
        let (vx, vy) = (x as f64 + 0.5 - s.0, y as f64 + 0.5 - s.1);
        let (lx, ly) = (vx * a.0 + vy * a.1, vx * n.0 + vy * n.1);
        // The rigid end covers the arc where bends beyond half a turn overlap.
        let mut cands: [Option<(f64, f64)>; 3] = [None; 3];
        // Arc.
        let (dx, dy) = (lx, ly - rho);
        let th = dx.atan2(-dy);
        if (0.0..=beta).contains(&th) {
            let r = (dx * dx + dy * dy).sqrt();
            cands[1] = Some((if keep_len { r * th } else { rho * th }, rho - r));
        }
        // Rigid continuation beyond the end.
        let (ex, ey) = (lx - pe.0, ly - pe.1);
        let u2 = ex * t.0 + ey * t.1;
        if u2 >= 0.0 {
            let w2 = ex * nn.0 + ey * nn.1;
            let base = if keep_len { (rho - w2).max(0.0) * beta } else { l };
            cands[0] = Some((base + u2, w2));
        }
        if lx < 0.0 && static_pre {
            cands[2] = Some((lx, ly));
        }
        for (u, w) in cands.into_iter().flatten() {
            let (sx, sy) = to_src(u, w);
            let v = src.sample_bilinear(sx, sy);
            if v[3] > 1e-4 {
                return v;
            }
        }
        [0.0; 4]
    });
    b
}

// Lens Distortion

fn cc_lens(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let c = b.to_px(ctx.params.v2("center"));
    let (_, _, lw, lh) = layer_rect(ctx, &b);
    let r = (ctx.params.f("size") / 100.0 * lw.max(lh) * 0.5).max(0.5);
    let k = 2f64.powf(ctx.params.f("convergence") / 50.0);
    b.img = remap(&b.img, false, |x, y| {
        let (dx, dy) = (x - c.0, y - c.1);
        let d = (dx * dx + dy * dy).sqrt();
        if d >= r {
            return None;
        }
        if d < 1e-9 {
            return Some((x, y));
        }
        let g = ((d / r).asin() / FRAC_PI_2).powf(k);
        let s = r * g / d;
        Some((c.0 + dx * s, c.1 + dy * s))
    });
    b
}

/// Page Curl corner drag: where the fold line sits, measured from the dragged point toward the
/// corner `len` pixels away, so that the corner lands on the dragged point once the page wraps
/// around a curl of radius `r`. Page material `u` pixels past the fold lands at `PI r - u` on
/// the flat back page, or at `r sin(u / r)` (above the fold) while it is still on the curl.
pub(crate) fn corner_fold_offset(len: f64, r: f64) -> f64 {
    if !(len.is_finite() && r.is_finite()) || r <= 0.0 {
        return len * 0.5;
    }
    if len >= PI * r {
        return (len - PI * r) * 0.5;
    }
    // The corner is still on the curl: solve s + r sin((len - s) / r) = 0 for s in
    // [len - PI r, 0], where the left side goes from negative to non-negative.
    let g = |s: f64| s + r * ((len - s) / r).sin();
    let (mut lo, mut hi) = (len - PI * r, 0.0);
    for _ in 0..60 {
        let mid = 0.5 * (lo + hi);
        if g(mid) < 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

fn page_turn(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let mut f = b.to_px(ctx.params.v2("foldPosition"));
    let mut phi = ctx.params.f("foldDirection").to_radians();
    let r = (ctx.params.f("foldRadius") * b.scale).max(0.5);
    let render = ctx.params.e("render");
    // Controls: Classic UI takes Fold Position / Direction as set; a corner mode treats Fold
    // Position as where that corner of the page has been dragged to: the fold line is placed so
    // that, after the page wraps around the curl of radius `r`, the corner lands exactly on
    // that point, and the corner side lifts.
    let corner = match ctx.params.e("controls") {
        1 => Some((0.0, 0.0)),
        2 => Some((1.0, 0.0)),
        3 => Some((0.0, 1.0)),
        4 => Some((1.0, 1.0)),
        _ => None,
    };
    if let Some((cx, cy)) = corner {
        let (lx, ly, lw, lh) = layer_rect(ctx, &b);
        let c = (lx + cx * lw, ly + cy * lh);
        let (vx, vy) = (c.0 - f.0, c.1 - f.1);
        let len = (vx * vx + vy * vy).sqrt();
        if len > 1e-6 {
            // n = (-sin phi, cos phi) must point from the dragged point to the corner.
            let (nx, ny) = (vx / len, vy / len);
            phi = (-nx).atan2(ny);
            let s = corner_fold_offset(len, r);
            f = (f.0 + s * nx, f.1 + s * ny);
        } else {
            // The corner has not moved: the page lies flat, so there is no back page to show.
            if render == 1 {
                b.img.data.iter_mut().for_each(|p| *p = [0.0; 4]);
            }
            return b;
        }
    }
    let lam = ctx.params.f("lightDirection").to_radians();
    let bo = (ctx.params.f("backPageOpacity") / 100.0) as f32;
    let paper = ctx.params.color("paperColor");
    // The fold travels along `fd`; the lifted part lies on the other side (toward `n`).
    let n = (-phi.sin(), phi.cos());
    let ldot = (n.0 * lam.sin() - n.1 * lam.cos()) as f32;
    let (show_front, show_back) = (render != 1, render != 2);
    let src = b.img.clone();
    // Back Page: a chosen layer is what shows on the underside of the lifted page.
    let back_layer = ctx.layer_param("backPage", true).map(|o| fit_layer(ctx, &b, &o, true));
    map_xy(&mut b.img, |x, y, _| {
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        let d = (px - f.0) * n.0 + (py - f.1) * n.1;
        if d > r {
            return [0.0; 4];
        }
        // (u, back side?, shade) from the top layer down.
        let mut cands: [Option<(f64, bool, f32)>; 4] = [None; 4];
        if d <= 0.0 {
            cands[0] = Some((PI * r - d, true, 0.9));
            cands[3] = Some((d, false, 1.0));
        } else {
            let a = (d / r).clamp(-1.0, 1.0).asin();
            // Meet the flat back's 0.9 shade at the seam, avoiding a brightness step.
            cands[1] = Some((PI * r - r * a, true, 0.6 + 0.3 * a.cos() as f32));
            let psi = (a / FRAC_PI_2) as f32;
            cands[2] = Some((r * a, false, 1.0 - 0.4 * psi * (0.5 + 0.5 * ldot)));
        }
        for (u, back, shade) in cands.into_iter().flatten() {
            if (back && !show_back) || (!back && !show_front) {
                continue;
            }
            let k = u - d;
            let v = src.sample_bilinear(px + k * n.0, py + k * n.1);
            if v[3] <= 1e-4 {
                continue;
            }
            let (c, a) = unpremul(v);
            let c = match (&back_layer, back) {
                (Some(bl), true) => {
                    let bv = bl.sample_bilinear(px + k * n.0, py + k * n.1);
                    let (bc, ba) = unpremul(bv);
                    [0, 1, 2].map(|i| paper[i] * (1.0 - bo) + (bc[i] * ba + c[i] * (1.0 - ba)) * bo)
                }
                (None, true) => [0, 1, 2].map(|i| paper[i] * (1.0 - bo) + c[i] * bo),
                _ => c,
            };
            return premul(c.map(|v| v * shade), a);
        }
        [0.0; 4]
    });
    b
}

// Scaled Tiles / Tile Grid

fn cc_tiler(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let s = (ctx.params.f("scale") / 100.0).max(0.001);
    if !ctx.adjustment {
        b.pad(layer_cover_pad(ctx, [b.img.width, b.img.height], b.offset, b.scale));
    }
    let c = b.to_px(ctx.params.v2("center"));
    let blend = (ctx.params.f("blendWithOriginal") / 100.0) as f32;
    let (x0, y0, w, h) = layer_rect(ctx, &b);
    let (w, h) = (w.max(1.0), h.max(1.0));
    let src = b.img.clone();
    map_xy(&mut b.img, |x, y, px| {
        let qx = c.0 + (x as f64 + 0.5 - c.0) / s;
        let qy = c.1 + (y as f64 + 0.5 - c.1) / s;
        let sx = x0 + (qx - x0).rem_euclid(w);
        let sy = y0 + (qy - y0).rem_euclid(h);
        let t: Px = src.sample_bilinear_clamped(sx, sy);
        lerp4(t, px, blend)
    });
    b
}

fn cc_griddler(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let hs = (ctx.params.f("horizontalScale") / 100.0).max(0.001);
    let vs = (ctx.params.f("verticalScale") / 100.0).max(0.001);
    let rot = ctx.params.f("rotation").to_radians();
    let cut = ctx.params.b("cutTiles");
    let (x0, y0, lw, _) = layer_rect(ctx, &b);
    let t = (ctx.params.f("tileSize") / 100.0 * lw).max(1.0);
    if (hs - 1.0).abs() < 1e-9 && (vs - 1.0).abs() < 1e-9 && rot.abs() < 1e-9 && !cut {
        return b;
    }
    let (sr, cr) = rot.sin_cos();
    let src = b.img.clone();
    map_xy(&mut b.img, |x, y, _| {
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        let tcx = x0 + (((px - x0) / t).floor() + 0.5) * t;
        let tcy = y0 + (((py - y0) / t).floor() + 0.5) * t;
        let (lx, ly) = (px - tcx, py - tcy);
        if cut && lx.abs().max(ly.abs()) > 0.45 * t {
            return [0.0; 4];
        }
        let (rx, ry) = (lx * cr + ly * sr, -lx * sr + ly * cr);
        src.sample_bilinear(tcx + rx / hs, tcy + ry / vs)
    });
    b
}

pub fn specs() -> Vec<EffectSpec> {
    let srcs = || popup(&SRC_NAMES);
    vec![
        spec(
            "ec.distort.turbulentdisplace",
            "Turbulent Displace",
            vec![
                p("displacement", "Displacement", Value::Enum(0), popup(&TURBULENT_KINDS)),
                p("amount", "Amount", num(50.0), slider(-10000.0, 10000.0, -200.0, 200.0, 1)),
                p("size", "Size", num(100.0), slider(2.0, 4000.0, 2.0, 400.0, 1)),
                p("offset", "Offset (Turbulence)", pt(0.5, 0.5), ParamUi::Point),
                p("complexity", "Complexity", num(1.0), slider(1.0, 10.0, 1.0, 10.0, 1)),
                p("evolution", "Evolution", num(0.0), ParamUi::Angle),
                p("evolutionOptions/cycleEvolution", "Cycle Evolution", Value::Bool(false), ParamUi::Checkbox),
                p("evolutionOptions/cycle", "Cycle (in Revolutions)", num(1.0), slider(1.0, 1000.0, 1.0, 20.0, 0)),
                p("evolutionOptions/randomSeed", "Random Seed", num(0.0), slider(0.0, 100000.0, 0.0, 1000.0, 0)),
                p("pinning", "Pinning", Value::Enum(1), popup(&TURBULENT_PINNING)),
                p("resizeLayer", "Resize Layer", Value::Bool(false), ParamUi::Checkbox),
                p("antialiasing", "Antialiasing for Best Quality", Value::Enum(0), popup(&["Low", "High"])),
            ],
            turbulent_displace,
        ),
        spec(
            "ec.distort.displacementmap",
            "Displacement Map",
            vec![
                p("displacementMapLayer", "Displacement Map Layer", Value::Layer(None), ParamUi::Layer),
                // The map layer is read without its masks or effects.
                p("displacementMapLayerSource", "Displacement Map Layer Source", Value::Enum(0), ParamUi::Hidden),
                p("useForHorizontal", "Use For Horizontal Displacement", Value::Enum(0), srcs()),
                p("maxHorizontal", "Max Horizontal Displacement", num(5.0), slider(-32000.0, 32000.0, -100.0, 100.0, 1)),
                p("useForVertical", "Use For Vertical Displacement", Value::Enum(1), srcs()),
                p("maxVertical", "Max Vertical Displacement", num(5.0), slider(-32000.0, 32000.0, -100.0, 100.0, 1)),
                p("displacementMapBehavior", "Displacement Map Behavior", Value::Enum(0), popup(&["Center Map", "Stretch Map to Fit", "Tile Map"])),
                p("wrapPixelsAround", "Wrap Pixels Around", Value::Bool(false), ParamUi::Checkbox),
                p("expandOutput", "Expand Output", Value::Bool(true), ParamUi::Checkbox),
            ],
            displacement_map,
        ),
        spec(
            "ec.distort.opticscompensation",
            "Optics Compensation",
            vec![
                p("fieldOfView", "Field Of View (FOV)", num(0.0), slider(0.0, 180.0, 0.0, 180.0, 1)),
                p("reverseLensDistortion", "Reverse Lens Distortion", Value::Bool(false), ParamUi::Checkbox),
                p("fovOrientation", "FOV Orientation", Value::Enum(0), popup(&["Horizontal", "Vertical", "Diagonal"])),
                p("viewCenter", "View Center", pt(0.5, 0.5), ParamUi::Point),
                p("optimalPixels", "Optimal Pixels (Invalidates Resize)", Value::Bool(false), ParamUi::Checkbox),
                p("resize", "Resize", Value::Enum(0), popup(&["Off", "Max 2X", "Max 4X", "Unlimited"])),
            ],
            optics_compensation,
        ),
        spec(
            "ec.distort.magnify",
            "Magnify",
            vec![
                p("shape", "Shape", Value::Enum(0), popup(&["Circle", "Square"])),
                p("center", "Center", pt(0.5, 0.5), ParamUi::Point),
                p("magnification", "Magnification", num(200.0), slider(1.0, 10000.0, 100.0, 600.0, 1)),
                p("link", "Link", Value::Enum(0), popup(&["None", "Size To Magnification", "Size & Feather To Magnification"])),
                p("size", "Size", num(100.0), slider(0.0, 4000.0, 0.0, 1000.0, 1)),
                p("feather", "Feather", num(0.0), slider(0.0, 4000.0, 0.0, 200.0, 1)),
                p("opacity", "Opacity", num(100.0), pct(100.0)),
                p("scaling", "Scaling", Value::Enum(0), popup(&["Standard", "Soft", "Scatter"])),
                p("blendingMode", "Blending Mode", Value::Enum(1), popup(&MAGNIFY_MODE_NAMES)),
                p("resizeLayer", "Resize Layer", Value::Bool(false), ParamUi::Checkbox),
            ],
            magnify,
        ),
        spec(
            "ec.distort.meshwarp",
            "Mesh Warp",
            vec![
                p("rows", "Rows", num(7.0), slider(1.0, 31.0, 1.0, 31.0, 0)),
                p("columns", "Columns", num(7.0), slider(1.0, 31.0, 1.0, 31.0, 0)),
                p("quality", "Quality", num(8.0), slider(1.0, 10.0, 1.0, 10.0, 0)),
                p("mesh", "Distortion Mesh", Value::Str(String::new()), ParamUi::Hidden),
            ],
            mesh_warp,
        ),
        spec(
            "ec.distort.bezierwarp",
            "Bezier Warp",
            vec![
                p("topLeftVertex", "Top Left Vertex", pt(0.0, 0.0), ParamUi::Point),
                p("topLeftTangent", "Top Left Tangent", pt(1.0 / 3.0, 0.0), ParamUi::Point),
                p("topRightTangent", "Top Right Tangent", pt(2.0 / 3.0, 0.0), ParamUi::Point),
                p("rightTopVertex", "Right Top Vertex", pt(1.0, 0.0), ParamUi::Point),
                p("rightTopTangent", "Right Top Tangent", pt(1.0, 1.0 / 3.0), ParamUi::Point),
                p("rightBottomTangent", "Right Bottom Tangent", pt(1.0, 2.0 / 3.0), ParamUi::Point),
                p("bottomRightVertex", "Bottom Right Vertex", pt(1.0, 1.0), ParamUi::Point),
                p("bottomRightTangent", "Bottom Right Tangent", pt(2.0 / 3.0, 1.0), ParamUi::Point),
                p("bottomLeftTangent", "Bottom Left Tangent", pt(1.0 / 3.0, 1.0), ParamUi::Point),
                p("leftBottomVertex", "Left Bottom Vertex", pt(0.0, 1.0), ParamUi::Point),
                p("leftBottomTangent", "Left Bottom Tangent", pt(0.0, 2.0 / 3.0), ParamUi::Point),
                p("leftTopTangent", "Left Top Tangent", pt(0.0, 1.0 / 3.0), ParamUi::Point),
                p("quality", "Quality", num(8.0), slider(1.0, 10.0, 1.0, 10.0, 0)),
            ],
            bezier_warp,
        ),
        spec(
            "ec.distort.ccbendit",
            "Two-Point Bend",
            vec![
                p("bend", "Bend", num(0.0), ParamUi::Angle),
                p("start", "Start", pt(0.5, 0.2), ParamUi::Point),
                p("end", "End", pt(0.5, 0.8), ParamUi::Point),
                p("renderPrestart", "Render Prestart", Value::Enum(1), popup(&["None", "Static"])),
                p("distort", "Distort", Value::Enum(0), popup(&["Normal", "Preserve Length"])),
            ],
            bend_it,
        ),
        spec(
            "ec.distort.cclens",
            "Lens Distortion",
            vec![
                p("center", "Center", pt(0.5, 0.5), ParamUi::Point),
                p("size", "Size", num(50.0), slider(0.0, 400.0, 0.0, 200.0, 1)),
                p("convergence", "Convergence", num(0.0), slider(-100.0, 100.0, -100.0, 100.0, 1)),
            ],
            cc_lens,
        ),
        spec(
            "ec.distort.ccpageturn",
            "Page Curl",
            vec![
                p(
                    "controls",
                    "Controls",
                    Value::Enum(0),
                    popup(&["Classic UI", "Top Left Corner", "Top Right Corner", "Bottom Left Corner", "Bottom Right Corner"]),
                ),
                p("foldPosition", "Fold Position", pt(0.7, 0.7), ParamUi::Point),
                p("foldDirection", "Fold Direction", num(315.0), ParamUi::Angle),
                p("foldRadius", "Fold Radius", num(20.0), slider(0.0, 1000.0, 0.0, 200.0, 1)),
                p("lightDirection", "Light Direction", num(-45.0), ParamUi::Angle),
                p("render", "Render", Value::Enum(0), popup(&["Front & Back Page", "Back Page", "Front Page"])),
                p("backPage", "Back Page", Value::Layer(None), ParamUi::Layer),
                p("backPageOpacity", "Back Opacity", num(75.0), pct(100.0)),
                p("paperColor", "Paper Color", col(1.0, 1.0, 1.0), ParamUi::Color),
            ],
            page_turn,
        ),
        spec(
            "ec.distort.cctiler",
            "Scaled Tiles",
            vec![
                p("scale", "Scale", num(50.0), slider(1.0, 10000.0, 1.0, 200.0, 1)),
                p("center", "Center", pt(0.5, 0.5), ParamUi::Point),
                p("blendWithOriginal", "Blend w. Original", num(0.0), pct(100.0)),
            ],
            cc_tiler,
        ),
        spec(
            "ec.distort.ccgriddler",
            "Tile Grid",
            vec![
                p("horizontalScale", "Horizontal Scale", num(100.0), slider(1.0, 1000.0, 1.0, 400.0, 1)),
                p("verticalScale", "Vertical Scale", num(100.0), slider(1.0, 1000.0, 1.0, 400.0, 1)),
                p("tileSize", "Tile Size", num(10.0), slider(0.5, 100.0, 0.5, 100.0, 1)),
                p("rotation", "Rotation", num(0.0), ParamUi::Angle),
                p("cutTiles", "Cut Tiles", Value::Bool(false), ParamUi::Checkbox),
            ],
            cc_griddler,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Params;

    fn test_img(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let a = 1.0;
                img.set(x, y, [x as f32 / w as f32 * a, y as f32 / h as f32 * a, ((x * 7 + y * 3) % 11) as f32 / 11.0 * a, a]);
            }
        }
        img
    }

    fn run(id: &str, set: &[(&str, Value)], img: Image) -> Buf {
        let s = crate::find(id).unwrap();
        let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
        let ls = [img.width as f64, img.height as f64];
        for p in &s.params {
            if let (ParamUi::Point, Value::Vec2(v)) = (&p.ui, &p.default) {
                params.values.insert(p.id.to_string(), Value::Vec2([v[0] * ls[0], v[1] * ls[1]]));
            }
        }
        for (k, v) in set {
            params.values.insert(k.to_string(), v.clone());
        }
        let ctx = EffectCtx { params: &params, time: 0.5, layer_size: ls, seed: 3, adjustment: false, env: Default::default() };
        crate::apply(s, &ctx, Buf { img, offset: [0.0, 0.0], scale: 1.0 })
    }

    fn max_diff(a: &Image, b: &Image) -> f32 {
        a.data.iter().zip(&b.data).map(|(p, q)| (0..4).map(|i| (p[i] - q[i]).abs()).fold(0.0, f32::max)).fold(0.0, f32::max)
    }

    #[test]
    fn displacement_map_preserves_opaque_channel_offsets() {
        let img = test_img(32, 32);
        let out = run(
            "ec.distort.displacementmap",
            &[
                ("useForHorizontal", Value::Enum(0)),
                ("useForVertical", Value::Enum(1)),
                ("maxHorizontal", num(4.0)),
                ("maxVertical", num(4.0)),
                ("expandOutput", Value::Bool(false)),
            ],
            img.clone(),
        );
        // The opaque map's red and green ramps reach 0.25, 0.5 and 0.75 at 8, 16 and 24.
        // With a four-pixel maximum these sample two pixels back, in place and two ahead.
        assert_eq!(out.img.get(8, 24), img.get(6, 26));
        assert_eq!(out.img.get(16, 16), img.get(16, 16));
        assert_eq!(out.img.get(24, 8), img.get(26, 6));
    }

    #[test]
    fn displacement_map_half_is_identity() {
        let img = test_img(32, 24);
        let o = run(
            "ec.distort.displacementmap",
            &[("useForHorizontal", Value::Enum(9)), ("useForVertical", Value::Enum(9)), ("expandOutput", Value::Bool(false))],
            img.clone(),
        );
        assert_eq!(o.img, img);
        let o = run(
            "ec.distort.displacementmap",
            &[("useForHorizontal", Value::Enum(8)), ("useForVertical", Value::Enum(10)), ("maxHorizontal", num(2.0)), ("expandOutput", Value::Bool(false))],
            img.clone(),
        );
        // Full → +2 px horizontally: pixel x shows source x + 2; Off → no vertical displacement.
        let (a, b2) = (o.img.get(5, 5), img.get(7, 5));
        assert!((0..4).all(|i| (a[i] - b2[i]).abs() < 1e-5), "{a:?} vs {b2:?}");
    }

    #[test]
    fn mesh_warp_empty_and_zero_are_identity() {
        let img = test_img(32, 24);
        assert_eq!(run("ec.distort.meshwarp", &[], img.clone()).img, img);
        let zeros = vec!["0,0"; 64].join(" ");
        assert_eq!(run("ec.distort.meshwarp", &[("mesh", Value::Str(zeros))], img.clone()).img, img);
    }

    #[test]
    fn mesh_warp_uniform_offset_translates() {
        let img = test_img(32, 24);
        let shift = vec!["4,0"; 64].join(" ");
        let o = run("ec.distort.meshwarp", &[("mesh", Value::Str(shift))], img.clone());
        for y in 2..22 {
            for x in 6..30 {
                let (a, b2) = (o.img.get(x, y), img.get(x - 4, y));
                assert!((0..4).all(|i| (a[i] - b2[i]).abs() < 1e-4), "({x},{y}) {a:?} vs {b2:?}");
            }
        }
        assert!(o.img.get(1, 10)[3] < 1e-6);
    }

    #[test]
    fn bezier_warp_default_is_identity() {
        let img = test_img(32, 24);
        let o = run("ec.distort.bezierwarp", &[], img.clone());
        assert!(max_diff(&o.img, &img) < 1e-3, "{}", max_diff(&o.img, &img));
    }

    #[test]
    fn optics_fov_zero_is_identity_and_nonzero_warps() {
        let img = test_img(32, 24);
        assert_eq!(run("ec.distort.opticscompensation", &[], img.clone()).img, img);
        assert!(max_diff(&run("ec.distort.opticscompensation", &[("fieldOfView", num(90.0))], img.clone()).img, &img) > 1e-3);
    }

    #[test]
    fn bend_it_keeps_the_rigid_end_intact_when_it_overlaps_the_arc() {
        let mut img = test_img(128, 128);
        for y in 0..128 {
            for x in 0..128 {
                let a = if (x / 8 + y / 8) % 2 == 0 { 1.0 } else { 0.5 };
                let p = img.get(x, y);
                img.set(x as u32, y as u32, [p[0] * a, p[1] * a, p[2] * a, a]);
            }
        }
        for bend in [120.0_f64, 180.0, 181.0, 225.0, 270.0, 359.0, 360.0, 450.0, -120.0, -180.0, -181.0, -225.0, -270.0, -359.0, -360.0, -450.0] {
            let beta = bend.abs().to_radians();
            let (sin, cos) = beta.sin_cos();
            let sign = bend.signum();
            let radius = 32.0 / beta;
            for prestart in 0..2 {
                let out = run(
                    "ec.distort.ccbendit",
                    &[("bend", num(bend)), ("start", pt(64.0, 48.0)), ("end", pt(64.0, 80.0)), ("renderPrestart", Value::Enum(prestart))],
                    img.clone(),
                );
                let mut checked = 0;
                for y in 0..128 {
                    for x in 0..128 {
                        // Undo only the rigid end's rotation and translation. A later
                        // turn may overlap the arc, but must not acquire its distortion.
                        let ex = y as f64 + 0.5 - 48.0 - radius * sin;
                        let ey = sign * (64.0 - x as f64 - 0.5) - radius * (1.0 - cos);
                        let u = 32.0 + ex * cos + ey * sin;
                        let w = -ex * sin + ey * cos;
                        let sx = 64.0 - sign * w;
                        let sy = 48.0 + u;
                        if u <= 34.0 || !(2.0..126.0).contains(&sx) || sy >= 126.0 {
                            continue;
                        }
                        let expected = img.sample_bilinear(sx, sy);
                        let actual = out.img.get(x, y);
                        for i in 0..4 {
                            assert!((actual[i] - expected[i]).abs() < 0.0001, "bend {bend}, prestart {prestart}, ({x}, {y}): {actual:?} != rigid {expected:?}");
                        }
                        checked += 1;
                    }
                }
                assert!(checked > 50, "bend {bend}: the rigid segment is visible");
            }
        }
    }

    #[test]
    fn bend_it_zero_is_identity() {
        let img = test_img(32, 24);
        assert_eq!(run("ec.distort.ccbendit", &[], img.clone()).img, img);
        assert!(max_diff(&run("ec.distort.ccbendit", &[("bend", num(45.0))], img.clone()).img, &img) > 1e-3);
    }

    #[test]
    fn magnify_100_is_identity() {
        let img = test_img(32, 24);
        assert!(max_diff(&run("ec.distort.magnify", &[("magnification", num(100.0))], img.clone()).img, &img) < 1e-6);
        let o = run("ec.distort.magnify", &[("size", num(8.0))], img.clone());
        // Centre pixel unchanged; slightly off-centre samples move toward the centre.
        assert!(max_diff(&o.img, &img) > 1e-3);
        assert_eq!(o.img.get(0, 0), img.get(0, 0));
    }

    #[test]
    fn tiler_100_is_identity_and_50_tiles() {
        let img = test_img(32, 24);
        assert!(max_diff(&run("ec.distort.cctiler", &[("scale", num(100.0))], img.clone()).img, &img) < 1e-6);
        let o = run("ec.distort.cctiler", &[], img.clone());
        assert!(o.img.data.iter().all(|p| p[3] > 0.99));
    }

    #[test]
    fn turbulent_displace_zero_amount_is_identity() {
        let img = test_img(32, 24);
        assert_eq!(run("ec.distort.turbulentdisplace", &[("amount", num(0.0))], img.clone()).img, img);
        assert!(max_diff(&run("ec.distort.turbulentdisplace", &[], img.clone()).img, &img) > 1e-3);
    }

    /// #3469: Amount's hard range is After Effects' recorded valid range, -10000..10000; the
    /// slider keeps its -200..200 scrub range.
    #[test]
    fn turbulent_displace_amount_takes_the_after_effects_range() {
        let spec = crate::find("ec.distort.turbulentdisplace").unwrap();
        let amount = spec.params.iter().find(|p| p.id == "amount").unwrap();
        let ParamUi::Slider { min, max, slider_min, slider_max, .. } = amount.ui else { panic!("{:?}", amount.ui) };
        assert_eq!((min, max, slider_min, slider_max), (-10000.0, 10000.0, -200.0, 200.0));
    }

    /// #3469: at either end of Amount's range, with every displacement kind, resized or not and
    /// pinned or not, the output stays finite, in its alpha range and within the padding budget.
    #[test]
    fn turbulent_displace_extreme_amounts_stay_finite_and_bounded() {
        let img = test_img(32, 24);
        let cases = (0..9).flat_map(|kind| [(kind, 0, 0.0), (kind, 1, 0.0), (kind, 8, 0.0)]).chain([(0, 3, 1.0), (4, 14, 1.0)]);
        for amount in [-10000.0, 10000.0] {
            for (kind, pin, resize) in cases.clone() {
                if resize == 1.0 && amount < 0.0 {
                    continue;
                }
                let set = [("amount", num(amount)), ("displacement", Value::Enum(kind)), ("pinning", Value::Enum(pin)), ("resizeLayer", num(resize))];
                let o = run("ec.distort.turbulentdisplace", &set, img.clone());
                let what = format!("amount {amount} kind {kind} pinning {pin} resize {resize}");
                assert!(o.img.data.iter().all(|p| p.iter().all(|v| v.is_finite()) && (0.0..=1.0 + 1e-5).contains(&p[3])), "{what}");
                let area = u64::from(o.img.width) * u64::from(o.img.height);
                assert!(area <= 16_777_216, "{what}: {}x{}", o.img.width, o.img.height);
            }
        }
    }

    /// #3469: an Amount past the hard range, which only an expression produces, renders without
    /// overflowing the padding or the sampler's pixel positions and stays finite (a plain, a
    /// gradient and the cross kind; unpinned, pinned and locked); one that is not a number leaves
    /// the layer as it is.
    #[test]
    fn turbulent_displace_unbounded_amounts_do_not_crash() {
        let img = test_img(32, 24);
        let cases = [0, 1, 8].into_iter().flat_map(|kind| [(kind, 0, 0.0), (kind, 1, 0.0), (kind, 11, 0.0)]).chain([(0, 1, 1.0)]);
        for amount in [1e12, -1e300, f64::MAX, f64::INFINITY, f64::NEG_INFINITY] {
            for (kind, pin, resize) in cases.clone() {
                if resize == 1.0 && amount.abs() > 1e300 {
                    continue;
                }
                let set = [("amount", num(amount)), ("displacement", Value::Enum(kind)), ("pinning", Value::Enum(pin)), ("resizeLayer", num(resize))];
                let o = run("ec.distort.turbulentdisplace", &set, img.clone());
                assert!(o.img.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "{amount} kind {kind} pinning {pin} resize {resize}");
            }
        }
        for resize in [0.0, 1.0] {
            assert_eq!(run("ec.distort.turbulentdisplace", &[("amount", num(f64::NAN)), ("resizeLayer", num(resize))], img.clone()).img, img);
        }
    }

    /// #3469: a locked pinning on a layer under a buffer pixel across (a 1-pixel layer at half or
    /// third resolution, anywhere in the buffer) keeps samples inside it without its rounded
    /// bounds crossing, at any Amount.
    #[test]
    fn turbulent_displace_locked_pinning_on_a_subpixel_layer_does_not_crash() {
        let spec = crate::find("ec.distort.turbulentdisplace").unwrap();
        for amount in [-10000.0, 50.0, 10000.0] {
            let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
            params.values.insert("amount".into(), num(amount));
            params.values.insert("pinning".into(), Value::Enum(8));
            for (size, scale, offset) in [(1.0, 0.5, 0.0), (1.0, 1.0 / 3.0, -8.0), (1.0, 1.0 / 3.0, 7.0), (0.9, 1.0, -8.0), (f64::NAN, 1.0, 0.0)] {
                let ctx = EffectCtx { params: &params, time: 0.5, layer_size: [size, size], seed: 3, adjustment: false, env: Default::default() };
                let o = crate::apply(spec, &ctx, Buf { img: test_img(2, 2), offset: [offset, offset], scale });
                // A layer size that is not a number only has to render without panicking.
                assert!(size.is_nan() || o.img.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "{amount} {size} {scale} {offset}");
            }
        }
    }

    #[test]
    fn griddler_default_is_identity() {
        let img = test_img(32, 24);
        assert_eq!(run("ec.distort.ccgriddler", &[], img.clone()).img, img);
    }

    #[test]
    fn page_turn_shading_is_continuous_at_the_fold() {
        let mut img = Image::new(64, 64);
        img.data.fill([0.3, 0.2, 0.1, 0.5]);
        for direction in [0.0_f64, 90.0, 180.0, 315.0] {
            let phi = direction.to_radians();
            let n = [-phi.sin(), phi.cos()];
            for radius in [4.0, 8.0] {
                for render in 0..3 {
                    let sample = |d: f64| {
                        let out = run(
                            "ec.distort.ccpageturn",
                            &[
                                ("foldPosition", Value::Vec2([32.5 - d * n[0], 32.5 - d * n[1]])),
                                ("foldDirection", num(direction)),
                                ("foldRadius", num(radius)),
                                ("render", Value::Enum(render)),
                                ("lightDirection", num(120.0)),
                                ("backPageOpacity", num(40.0)),
                            ],
                            img.clone(),
                        );
                        out.img.get(32, 32)
                    };
                    // Both inverse maps meet at the fold. Their shading must meet too,
                    // including translucent pages and the isolated front/back modes.
                    let flat = sample(-0.001);
                    let curled = sample(0.001);
                    assert!((flat[3] - 0.5).abs() < 1e-6);
                    for i in 0..4 {
                        assert!((flat[i] - curled[i]).abs() < 0.0001, "direction {direction}, radius {radius}, render {render}: {flat:?} -> {curled:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn page_turn_removes_corner_and_keeps_far_side() {
        let img = test_img(64, 64);
        let o = run("ec.distort.ccpageturn", &[("foldRadius", num(4.0))], img.clone());
        // Bottom-right corner is lifted away; top-left untouched.
        assert!(o.img.get(63, 63)[3] < 1e-6);
        assert_eq!(o.img.get(2, 2), img.get(2, 2));
    }

    #[test]
    fn cc_lens_clears_outside() {
        let img = test_img(32, 32);
        let o = run("ec.distort.cclens", &[], img);
        assert!(o.img.get(0, 0)[3] < 1e-6);
        assert!(o.img.get(16, 16)[3] > 0.99);
    }

    /// A host whose every layer is a flat 8×8 image of `px`.
    struct FlatHost([f32; 4]);
    impl crate::EffectHost for FlatHost {
        fn layer(&self, _: u64, _: bool) -> Option<crate::LayerPixels> {
            Some(crate::LayerPixels { buf: Buf { img: Image::filled(8, 8, self.0), offset: [0.0; 2], scale: 1.0 }, size: [8.0, 8.0] })
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
    }

    #[test]
    fn displacement_map_reads_the_map_layer_and_expands_output() {
        let img = test_img(32, 24);
        // A white map layer → Red = 1 → full positive horizontal displacement everywhere.
        let host = FlatHost([1.0, 1.0, 1.0, 1.0]);
        let s = crate::find("ec.distort.displacementmap").unwrap();
        let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
        for (k, v) in [
            ("displacementMapLayer", Value::Layer(Some(7))),
            ("useForVertical", Value::Enum(10)),
            ("maxHorizontal", num(3.0)),
            ("expandOutput", Value::Bool(false)),
        ] {
            params.values.insert(k.into(), v);
        }
        for behavior in 0..3 {
            params.values.insert("displacementMapBehavior".into(), Value::Enum(behavior));
            let env = crate::EffectEnv { host: Some(&host), ..Default::default() };
            let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [32.0, 24.0], seed: 1, adjustment: false, env };
            let o = crate::apply(s, &ctx, Buf { img: img.clone(), offset: [0.0, 0.0], scale: 1.0 });
            if behavior == 0 {
                // Center Map: the 8×8 map covers only the middle; outside it nothing moves.
                assert_eq!(o.img.get(2, 2), img.get(2, 2));
                assert!((o.img.get(16, 12)[0] - img.get(19, 12)[0]).abs() < 1e-5);
            } else {
                // Stretched or tiled, the map covers the whole layer.
                assert!(
                    (o.img.get(2, 2)[0] - img.get(5, 2)[0]).abs() < 1e-5,
                    "behavior {behavior}: {:?} {:?} {:?}",
                    o.img.get(2, 2),
                    img.get(5, 2),
                    img.get(2, 2)
                );
            }
        }
        // Expand Output grows the layer by the maximum displacement.
        let o = run("ec.distort.displacementmap", &[("maxHorizontal", num(6.0))], img.clone());
        assert_eq!((o.img.width, o.img.height), (32 + 12, 24 + 12));
    }

    #[test]
    fn turbulent_displace_pinning_and_cycle_evolution() {
        let img = test_img(40, 40);
        let pinned = run("ec.distort.turbulentdisplace", &[("size", num(10.0))], img.clone());
        let free = run("ec.distort.turbulentdisplace", &[("size", num(10.0)), ("pinning", Value::Enum(0))], img.clone());
        // Pin All (the default) holds the border.
        for i in 0..40 {
            assert_eq!(pinned.img.get(i, 0), img.get(i, 0));
            assert_eq!(pinned.img.get(0, i), img.get(0, i));
        }
        assert!(max_diff(&pinned.img, &free.img) > 1e-3);
        // Cycle Evolution: evolution 0 and `cycle` revolutions render the same frame.
        let cyc = |evo: f64| {
            run(
                "ec.distort.turbulentdisplace",
                &[("evolution", num(evo)), ("evolutionOptions/cycleEvolution", Value::Bool(true)), ("evolutionOptions/cycle", num(2.0))],
                img.clone(),
            )
            .img
        };
        assert!(max_diff(&cyc(0.0), &cyc(720.0)) < 1e-4);
        assert!(max_diff(&cyc(0.0), &cyc(200.0)) > 1e-3);
        // Random Seed changes the pattern.
        let seeded = run("ec.distort.turbulentdisplace", &[("size", num(10.0)), ("evolutionOptions/randomSeed", num(5.0))], img);
        assert!(max_diff(&seeded.img, &pinned.img) > 1e-3);
        // Locked pinning: no sample comes from outside the layer (no transparent pixels pulled
        // in) and the border still holds.
        let opaque = Image::filled(40, 40, [0.5, 0.5, 0.5, 1.0]);
        let strong = [("size", num(10.0)), ("amount", num(80.0))];
        let left = run("ec.distort.turbulentdisplace", &[strong.as_slice(), &[("pinning", Value::Enum(4))]].concat(), opaque.clone());
        let locked = run("ec.distort.turbulentdisplace", &[strong.as_slice(), &[("pinning", Value::Enum(11))]].concat(), opaque.clone());
        assert!(left.img.data.iter().any(|p| p[3] < 0.99), "plain pin lets edges pull in");
        assert!(locked.img.data.iter().all(|p| p[3] > 0.999), "locked keeps everything inside");
        assert_eq!(TURBULENT_PINNING[11], "Pin Left Locked");
    }

    /// #943: every non-equivalent Evolution value renders a visibly different frame. The eased
    /// evolution axis left 0 and 37 degrees (or 360 and 400) within a hundredth of each other.
    #[test]
    fn turbulent_displace_evolution_changes_the_output() {
        // A smooth ramp (red = x, green = y) with Pin All Locked, so the frame stays opaque and
        // the difference is purely how far the pattern moved.
        let mut ramp = Image::new(64, 64);
        for y in 0..64u32 {
            for x in 0..64u32 {
                ramp.set(x, y, [x as f32 / 63.0, y as f32 / 63.0, 0.25, 1.0]);
            }
        }
        let render = |evo: f64, extra: &[(&str, Value)]| {
            let base = [("evolution", num(evo)), ("size", num(10.0)), ("pinning", Value::Enum(8))];
            run("ec.distort.turbulentdisplace", &[base.as_slice(), extra].concat(), ramp.clone()).img
        };
        let evolutions = [0.0, 37.0, 90.5, 180.0, 360.0, 400.25, 725.0, 1000.5];
        let frames: Vec<Image> = evolutions.iter().map(|&e| render(e, &[])).collect();
        for (i, a) in frames.iter().enumerate() {
            for (j, b) in frames.iter().enumerate().skip(i + 1) {
                let d = max_diff(a, b);
                assert!(d > 0.01, "evolution {} and {} differ by only {d}", evolutions[i], evolutions[j]);
            }
        }
        // Constant rate: 20 degrees next to a whole revolution (from either side) is a visible
        // step, not the rounding-error size the eased axis gave (under 0.001).
        assert!(max_diff(&frames[0], &render(20.0, &[])) > 0.02);
        assert!(max_diff(&render(340.0, &[]), &frames[4]) > 0.02);
        // 0 and 360 degrees are different frames without Cycle Evolution, and the same frame with
        // Cycle (in Revolutions) = 1, at any starting angle.
        assert!(max_diff(&frames[0], &frames[4]) > 0.01);
        let cycle = [("evolutionOptions/cycleEvolution", Value::Bool(true)), ("evolutionOptions/cycle", num(1.0))];
        assert!(max_diff(&render(0.0, &cycle), &render(360.0, &cycle)) < 1e-4);
        assert!(max_diff(&render(37.0, &cycle), &render(397.0, &cycle)) < 1e-4);
        assert!(max_diff(&render(0.0, &cycle), &render(37.0, &cycle)) > 0.01);
        // Random Seed still gives a different pattern at the same Evolution.
        assert!(max_diff(&frames[1], &render(37.0, &[("evolutionOptions/randomSeed", num(5.0))])) > 0.01);
    }

    #[test]
    fn magnify_blending_none_and_scaling() {
        let img = test_img(32, 32);
        let none = run("ec.distort.magnify", &[("size", num(6.0)), ("blendingMode", Value::Enum(0))], img.clone());
        assert!(none.img.get(0, 0)[3] < 1e-6);
        assert!(none.img.get(16, 16)[3] > 0.99);
        let std = run("ec.distort.magnify", &[("magnification", num(400.0))], img.clone());
        let soft = run("ec.distort.magnify", &[("magnification", num(400.0)), ("scaling", Value::Enum(1))], img.clone());
        assert!(max_diff(&std.img, &soft.img) > 1e-3);
        let add = run("ec.distort.magnify", &[("blendingMode", Value::Enum(2))], img);
        assert!(max_diff(&add.img, &std.img) > 1e-3);
    }

    #[test]
    fn optics_resize_grows_reversed_layers() {
        let img = test_img(32, 24);
        let set = |r: u32| vec![("fieldOfView", num(120.0)), ("reverseLensDistortion", Value::Bool(true)), ("resize", Value::Enum(r))];
        let off = run("ec.distort.opticscompensation", &set(0), img.clone());
        assert_eq!(off.img.width, 32);
        let max2 = run("ec.distort.opticscompensation", &set(1), img.clone());
        assert!(max2.img.width > 32 && max2.img.width <= 32 + 2 * 16 + 2, "{}", max2.img.width);
        let max4 = run("ec.distort.opticscompensation", &set(2), img);
        assert!(max4.img.width >= max2.img.width);
    }

    #[test]
    fn optics_optimal_pixels_fills_or_fits_the_layer() {
        let img = Image::filled(32, 24, [0.5, 0.5, 0.5, 1.0]);
        // Forward: without Optimal Pixels the corners sample outside the layer.
        let plain = run("ec.distort.opticscompensation", &[("fieldOfView", num(120.0))], img.clone());
        assert!(plain.img.get(0, 0)[3] < 0.5);
        let opt = run("ec.distort.opticscompensation", &[("fieldOfView", num(120.0)), ("optimalPixels", Value::Bool(true))], img.clone());
        assert!(opt.img.get(0, 0)[3] > 0.9 && opt.img.get(31, 23)[3] > 0.9);
        // Reverse: everything fits; Resize is ignored.
        let rev = [("fieldOfView", num(120.0)), ("reverseLensDistortion", Value::Bool(true)), ("optimalPixels", Value::Bool(true)), ("resize", Value::Enum(2))];
        let r = run("ec.distort.opticscompensation", &rev, img.clone());
        assert_eq!(r.img.width, 32);
        // The edges of the source now sit inside the layer: empty space around them.
        assert!(r.img.get(0, 0)[3] < 0.5 && r.img.get(16, 12)[3] > 0.9);
    }
}
