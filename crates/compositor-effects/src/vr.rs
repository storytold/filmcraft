//! Immersive Video effects (VR Blur, VR Chromatic Aberrations, VR Color Gradients, VR Converter,
//! VR De-Noise, VR Digital Glitch, VR Fractal Noise, VR Glow, VR Plane to Sphere, VR Rotate
//! Sphere, VR Sharpen, VR Sphere To Plane).
//!
//! All of them treat the layer as a 360° equirectangular frame (longitude across, latitude down;
//! the front, +Z, at the centre) and are **seam-aware**: filters wrap around the left/right edge,
//! continue across the poles (a column continues on the opposite meridian), and spatial filters
//! widen their horizontal footprint by 1/cos(latitude) so a blur is the same size on the sphere
//! everywhere. Stereo footage (Frame Layout: over/under or side by side) is processed per eye.
//!
//! VR Converter maps between equirectangular, cube maps (4:3 cross, 3:2 and 6:1 strips), an
//! angular fisheye ("sphere map") and a rectilinear 2D view, through a common view direction.

use std::f64::consts::PI;

use effectcraft_color::space::mul as mm;
use effectcraft_color::{BlendMode, blend_pixel, luminance};
use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use effectcraft_raster::{Image, Px};
use rayon::prelude::*;

use crate::generate::value_noise;
use crate::util::{hash1, unpremul};
use crate::{Buf, EffectCtx, EffectSpec, col, num, p, popup, slider};

type V3 = [f64; 3];

fn spec(id: &'static str, name: &'static str, params: Vec<crate::ParamSpec>, render: crate::RenderFn) -> EffectSpec {
    EffectSpec { id, name, category: "Immersive Video", params, render, gpu: false, float: true }
}

pub const FRAME_LAYOUTS: [&str; 3] = ["Monoscopic", "Stereo - Over/Under", "Stereo - Side by Side"];

fn layout_param() -> crate::ParamSpec {
    p("frameLayout", "Frame Layout", Value::Enum(0), popup(&FRAME_LAYOUTS))
}

/// The Horizontal / Vertical Field of View pair every frame-based VR effect carries: how much of
/// the sphere the frame covers (360 x 180 = the whole sphere, the default). A smaller field is a
/// partial panorama (a 180 degree dome, a front-facing half): the effect works on the full-sphere
/// canvas that frame sits in the middle of, so its seam, poles and angular sizes stay true, and
/// the result is cropped back.
fn fov_params() -> [crate::ParamSpec; 2] {
    [
        p("horizontalFieldOfView", "Horizontal Field of View", num(360.0), slider(1.0, 360.0, 1.0, 360.0, 1)),
        p("verticalFieldOfView", "Vertical Field of View", num(180.0), slider(1.0, 180.0, 1.0, 180.0, 1)),
    ]
}

/// Whether an instance of VR effect `id` uses controls only this module's CPU renderer
/// implements (a partial field of view, the output frame sizing, the finer glitch controls, ...).
/// The GPU renderer, which covers the controls every project saved before them has, declines
/// those instances.
pub fn cpu_only(id: &str, pr: &crate::Params) -> bool {
    let g = |k: &str, d: f64| pr.get(k).map(Value::as_f64).unwrap_or(d);
    let off = |k: &str, d: f64| (g(k, d) - d).abs() > 1e-9;
    let (hf, vf) = fov_of(pr);
    if hf < 360.0 || vf < 180.0 {
        return true;
    }
    match id {
        "ec.vr.converter" => off("outputFrameWidth", 0.0) || pr.b("invertRotation"),
        "ec.vr.spheretoplane" => off("inputFormat", 0.0) || off("outputFrameWidth", 0.0) || off("outputFrameRatio", 0.0) || pr.b("invertRotation"),
        "ec.vr.planetosphere" => {
            (pr.e("frameLayout") != 0 && split_eyes(pr))
                || ["stereoDisparity", "rotateProjection/tilt", "rotateProjection/pan", "rotateProjection/roll"].iter().any(|k| off(k, 0.0))
        }
        "ec.vr.fractalnoise" => ["subSettings/subTilt", "subSettings/subPan", "subSettings/subRoll"].iter().any(|k| off(k, 0.0)),
        "ec.vr.colorgradients" => off("gradientBlend", 100.0) || (6..=8).any(|i| pr.b(&format!("enablePoint{i}"))),
        "ec.vr.digitalglitch" => {
            [
                "geometryDistortionX",
                "geometryDistortionY",
                "geometryDistortionZ",
                "colorEvolution",
                "transform/translateX",
                "transform/translateY",
                "transform/translateZ",
                "subSettings/subInfluence",
                "noise/strength",
            ]
            .iter()
            .any(|k| off(k, 0.0))
                || ["poiScale", "transform/scaleX", "transform/scaleY", "transform/scaleZ"].iter().any(|k| off(k, 100.0))
                || off("poiAspect", 1.0)
        }
        _ => false,
    }
}

/// The (horizontal, vertical) field of view in degrees; a project saved before the pair existed
/// has the whole sphere.
fn fov_of(pr: &crate::Params) -> (f64, f64) {
    let g = |id: &str, d: f64| pr.get(id).map(Value::as_f64).unwrap_or(d);
    (g("horizontalFieldOfView", 360.0).clamp(1.0, 360.0), g("verticalFieldOfView", 180.0).clamp(1.0, 180.0))
}

/// Eye rectangles (x, y, w, h) of a frame.
pub fn eyes(w: u32, h: u32, layout: u32) -> Vec<(u32, u32, u32, u32)> {
    match layout {
        1 if h >= 2 => vec![(0, 0, w, h / 2), (0, h / 2, w, h - h / 2)],
        2 if w >= 2 => vec![(0, 0, w / 2, h), (w / 2, 0, w - w / 2, h)],
        _ => vec![(0, 0, w, h)],
    }
}

/// Run `f` on every eye of `img` and reassemble.
fn per_eye(img: &Image, layout: u32, f: impl Fn(&Image, usize) -> Image + Sync) -> Image {
    per_eye_to(img, layout, (img.width, img.height), |e, i, _| f(e, i))
}

/// [`per_eye`] where the result frame is `out` pixels instead of the source's size: `f` gets each
/// source eye and the size of its eye in the result, and projects straight from the source eye.
fn per_eye_to(img: &Image, layout: u32, out: (u32, u32), f: impl Fn(&Image, usize, (u32, u32)) -> Image + Sync) -> Image {
    let (src, dst) = (eyes(img.width, img.height, layout), eyes(out.0, out.1, layout));
    // A frame too small to split in the result keeps one eye on both sides.
    let (src, dst) = if src.len() == dst.len() { (src, dst) } else { (vec![(0, 0, img.width, img.height)], vec![(0, 0, out.0, out.1)]) };
    if src.len() == 1 {
        return f(img, 0, out);
    }
    let outs: Vec<Image> = src
        .par_iter()
        .zip(dst.par_iter())
        .enumerate()
        .map(|(i, (&(x, y, w, h), &(_, _, dw, dh)))| f(&img.crop(x as i64, y as i64, w, h), i, (dw, dh)))
        .collect();
    let mut res = Image::new(out.0, out.1);
    for (&(x0, y0, w, h), o) in dst.iter().zip(&outs) {
        if (o.width, o.height) != (w, h) {
            continue;
        }
        for (yy, row) in o.data.chunks(w.max(1) as usize).enumerate() {
            let start = res.idx(x0, y0 + yy as u32);
            res.data[start..start + row.len()].copy_from_slice(row);
        }
    }
    res
}

/// Where an eye of `w` x `h` pixels sits on its full-sphere canvas when the frame covers only
/// `hf` x `vf` degrees: (work scale, work eye size, canvas size, offset of the eye in the canvas).
/// A very narrow field would need a canvas many times the frame, so the work resolution drops
/// (scale below 1) to keep the canvas at most [`fov_canvas_budget`] pixels: four times the
/// frame's, after the work size is rounded to whole pixels.
struct FovCanvas {
    k: f64,
    eye: (u32, u32),
    canvas: (u32, u32),
    at: (i64, i64),
}

/// Most pixels the full-sphere canvas of a `w` x `h` eye may have for a field `fh` x `fv` times
/// smaller than the sphere: four times the eye's, but never less than the canvas of a one-pixel
/// eye (a frame only a few pixels big cannot shrink below one pixel; that canvas is at most
/// 360 x 180).
fn fov_canvas_budget(w: u32, h: u32, fh: f64, fv: f64) -> u64 {
    let one = (fh.round().max(1.0) as u64).saturating_mul(fv.round().max(1.0) as u64);
    (u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4)).max(one)
}

fn fov_canvas(w: u32, h: u32, hf: f64, vf: f64) -> FovCanvas {
    let (fh, fv) = (360.0 / hf.clamp(1.0, 360.0), 180.0 / vf.clamp(1.0, 180.0));
    let budget = fov_canvas_budget(w, h, fh, fv);
    let size = |k: f64| {
        let (sw, sh) = (((w as f64 * k).round() as u32).clamp(1, w.max(1)), ((h as f64 * k).round() as u32).clamp(1, h.max(1)));
        let (cw, ch) = (((sw as f64 * fh).round() as u32).max(sw), ((sh as f64 * fv).round() as u32).max(sh));
        ((sw, sh), (cw, ch))
    };
    let mut k = if fh * fv > 4.0 { (4.0 / (fh * fv)).sqrt() } else { 1.0 };
    let (mut eye, mut canvas) = size(k);
    // Rounding to whole pixels, and the one-pixel minimum, can push the canvas past the budget:
    // shrink the work scale until it fits (a one-pixel eye always does).
    for _ in 0..32 {
        let px = u64::from(canvas.0) * u64::from(canvas.1);
        if px <= budget {
            break;
        }
        k *= (budget as f64 / px as f64).sqrt() * 0.99;
        (eye, canvas) = size(k);
    }
    if u64::from(canvas.0) * u64::from(canvas.1) > budget {
        (eye, canvas) = size(0.0);
        k = f64::from(eye.0) / f64::from(w.max(1));
    }
    let at = (i64::from((canvas.0 - eye.0) / 2), i64::from((canvas.1 - eye.1) / 2));
    FovCanvas { k, eye, canvas, at }
}

/// [`per_eye`] for a frame covering only part of the sphere (see [`fov_params`]): each eye is
/// placed in the middle of a transparent full-sphere canvas, `f` runs on that, and the middle is
/// cropped back out. `f` also gets the work scale (1 unless the field is very narrow, see
/// [`FovCanvas`]) for its pixel-sized controls.
fn per_eye_fov(ctx: &EffectCtx, img: &Image, f: impl Fn(&Image, usize, f64) -> Image + Sync) -> Image {
    let (hf, vf) = fov_of(ctx.params);
    per_eye(img, layout(ctx), |e, i| {
        // An empty eye has nothing to filter (and the filters index into their input).
        if e.width == 0 || e.height == 0 {
            return e.clone();
        }
        if hf >= 360.0 && vf >= 180.0 {
            return f(e, i, 1.0);
        }
        let c = fov_canvas(e.width, e.height, hf, vf);
        let small;
        let src = if c.k < 1.0 {
            small = effectcraft_raster::warp::resample(e, c.eye.0, c.eye.1);
            &small
        } else {
            e
        };
        let out = f(&src.crop(-c.at.0, -c.at.1, c.canvas.0, c.canvas.1), i, c.k).crop(c.at.0, c.at.1, c.eye.0, c.eye.1);
        if c.k < 1.0 { effectcraft_raster::warp::resample(&out, e.width, e.height) } else { out }
    })
}

/// [`per_eye_fov`] for a generator that makes the eye-sized result directly: `f` gets the eye, the
/// work scale, the size of the full-sphere canvas the eye sits in and the eye's origin on it, and
/// returns an image of the eye's size, using the canvas size and origin only to turn a pixel
/// into a direction. Nothing outside the eye is generated.
fn per_eye_fov_crop(ctx: &EffectCtx, img: &Image, f: impl Fn(&Image, usize, f64, (u32, u32), (i64, i64)) -> Image + Sync) -> Image {
    let (hf, vf) = fov_of(ctx.params);
    per_eye(img, layout(ctx), |e, i| {
        if e.width == 0 || e.height == 0 {
            return e.clone();
        }
        if hf >= 360.0 && vf >= 180.0 {
            return f(e, i, 1.0, (e.width, e.height), (0, 0));
        }
        let c = fov_canvas(e.width, e.height, hf, vf);
        if c.k < 1.0 {
            let small = effectcraft_raster::warp::resample(e, c.eye.0, c.eye.1);
            effectcraft_raster::warp::resample(&f(&small, i, c.k, c.canvas, c.at), e.width, e.height)
        } else {
            f(e, i, c.k, c.canvas, c.at)
        }
    })
}

// sphere geometry

#[inline]
fn norm(v: V3) -> V3 {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-300);
    [v[0] / l, v[1] / l, v[2] / l]
}

#[inline]
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Direction (y up, +z front) of an equirectangular position in pixels.
#[inline]
pub fn equi_dir(x: f64, y: f64, w: f64, h: f64) -> V3 {
    let lon = (x / w - 0.5) * 2.0 * PI;
    let lat = (0.5 - y / h) * PI;
    [lat.cos() * lon.sin(), lat.sin(), lat.cos() * lon.cos()]
}

/// Equirectangular pixel position of a direction.
#[inline]
pub fn equi_px(d: V3, w: f64, h: f64) -> (f64, f64) {
    let lon = d[0].atan2(d[2]);
    let lat = d[1].clamp(-1.0, 1.0).asin();
    ((lon / (2.0 * PI) + 0.5) * w, (0.5 - lat / PI) * h)
}

/// Bilinear sample of an equirectangular image: wraps horizontally, continues over the poles.
pub fn sample_equi(img: &Image, x: f64, y: f64) -> Px {
    let (w, h) = (img.width as i64, img.height as i64);
    if w == 0 || h == 0 {
        return [0.0; 4];
    }
    let fx = x - 0.5;
    let fy = y - 0.5;
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
    let at = |xi: i64, yi: i64| -> Px {
        let (mut xi, mut yi) = (xi, yi);
        if yi < 0 {
            yi = -1 - yi;
            xi += w / 2;
        } else if yi >= h {
            yi = 2 * h - 1 - yi;
            xi += w / 2;
        }
        img.data[(yi.clamp(0, h - 1) * w + xi.rem_euclid(w)) as usize]
    };
    let (x0, y0) = (x0 as i64, y0 as i64);
    let (a, b, c, d) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
    let mut o = [0.0f32; 4];
    for k in 0..4 {
        let top = a[k] + (b[k] - a[k]) * tx;
        let bot = c[k] + (d[k] - c[k]) * tx;
        o[k] = top + (bot - top) * ty;
    }
    o
}

/// Rotation matrix (row-major) for tilt (about X), pan (about Y) and roll (about Z), degrees:
/// R = Ry(pan) · Rx(tilt) · Rz(roll).
pub fn rotation(tilt: f64, pan: f64, roll: f64) -> [[f64; 3]; 3] {
    let (a, b, c) = (tilt.to_radians(), pan.to_radians(), roll.to_radians());
    let rx = [[1.0, 0.0, 0.0], [0.0, a.cos(), -a.sin()], [0.0, a.sin(), a.cos()]];
    let ry = [[b.cos(), 0.0, b.sin()], [0.0, 1.0, 0.0], [-b.sin(), 0.0, b.cos()]];
    let rz = [[c.cos(), -c.sin(), 0.0], [c.sin(), c.cos(), 0.0], [0.0, 0.0, 1.0]];
    mm(&ry, &mm(&rx, &rz))
}

#[inline]
fn mv(m: &[[f64; 3]; 3], v: V3) -> V3 {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}

#[inline]
fn mtv(m: &[[f64; 3]; 3], v: V3) -> V3 {
    [m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2], m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2], m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2]]
}

/// VR Converter's projections / layouts. Cube-map Facebook 3:2 and Cube-map EAC 3:2 put
/// left, front, right over bottom, back, top (EAC with equi-angular faces); Fisheye
/// (FullDome) is an angular fisheye looking up at the zenith with the front at the bottom.
pub const PROJECTIONS: [&str; 9] = [
    "Equirectangular 2:1",
    "Cube-map 4:3",
    "Cube-map Pano2VR 3:2",
    "Cube-map GearVR 6:1",
    "Sphere-map",
    "2D Source",
    "Cube-map Facebook 3:2",
    "Cube-map EAC 3:2",
    "Fisheye (FullDome)",
];

/// Cube faces: (forward, right, up).
const FACES: [(V3, V3, V3); 6] = [
    ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),  // +X right
    ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),  // -X left
    ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]),  // +Y top
    ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),  // -Y bottom
    ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),   // +Z front
    ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]), // -Z back
];

/// Grid size and the (column, row) of each face (+X, −X, +Y, −Y, +Z, −Z) for a cube layout.
fn cube_grid(kind: u32) -> ((u32, u32), [(u32, u32); 6]) {
    match kind {
        // Horizontal cross: top over the front; left, front, right, back across the middle.
        1 => ((4, 3), [(2, 1), (0, 1), (1, 0), (1, 2), (1, 1), (3, 1)]),
        // 3 × 2: right, left, top / bottom, front, back.
        2 => ((3, 2), [(0, 0), (1, 0), (2, 0), (0, 1), (1, 1), (2, 1)]),
        // 3 × 2: left, front, right / bottom, back, top (Facebook, EAC).
        6 | 7 => ((3, 2), [(2, 0), (0, 0), (2, 1), (0, 1), (1, 0), (1, 1)]),
        // 6 × 1 strip in face order.
        _ => ((6, 1), [(0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (5, 0)]),
    }
}

pub(crate) const FULL_DOME: u32 = 8;

/// A projection: frame position (pixels) ↔ view direction.
#[derive(Clone, Copy, Debug)]
pub struct Proj {
    pub kind: u32,
    /// Field of view in degrees for the sphere map, 2D and FullDome projections.
    pub fov: f64,
}

impl Proj {
    /// Whether both projections map the frame identically before any rotation.
    pub fn same_projection(self, other: Self) -> bool {
        self.kind == other.kind && (!matches!(self.kind, 4 | 5 | FULL_DOME) || self.fov == other.fov)
    }

    /// Direction seen at frame position (x, y) of a `w`×`h` frame (None outside the image).
    pub fn dir(&self, x: f64, y: f64, w: f64, h: f64) -> Option<V3> {
        match self.kind {
            0 => Some(equi_dir(x, y, w, h)),
            1..=3 | 6 | 7 => {
                let ((gw, gh), cells) = cube_grid(self.kind);
                let (cw, ch) = (w / gw as f64, h / gh as f64);
                let (cx, cy) = ((x / cw).floor(), (y / ch).floor());
                let f = cells.iter().position(|&(c, r)| c as f64 == cx && r as f64 == cy)?;
                let mut a = (x - cx * cw) / cw * 2.0 - 1.0;
                let mut b = (y - cy * ch) / ch * 2.0 - 1.0;
                if self.kind == 7 {
                    // Equi-angular faces: positions are linear in angle.
                    a = (a * std::f64::consts::FRAC_PI_4).tan();
                    b = (b * std::f64::consts::FRAC_PI_4).tan();
                }
                let (fw, r, u) = FACES[f];
                Some(norm([fw[0] + a * r[0] - b * u[0], fw[1] + a * r[1] - b * u[1], fw[2] + a * r[2] - b * u[2]]))
            }
            FULL_DOME => {
                // Angular fisheye centred on the zenith (+Y), front at the bottom.
                let half = (self.fov.clamp(1.0, 360.0) / 2.0).to_radians();
                let s = w.min(h) / 2.0;
                let (u, v) = ((x - w / 2.0) / s, (y - h / 2.0) / s);
                let r = (u * u + v * v).sqrt();
                if r > 1.0 {
                    return None;
                }
                let th = r * half;
                let (cu, cv) = if r > 1e-12 { (u / r, v / r) } else { (0.0, 0.0) };
                // Local: forward = +Y, image right = +X, image down = +Z.
                Some([th.sin() * cu, th.cos(), th.sin() * cv])
            }
            4 => {
                // Angular fisheye centred on +Z; radius ∝ angle, `fov` across the image width.
                let half = (self.fov.clamp(1.0, 360.0) / 2.0).to_radians();
                let s = w.min(h) / 2.0;
                let (u, v) = ((x - w / 2.0) / s, (h / 2.0 - y) / s);
                let r = (u * u + v * v).sqrt();
                if r > 1.0 {
                    return None;
                }
                let th = r * half;
                let (cu, cv) = if r > 1e-12 { (u / r, v / r) } else { (0.0, 0.0) };
                Some([th.sin() * cu, th.sin() * cv, th.cos()])
            }
            _ => {
                let t = (self.fov.clamp(1.0, 179.0) / 2.0).to_radians().tan();
                let u = (x / w * 2.0 - 1.0) * t;
                let v = (1.0 - y / h * 2.0) * t * h / w;
                Some(norm([u, v, 1.0]))
            }
        }
    }

    /// Frame position (pixels) of direction `d`, and for cube maps the face rectangle to clamp
    /// samples into. None when the direction is not visible.
    pub fn pos(&self, d: V3, w: f64, h: f64) -> Option<(f64, f64, Option<[f64; 4]>)> {
        match self.kind {
            0 => {
                let (x, y) = equi_px(d, w, h);
                Some((x, y, None))
            }
            1..=3 | 6 | 7 => {
                let f = (0..6).max_by(|&i, &j| dot(d, FACES[i].0).total_cmp(&dot(d, FACES[j].0)))?;
                let (fw, r, u) = FACES[f];
                let k = dot(d, fw);
                let (mut a, mut b) = (dot(d, r) / k, -dot(d, u) / k);
                if self.kind == 7 {
                    a = a.atan() / std::f64::consts::FRAC_PI_4;
                    b = b.atan() / std::f64::consts::FRAC_PI_4;
                }
                let ((gw, gh), cells) = cube_grid(self.kind);
                let (cw, ch) = (w / gw as f64, h / gh as f64);
                let (c, rr) = cells[f];
                let (x0, y0) = (c as f64 * cw, rr as f64 * ch);
                Some((x0 + (a + 1.0) * 0.5 * cw, y0 + (b + 1.0) * 0.5 * ch, Some([x0, y0, x0 + cw, y0 + ch])))
            }
            FULL_DOME => {
                let half = (self.fov.clamp(1.0, 360.0) / 2.0).to_radians();
                let l = d[0].hypot(d[2]);
                let th = l.atan2(d[1]);
                if th > half + 1e-9 {
                    return None;
                }
                let s = w.min(h) / 2.0;
                let r = th / half;
                let (cu, cv) = if l > 1e-12 { (d[0] / l, d[2] / l) } else { (0.0, 0.0) };
                Some((w / 2.0 + cu * r * s, h / 2.0 + cv * r * s, None))
            }
            4 => {
                let half = (self.fov.clamp(1.0, 360.0) / 2.0).to_radians();
                let th = d[2].clamp(-1.0, 1.0).acos();
                if th > half + 1e-9 {
                    return None;
                }
                let s = w.min(h) / 2.0;
                let r = th / half;
                let l = (d[0] * d[0] + d[1] * d[1]).sqrt();
                let (cu, cv) = if l > 1e-12 { (d[0] / l, d[1] / l) } else { (0.0, 0.0) };
                Some((w / 2.0 + cu * r * s, h / 2.0 - cv * r * s, None))
            }
            _ => {
                if d[2] <= 1e-9 {
                    return None;
                }
                let t = (self.fov.clamp(1.0, 179.0) / 2.0).to_radians().tan();
                let u = d[0] / d[2] / t;
                let v = d[1] / d[2] / (t * h / w);
                if u.abs() > 1.0 || v.abs() > 1.0 {
                    return None;
                }
                Some(((u + 1.0) * 0.5 * w, (1.0 - v) * 0.5 * h, None))
            }
        }
    }

    /// Sample image `img` (in this projection) in direction `d`.
    pub fn sample(&self, img: &Image, d: V3) -> Px {
        let (w, h) = (img.width as f64, img.height as f64);
        match self.pos(d, w, h) {
            None => [0.0; 4],
            Some((x, y, r)) => self.sample_at(img, x, y, r),
        }
    }

    /// Sample image `img` (in this projection) at frame position (x, y), staying inside the cube
    /// face `r` when there is one (see [`Proj::pos`]).
    fn sample_at(&self, img: &Image, x: f64, y: f64, r: Option<[f64; 4]>) -> Px {
        match r {
            None => {
                if self.kind == 0 {
                    sample_equi(img, x, y)
                } else {
                    img.sample_bilinear_clamped(x, y)
                }
            }
            Some(r) => {
                // Stay inside the face so neighbouring faces don't bleed in: clamp to the pixel centres
                // inside it, lower edge inclusive and upper edge exclusive like `Proj::dir` assigns
                // them (a face edge off the pixel grid must not pull in the pixel it cuts through).
                // A face under one pixel wide or high collapses to its centre (reversed
                // bounds would panic in `clamp`).
                let inset = |v: f64, lo: f64, hi: f64| if hi - lo >= 1.0 { v.clamp((lo - 0.5).ceil() + 0.5, (hi - 0.5).ceil() - 0.5) } else { (lo + hi) / 2.0 };
                let x = inset(x, r[0], r[2]);
                let y = inset(y, r[1], r[3]);
                img.sample_bilinear_clamped(x, y)
            }
        }
    }
}

/// Re-project `src` (in `from`) into a `w`×`h` frame in `to`, rotating the view by `rot`
/// (output direction → source direction = rotᵀ · d).
pub fn convert(src: &Image, from: Proj, to: Proj, w: u32, h: u32, rot: Option<&[[f64; 3]; 3]>) -> Image {
    let mut out = Image::new(w, h);
    let (fw, fh) = (w as f64, h as f64);
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            *px = match to.dir(x as f64 + 0.5, y as f64 + 0.5, fw, fh) {
                Some(d) => {
                    let d = match rot {
                        Some(m) => mtv(m, d),
                        None => d,
                    };
                    from.sample(src, d)
                }
                None => [0.0; 4],
            };
        }
    });
    out
}

/// Most sub-samples per output pixel along each axis when [`convert_filtered`] shrinks.
const MAX_FOOTPRINT_TAPS: usize = 8;

/// A source position and the cube face to stay in (see [`Proj::pos`]); None when not visible.
type SrcPos = Option<(f64, f64, Option<[f64; 4]>)>;

/// [`convert`] that keeps minification filtering: where an output pixel covers more than one
/// source pixel (a large panorama rendered to a smaller frame, or a part of the projection that
/// is squeezed), it averages a grid of samples spread over that pixel's footprint in the source
/// instead of reading one bilinear sample, so fine detail averages out rather than aliasing or
/// disappearing. The footprint is measured from the source positions of the neighbouring output
/// pixels, and every sample stays in the source eye it is given and in the cube face the pixel's
/// centre falls in. Where the source is not shrunk this is exactly [`convert`].
pub fn convert_filtered(src: &Image, from: Proj, to: Proj, w: u32, h: u32, rot: Option<&[[f64; 3]; 3]>) -> Image {
    let mut out = Image::new(w, h);
    let (fw, fh) = (w as f64, h as f64);
    let (sw, sh) = (src.width as f64, src.height as f64);
    // Source position (and cube face) seen at output position (x, y).
    let at = |x: f64, y: f64| -> SrcPos {
        let d = to.dir(x, y, fw, fh)?;
        let d = match rot {
            Some(m) => mtv(m, d),
            None => d,
        };
        from.pos(d, sw, sh)
    };
    // Source step between two output positions, when both are visible and on the same face.
    let step = |a: &SrcPos, b: &SrcPos| -> Option<[f64; 2]> {
        let (&(ax, ay, ar), &(bx, by, br)) = (a.as_ref()?, b.as_ref()?);
        if ar != br {
            return None;
        }
        let mut dx = bx - ax;
        if from.kind == 0 && sw > 0.0 {
            // Equirectangular wraps around: the short way round the seam.
            dx = (dx + sw / 2.0).rem_euclid(sw) - sw / 2.0;
        }
        Some([dx, by - ay])
    };
    let taps = |j: [f64; 2]| {
        let n = j[0].hypot(j[1]).round();
        if n.is_finite() { (n as usize).clamp(1, MAX_FOOTPRINT_TAPS) } else { 1 }
    };
    out.rows_mut().for_each(|(y, row)| {
        let cy = y as f64 + 0.5;
        // This row's positions (one past the end, for the last pixel's step) and the next row's.
        let here: Vec<SrcPos> = (0..=row.len()).map(|x| at(x as f64 + 0.5, cy)).collect();
        let below: Vec<SrcPos> = (0..row.len()).map(|x| at(x as f64 + 0.5, cy + 1.0)).collect();
        for (x, px) in row.iter_mut().enumerate() {
            let Some(Some((sx, sy, r))) = here.get(x).copied() else {
                *px = [0.0; 4];
                continue;
            };
            let p0 = Some((sx, sy, r));
            let jx = here
                .get(x + 1)
                .and_then(|n| step(&p0, n))
                .or_else(|| x.checked_sub(1).and_then(|i| here.get(i)).and_then(|p| step(p, &p0)))
                .unwrap_or([0.0; 2]);
            let jy = below.get(x).and_then(|n| step(&p0, n)).or_else(|| step(&at(x as f64 + 0.5, cy - 1.0), &p0)).unwrap_or([0.0; 2]);
            let (nx, ny) = (taps(jx), taps(jy));
            if nx == 1 && ny == 1 {
                *px = from.sample_at(src, sx, sy, r);
                continue;
            }
            let mut acc = [0.0f32; 4];
            for j in 0..ny {
                let v = (j as f64 + 0.5) / ny as f64 - 0.5;
                for i in 0..nx {
                    let u = (i as f64 + 0.5) / nx as f64 - 0.5;
                    let s = from.sample_at(src, sx + jx[0] * u + jy[0] * v, sy + jx[1] * u + jy[1] * v, r);
                    for (a, c) in acc.iter_mut().zip(s) {
                        *a += c;
                    }
                }
            }
            let inv = 1.0 / (nx * ny) as f32;
            *px = acc.map(|a| a * inv);
        }
    });
    out
}

// seam-aware filters

/// Horizontal box mean with wrap-around, radius `r` (pixels, ≤ w/2) on one row.
fn box_row_wrap(src: &[Px], dst: &mut [Px], r: usize) {
    let n = src.len();
    if n == 0 {
        return;
    }
    if r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let r = r.min((n - 1) / 2);
    if r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let k = (2 * r + 1) as f64;
    let mut acc = [0.0f64; 4];
    for i in 0..=2 * r {
        let p = src[(i + n - r) % n];
        for c in 0..4 {
            acc[c] += p[c] as f64;
        }
    }
    for x in 0..n {
        for c in 0..4 {
            dst[x][c] = (acc[c] / k) as f32;
        }
        let add = src[(x + r + 1) % n];
        let sub = src[(x + n - r) % n];
        for c in 0..4 {
            acc[c] += add[c] as f64 - sub[c] as f64;
        }
    }
}

/// Vertical box mean with pole continuation, radius `r`, over all columns.
fn box_cols_pole(img: &Image, r: usize) -> Image {
    let (w, h) = (img.width as usize, img.height as usize);
    if r == 0 || h == 0 {
        return img.clone();
    }
    let at = |x: usize, y: i64| -> Px {
        let (mut x, mut y) = (x, y);
        if y < 0 {
            y = -1 - y;
            x = (x + w / 2) % w;
        } else if y >= h as i64 {
            y = 2 * h as i64 - 1 - y;
            x = (x + w / 2) % w;
        }
        img.data[y.clamp(0, h as i64 - 1) as usize * w + x]
    };
    let k = (2 * r + 1) as f64;
    let cols: Vec<Vec<Px>> = (0..w)
        .into_par_iter()
        .map(|x| {
            let mut out = vec![[0.0f32; 4]; h];
            let mut acc = [0.0f64; 4];
            for j in -(r as i64)..=(r as i64) {
                let p = at(x, j);
                for c in 0..4 {
                    acc[c] += p[c] as f64;
                }
            }
            for y in 0..h {
                for c in 0..4 {
                    out[y][c] = (acc[c] / k) as f32;
                }
                let add = at(x, y as i64 + r as i64 + 1);
                let sub = at(x, y as i64 - r as i64);
                for c in 0..4 {
                    acc[c] += add[c] as f64 - sub[c] as f64;
                }
            }
            out
        })
        .collect();
    let mut out = Image::new(img.width, img.height);
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            *px = cols[x][y];
        }
    });
    out
}

/// Gaussian-like blur of an equirectangular image with standard deviation `sigma` pixels at
/// the equator (3 box passes per axis), wrapping at the seam and continuing over the poles.
pub fn sphere_blur(img: &Image, sigma: f64) -> Image {
    if sigma < 0.1 || img.is_empty() {
        return img.clone();
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let radii = crate::util::box_radii(sigma, 3);
    let mut cur = img.clone();
    let mut tmp = Image::new(img.width, img.height);
    for &r in &radii {
        tmp.rows_mut().for_each(|(y, row)| {
            let lat = (0.5 - (y as f64 + 0.5) / h as f64) * PI;
            let rr = ((r as f64) / lat.cos().max(1e-3)).round().min((w / 2) as f64) as usize;
            box_row_wrap(&cur.data[y * w..(y + 1) * w], row, rr);
        });
        std::mem::swap(&mut cur, &mut tmp);
    }
    for &r in &radii {
        cur = box_cols_pole(&cur, r);
    }
    cur
}

// effects

fn layout(ctx: &EffectCtx) -> u32 {
    ctx.params.e("frameLayout")
}

fn vr_blur(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let s = ctx.params.f("blurriness").max(0.0) * b.scale * 0.5;
    if s < 0.1 {
        return b;
    }
    b.img = per_eye_fov(ctx, &b.img, |e, _, k| sphere_blur(e, s * k));
    b
}

fn vr_sharpen(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let amt = ctx.params.f("sharpenAmount") as f32 / 100.0;
    if amt == 0.0 {
        return b;
    }
    let s = (1.5 * b.scale).max(0.5);
    b.img = per_eye_fov(ctx, &b.img, |e, _, k| {
        let bl = sphere_blur(e, s * k);
        let mut o = e.clone();
        o.data.par_iter_mut().zip(bl.data.par_iter()).for_each(|(p, q)| {
            for c in 0..3 {
                p[c] = (p[c] + (p[c] - q[c]) * amt).clamp(0.0, p[3].max(0.0) * 4.0);
            }
        });
        o
    });
    b
}

fn vr_denoise(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let level = ctx.params.f("noiseLevel").max(0.0) / 100.0;
    if level <= 0.0 {
        return b;
    }
    let r_at = |k: f64| ((1.0 + level * 4.0) * b.scale * k).max(1.0) as usize;
    if ctx.params.e("noiseType") == 1 {
        // Salt-and-pepper speckles: a median removes isolated outliers outright.
        let mr_at = |k: f64| ((level * 3.0 * b.scale * k).round() as usize).max(1);
        b.img = per_eye_fov(ctx, &b.img, |e, _, k| crate::noise::median_image(e, mr_at(k)));
        return b;
    }
    let eps = (level * level * 0.02) as f32;
    let detail = (ctx.params.f("detail") / 100.0).clamp(0.0, 1.0) as f32;
    b.img = per_eye_fov(ctx, &b.img, |e, _, k| {
        let r = r_at(k);
        // Guided filter (self-guided, per channel) on a frame padded with wrapped / pole-continued
        // pixels so the seam and poles are filtered like any other place.
        let pad = r * 2 + 1;
        let padded = wrap_pad(e, pad);
        let guide = crate::util::Plane::luma(&padded);
        let ch = crate::util::split(&padded);
        let f: Vec<crate::util::Plane> = ch.par_iter().map(|c| crate::util::guided_filter(&guide, c, r, eps.max(1e-6))).collect();
        let joined = crate::util::join(&[f[0].clone(), f[1].clone(), f[2].clone(), f[3].clone()]);
        let mut o = joined.crop(pad as i64, pad as i64, e.width, e.height);
        o.data.par_iter_mut().zip(e.data.par_iter()).for_each(|(p, s)| {
            for c in 0..4 {
                p[c] = p[c] + (s[c] - p[c]) * detail;
            }
            p[3] = p[3].clamp(0.0, 1.0);
            for c in 0..3 {
                p[c] = p[c].max(0.0);
            }
        });
        o
    });
    b
}

/// Pad an equirectangular image by `pad` pixels: wrapped columns, pole-continued rows.
pub fn wrap_pad(img: &Image, pad: usize) -> Image {
    if img.width == 0 || img.height == 0 {
        return img.clone();
    }
    let (w, h) = (img.width as i64, img.height as i64);
    let p = pad as i64;
    let mut out = Image::new((w + 2 * p) as u32, (h + 2 * p) as u32);
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (mut sx, mut sy) = (x as i64 - p, y as i64 - p);
            if sy < 0 {
                sy = -1 - sy;
                sx += w / 2;
            } else if sy >= h {
                sy = 2 * h - 1 - sy;
                sx += w / 2;
            }
            *px = img.data[(sy.clamp(0, h - 1) * w + sx.rem_euclid(w.max(1))) as usize];
        }
    });
    out
}

fn vr_glow(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let th = ctx.params.f("luminanceThreshold") as f32 / 100.0;
    let radius = ctx.params.f("glowRadius").max(0.0) * b.scale;
    let bright = ctx.params.f("glowBrightness") as f32 / 100.0;
    let sat = ctx.params.f("glowSaturation") as f32 / 100.0;
    let tint = ctx.params.b("useTintColor");
    let tc = ctx.params.color("tintColor");
    if bright <= 0.0 {
        return b;
    }
    b.img = per_eye_fov(ctx, &b.img, |e, _, k| {
        let mut hi = e.clone();
        hi.data.par_iter_mut().for_each(|p| {
            let (c, a) = unpremul(*p);
            let l = luminance(c[0], c[1], c[2]);
            let k = if l > th { ((l - th) / (1.0 - th).max(1e-3)).min(4.0) } else { 0.0 };
            let mut c = c.map(|v| v * k);
            let lc = luminance(c[0], c[1], c[2]);
            c = c.map(|v| lc + (v - lc) * sat);
            if tint {
                c = [lc * tc[0], lc * tc[1], lc * tc[2]];
            }
            *p = [c[0] * a, c[1] * a, c[2] * a, a * k.min(1.0)];
        });
        let g = sphere_blur(&hi, (radius * k * 0.5).max(0.5));
        let mut o = e.clone();
        o.data.par_iter_mut().zip(g.data.par_iter()).for_each(|(p, q)| {
            for c in 0..3 {
                p[c] += q[c] * bright;
            }
            p[3] = (p[3] + q[3] * bright).min(1.0);
        });
        o
    });
    b
}

fn rot_params(ctx: &EffectCtx) -> [[f64; 3]; 3] {
    rotation(ctx.params.f("tilt"), ctx.params.f("pan"), ctx.params.f("roll"))
}

/// The inverse of a rotation is its transpose.
fn transpose(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    [[m[0][0], m[1][0], m[2][0]], [m[0][1], m[1][1], m[2][1]], [m[0][2], m[1][2], m[2][2]]]
}

/// `id` as a number, `default` when the instance has no such parameter (saved before it existed).
fn gf(ctx: &EffectCtx, id: &str, default: f64) -> f64 {
    ctx.params.get(id).map(Value::as_f64).unwrap_or(default)
}

/// Output Frame Width: the size of the frame re-rendered `width` layer pixels wide (0 = as the
/// layer is), keeping its aspect, and the factor it grows by. The projection is rendered straight
/// at that size from the original pixels (the source is never resampled first, which would blur
/// cube-map face edges into their neighbours); the buffer's scale grows with it, so the layer
/// keeps its size and the conversion gets more (or fewer) pixels to work with.
fn frame_target(b: &Buf, width: f64) -> Option<(u32, u32, f64)> {
    if width < 1.0 || b.img.width == 0 || b.img.height == 0 {
        return None;
    }
    let w = (width * b.scale).round().clamp(16.0, 16384.0);
    let k = w / b.img.width as f64;
    let h = (b.img.height as f64 * k).round().max(1.0);
    if w * h > 1.0e8 || (k - 1.0).abs() < 1e-9 {
        return None;
    }
    Some((w as u32, h as u32, k))
}

/// Make `b` describe a frame that was rendered at the [`frame_target`] size.
fn grow_frame(b: &mut Buf, target: Option<(u32, u32, f64)>) {
    if let Some((_, _, k)) = target {
        b.scale *= k;
        b.offset = [b.offset[0] * k, b.offset[1] * k];
    }
}

fn vr_rotate(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let (t, pn, r) = (ctx.params.f("tilt"), ctx.params.f("pan"), ctx.params.f("roll"));
    if t == 0.0 && pn == 0.0 && r == 0.0 {
        return b;
    }
    let mut m = rot_params(ctx);
    if ctx.params.b("invertRotation") {
        m = transpose(m);
    }
    let eq = Proj { kind: 0, fov: 360.0 };
    b.img = per_eye_fov(ctx, &b.img, |e, _, _| convert(e, eq, eq, e.width, e.height, Some(&m)));
    b
}

/// Resolve the same VR Converter parameters for both renderers. Existing FullDome projects
/// used 180°, independently of the generic horizontal FOV saved on the instance.
pub fn converter_projections(params: &crate::Params) -> [Proj; 2] {
    [("sourceProjection", "sourceHorizontalFov", "sourceFullDomeFov"), ("targetProjection", "targetHorizontalFov", "targetFullDomeFov")].map(
        |(projection, horizontal_fov, dome_fov)| {
            let kind = params.e(projection);
            let fov = if kind == FULL_DOME { params.get(dome_fov).map(Value::as_f64).unwrap_or(180.0) } else { params.f(horizontal_fov) };
            Proj { kind, fov }
        },
    )
}

fn vr_converter(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let [from, to] = converter_projections(ctx.params);
    let (t, pn, r) = (ctx.params.f("tilt"), ctx.params.f("pan"), ctx.params.f("roll"));
    let width = gf(ctx, "outputFrameWidth", 0.0);
    if width < 1.0 && from.same_projection(to) && t == 0.0 && pn == 0.0 && r == 0.0 {
        return b;
    }
    let mut m = rot_params(ctx);
    if ctx.params.b("invertRotation") {
        m = transpose(m);
    }
    let target = frame_target(&b, width);
    let size = target.map_or((b.img.width, b.img.height), |(w, h, _)| (w, h));
    // A frame of another size keeps minification filtering (the GPU renderer never resizes, so
    // frame-sized conversions stay as it renders them).
    let resized = target.is_some();
    b.img =
        per_eye_to(
            &b.img,
            layout(ctx),
            size,
            |e, _, (dw, dh)| {
                if resized { convert_filtered(e, from, to, dw, dh, Some(&m)) } else { convert(e, from, to, dw, dh, Some(&m)) }
            },
        );
    grow_frame(&mut b, target);
    b
}

fn vr_sphere_to_plane(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let fov = ctx.params.f("horizontalFov");
    let mut m = rot_params(ctx);
    if ctx.params.b("invertRotation") {
        m = transpose(m);
    }
    // Input Format: the layout the sphere arrives in (equirectangular unless told otherwise).
    let kind = (gf(ctx, "inputFormat", 0.0).max(0.0) as u32).min(PROJECTIONS.len() as u32 - 1);
    let from = Proj { kind, fov: if kind == 5 { 90.0 } else { 180.0 } };
    let flat = Proj { kind: 5, fov };
    let ratio = gf(ctx, "outputFrameRatio", 0.0);
    let target = frame_target(&b, gf(ctx, "outputFrameWidth", 0.0));
    let size = target.map_or((b.img.width, b.img.height), |(w, h, _)| (w, h));
    b.img = per_eye_to(&b.img, layout(ctx), size, |e, _, (w, h)| {
        if w == 0 || h == 0 {
            return Image::new(w, h);
        }
        // Output Frame Ratio: a frame of that width : height fitted in the middle of the layer.
        let (fw, fh) = if ratio > 0.0 {
            let r = ratio.clamp(0.05, 20.0);
            if w as f64 / h.max(1) as f64 > r { (((h as f64 * r).round() as u32).clamp(1, w), h) } else { (w, ((w as f64 / r).round() as u32).clamp(1, h)) }
        } else {
            (w, h)
        };
        // As in VR Converter, a resized frame keeps minification filtering.
        let view = if target.is_some() { convert_filtered(e, from, flat, fw, fh, Some(&m)) } else { convert(e, from, flat, fw, fh, Some(&m)) };
        if (fw, fh) == (w, h) {
            return view;
        }
        let mut out = Image::new(w, h);
        let (x0, y0) = ((w - fw) / 2, (h - fh) / 2);
        for (yy, row) in view.data.chunks(fw.max(1) as usize).enumerate() {
            let start = out.idx(x0, y0 + yy as u32);
            out.data[start..start + row.len()].copy_from_slice(row);
        }
        out
    });
    grow_frame(&mut b, target);
    b
}

/// VR Plane to Sphere's hidden Split Eyes version flag: whether the instance places the picture
/// on each eye of a stereo Frame Layout. Instances saved before it existed (the flag is missing,
/// or a loaded project's upgrade sets it off, see `migrate::legacy_default`) keep rendering the
/// whole frame as one sphere, as they always did; new instances split the eyes.
fn split_eyes(pr: &crate::Params) -> bool {
    pr.get("splitEyes").is_some_and(Value::as_bool)
}

fn vr_plane_to_sphere(ctx: &EffectCtx, mut b: Buf) -> Buf {
    // The layer is a flat picture placed on the sphere, Scale degrees wide.
    let fov = ctx.params.f("scale").clamp(1.0, 179.0);
    let (tilt, pan, roll) = (ctx.params.f("tilt"), ctx.params.f("pan"), ctx.params.f("roll"));
    // Rotate Projection turns the whole sphere after the picture is placed on it.
    let proj = rotation(gf(ctx, "rotateProjection/tilt", 0.0), gf(ctx, "rotateProjection/pan", 0.0), gf(ctx, "rotateProjection/roll", 0.0));
    // Instances made before the picture was placed per eye render the frame as one sphere
    // whatever its Frame Layout (see [`split_eyes`]).
    let lay = if split_eyes(ctx.params) { layout(ctx) } else { 0 };
    // Stereo Disparity: the two eyes see the picture this many degrees apart.
    let disparity = if lay == 0 { 0.0 } else { gf(ctx, "stereoDisparity", 0.0) };
    let feather = (ctx.params.f("feather") / 100.0).clamp(0.0, 1.0);
    let flat = Proj { kind: 5, fov };
    let eq = Proj { kind: 0, fov: 360.0 };
    let (hf, vf) = fov_of(ctx.params);
    b.img = per_eye(&b.img, lay, |src, eye| {
        let half = if eye == 0 { -disparity / 2.0 } else { disparity / 2.0 };
        let m = mm(&proj, &rotation(tilt, pan + half, roll));
        // The picture is the whole flat source; only the sphere it is placed on is the canvas
        // of the frame's field of view.
        let (cw, ch, c) = if hf >= 360.0 && vf >= 180.0 || src.width == 0 || src.height == 0 {
            (src.width, src.height, None)
        } else {
            let c = fov_canvas(src.width, src.height, hf, vf);
            (c.canvas.0, c.canvas.1, Some(c))
        };
        let mut out = convert(src, flat, eq, cw, ch, Some(&m));
        if feather > 0.0 {
            let (w, h) = (cw as f64, ch as f64);
            let aspect = src.height as f64 / src.width.max(1) as f64;
            let t = (fov / 2.0).to_radians().tan();
            out.rows_mut().for_each(|(y, row)| {
                for (x, px) in row.iter_mut().enumerate() {
                    let d = mtv(&m, equi_dir(x as f64 + 0.5, y as f64 + 0.5, w, h));
                    if d[2] <= 0.0 {
                        continue;
                    }
                    let u = (d[0] / d[2] / t).abs();
                    let v = (d[1] / d[2] / (t * aspect)).abs();
                    let edge = 1.0 - u.max(v);
                    let k = (edge / feather).clamp(0.0, 1.0) as f32;
                    for c in px.iter_mut() {
                        *c *= k;
                    }
                }
            });
        }
        match c {
            Some(c) => {
                let out = out.crop(c.at.0, c.at.1, c.eye.0, c.eye.1);
                if c.k < 1.0 { effectcraft_raster::warp::resample(&out, src.width, src.height) } else { out }
            }
            None => out,
        }
    });
    b
}

/// Angle (radians) between two directions.
#[inline]
fn angle(a: V3, b: V3) -> f64 {
    dot(a, b).clamp(-1.0, 1.0).acos()
}

fn vr_chromatic(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let k = [ctx.params.f("aberrationRed"), ctx.params.f("aberrationGreen"), ctx.params.f("aberrationBlue")].map(|v| v / 100.0 * 0.1);
    if k.iter().all(|v| *v == 0.0) {
        return b;
    }
    let center = mv(&rotation(ctx.params.f("centerTilt"), ctx.params.f("centerPan"), 0.0), [0.0, 0.0, 1.0]);
    let falloff = (ctx.params.f("falloff") / 100.0).clamp(0.0, 1.0);
    // Falloff Invert keeps the aberration near the point of interest instead of away from it.
    let invert = ctx.params.b("falloffInvert");
    b.img = per_eye_fov(ctx, &b.img, |e, _, _| {
        let (w, h) = (e.width as f64, e.height as f64);
        let mut o = Image::new(e.width, e.height);
        o.rows_mut().for_each(|(y, row)| {
            for (x, px) in row.iter_mut().enumerate() {
                let d = equi_dir(x as f64 + 0.5, y as f64 + 0.5, w, h);
                let th = angle(d, center);
                // Axis perpendicular to centre and d: rotate d about it toward/away from centre.
                let ax = [center[1] * d[2] - center[2] * d[1], center[2] * d[0] - center[0] * d[2], center[0] * d[1] - center[1] * d[0]];
                let al = dot(ax, ax).sqrt();
                let weight = (th / PI).powf(1.0 + falloff * 3.0);
                let weight = if invert { 1.0 - weight } else { weight };
                let mut out = [0.0f32; 4];
                for c in 0..3 {
                    let s = if al < 1e-9 {
                        e.data[(y * e.width as usize) + x]
                    } else {
                        let new_th = th * (1.0 - k[c] * weight);
                        // Direction at angle new_th from the centre in the plane of (centre, d).
                        let perp = norm([d[0] - center[0] * th.cos(), d[1] - center[1] * th.cos(), d[2] - center[2] * th.cos()]);
                        let nd = [
                            center[0] * new_th.cos() + perp[0] * new_th.sin(),
                            center[1] * new_th.cos() + perp[1] * new_th.sin(),
                            center[2] * new_th.cos() + perp[2] * new_th.sin(),
                        ];
                        let (sx, sy) = equi_px(nd, w, h);
                        sample_equi(e, sx, sy)
                    };
                    out[c] = s[c];
                    out[3] = out[3].max(s[3]);
                }
                *px = out;
            }
        });
        o
    });
    b
}

const BLEND_OPTS: [&str; 6] = ["None", "Normal", "Add", "Multiply", "Screen", "Overlay"];

fn blend_mode(i: u32) -> Option<BlendMode> {
    match i {
        0 => None,
        2 => Some(BlendMode::Add),
        3 => Some(BlendMode::Multiply),
        4 => Some(BlendMode::Screen),
        5 => Some(BlendMode::Overlay),
        _ => Some(BlendMode::Normal),
    }
}

/// Composite a generated eye image over the original with a blend mode and opacity (mode None
/// replaces the layer).
fn composite(orig: &Image, layer: &Image, mode: u32, opacity: f32) -> Image {
    let mut o = orig.clone();
    o.data.par_iter_mut().zip(layer.data.par_iter()).for_each(|(d, s)| {
        let s = [s[0] * opacity, s[1] * opacity, s[2] * opacity, s[3] * opacity];
        *d = match blend_mode(mode) {
            None => s,
            Some(m) => {
                let mut r = blend_pixel(m, *d, s, 0.5);
                // Keep the layer's own coverage: generated pixels show only where it is opaque.
                let a = d[3];
                if a < 1.0 {
                    let k = a / r[3].max(1e-6);
                    if k < 1.0 {
                        r = r.map(|v| v * k);
                    }
                }
                r
            }
        };
    });
    o
}

fn vr_gradients(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let pr = ctx.params;
    let blend = pr.f("blend").max(0.1);
    let opacity = (pr.f("opacity") / 100.0) as f32;
    let mode = pr.e("blendingMode");
    let (lw, lh) = (ctx.layer_size[0].max(1.0), ctx.layer_size[1].max(1.0));
    // Gradient Blend: 100 = the smooth inverse-distance blend, 0 = each place takes the colour
    // of its nearest point outright.
    let smooth = (gf(ctx, "gradientBlend", 100.0) / 100.0).clamp(0.0, 1.0);
    let (hf, vf) = fov_of(pr);
    let fov_full = hf >= 360.0 && vf >= 180.0;
    let pts: Vec<(V3, [f32; 4])> = (1..=8)
        .filter(|i| pr.b(&format!("enablePoint{i}")))
        .map(|i| {
            let p = pr.v2(&format!("point{i}"));
            let d = if fov_full {
                equi_dir(p[0], p[1], lw, lh)
            } else {
                // The frame covers only part of the sphere: its point sits that much closer to the middle.
                equi_dir(0.5 + (p[0] / lw - 0.5) / (360.0 / hf), 0.5 + (p[1] / lh - 0.5) / (180.0 / vf), 1.0, 1.0)
            };
            (d, pr.color(&format!("color{i}")))
        })
        .collect();
    if pts.is_empty() {
        return b;
    }
    b.img = per_eye_fov(ctx, &b.img, |e, _, _| {
        let (w, h) = (e.width as f64, e.height as f64);
        let mut g = Image::new(e.width, e.height);
        g.rows_mut().for_each(|(y, row)| {
            for (x, px) in row.iter_mut().enumerate() {
                let d = equi_dir(x as f64 + 0.5, y as f64 + 0.5, w, h);
                // Inverse-distance weighting on great-circle distance.
                let mut acc = [0.0f64; 3];
                let mut ws = 0.0;
                let mut exact = None;
                let mut nearest = (f64::MAX, [0.0f32; 4]);
                for (pd, c) in &pts {
                    let a = angle(d, *pd);
                    if a < nearest.0 {
                        nearest = (a, *c);
                    }
                    if a < 1e-6 {
                        exact = Some(*c);
                        break;
                    }
                    let wgt = 1.0 / a.powf(blend);
                    for k in 0..3 {
                        acc[k] += c[k] as f64 * wgt;
                    }
                    ws += wgt;
                }
                let mut c = exact.map(|c| [c[0], c[1], c[2]]).unwrap_or([(acc[0] / ws) as f32, (acc[1] / ws) as f32, (acc[2] / ws) as f32]);
                if smooth < 1.0 {
                    let s = smooth as f32;
                    for k in 0..3 {
                        c[k] = nearest.1[k] + (c[k] - nearest.1[k]) * s;
                    }
                }
                *px = [c[0], c[1], c[2], 1.0];
            }
        });
        composite(e, &g, mode, opacity)
    });
    b
}

fn vr_fractal(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let pr = ctx.params;
    let kind = pr.e("fractalType");
    let invert = pr.b("invert");
    let contrast = pr.f("contrast") as f32 / 100.0;
    let brightness = pr.f("brightness") as f32 / 100.0;
    let scale = (pr.f("transform/scale") / 100.0).max(0.01) as f32;
    let rot = rotation(pr.f("transform/tilt"), pr.f("transform/pan"), pr.f("transform/roll"));
    let infl = (pr.get("subSettings/subInfluence").map(Value::as_f64).unwrap_or(50.0) / 100.0).clamp(0.0, 1.0) as f32;
    let sub = (pr.get("subSettings/subScaling").map(Value::as_f64).unwrap_or(50.0) / 100.0).clamp(0.1, 1.0) as f32;
    let octaves = pr.f("complexity").clamp(1.0, 20.0);
    let evo = (pr.f("evolution") / 360.0) as f32;
    let opacity = (pr.f("opacity") / 100.0) as f32;
    let mode = pr.e("blendingMode");
    let seed = pr.f("randomSeed") as u32;
    let base = 4.0 / scale;
    // Sub Tilt / Pan / Roll: every finer octave is turned that much further than the one before.
    let (st, sp, sr) = (gf(ctx, "subSettings/subTilt", 0.0), gf(ctx, "subSettings/subPan", 0.0), gf(ctx, "subSettings/subRoll", 0.0));
    let sub_rot = [st, sp, sr] != [0.0; 3];
    let step = rotation(st, sp, sr);
    let mut octave_rot = vec![[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]];
    for o in 1..octaves.ceil().max(1.0) as usize {
        let prev = octave_rot[o - 1];
        octave_rot.push(mm(&step, &prev));
    }
    b.img = per_eye_fov_crop(ctx, &b.img, |e, _, _, canvas, at| {
        let (w, h) = (canvas.0 as f64, canvas.1 as f64);
        let mut g = Image::new(e.width, e.height);
        g.rows_mut().for_each(|(y, row)| {
            for (x, px) in row.iter_mut().enumerate() {
                let d0 = mv(&rot, equi_dir((x as i64 + at.0) as f64 + 0.5, (y as i64 + at.1) as f64 + 0.5, w, h));
                let mut v = 0.0f32;
                let mut best = 0.0f32;
                let mut amp = 1.0f32;
                let mut freq = base;
                let mut norm = 0.0f32;
                let n_oct = octaves.ceil() as usize;
                for o in 0..n_oct {
                    let wgt = if o + 1 == n_oct && octaves.fract() > 0.0 { octaves.fract() as f32 } else { 1.0 };
                    let d = if sub_rot { octave_rot.get(o).map_or(d0, |m| mv(m, d0)) } else { d0 };
                    let q = [d[0] as f32 * freq + evo * 0.37, d[1] as f32 * freq + evo * 0.71, d[2] as f32 * freq + evo * 0.59];
                    let n = value_noise(q[0] + o as f32 * 17.3, q[1], q[2], seed.wrapping_add(o as u32));
                    let n = match kind {
                        1 => 1.0 - (n * 2.0 - 1.0).abs(),
                        // Strings: thin bright lines along the noise's zero crossings.
                        3 => 1.0 - ((n * 2.0 - 1.0).abs() / 0.12).clamp(0.0, 1.0).powi(2),
                        _ => n,
                    };
                    best = best.max(n * amp);
                    v += n * amp * wgt;
                    norm += amp * wgt;
                    amp *= infl;
                    freq /= sub;
                }
                // Max keeps the strongest layer rather than the weighted sum.
                let mut v = if kind == 2 { best } else { v / norm.max(1e-6) };
                v = (v - 0.5) * contrast + 0.5 + brightness;
                if invert {
                    v = 1.0 - v;
                }
                let v = v.clamp(0.0, 1.0);
                *px = [v, v, v, 1.0];
            }
        });
        composite(e, &g, mode, opacity)
    });
    b
}

/// VR Digital Glitch: bands of the panorama jump sideways (Geometric Distortion, split into
/// Horizontal / Vertical displacement, plus Geometry Distortion X / Y / Z: extra sideways,
/// vertical and zoom jumps), their colour channels split apart (Color Distortion with
/// per-channel offsets; Color Evolution lets the split run on its own pattern) and scan lines
/// darken alternate rows (Scanline Spacing apart). The pattern re-randomises Distortion Rate
/// times a second, and Distortion Evolution (optionally cycling) moves it smoothly in between.
/// Transform sizes the bands (Scale Y their height, Scale X their width: below 100% they break
/// into blocks), slides the pattern (Translate X / Y, in bands) and stretches or shifts its
/// time (Scale Z, Translate Z); Sub Settings add a finer layer of bands (Sub Influence how much,
/// Sub Scaling how much finer); Noise adds pixel noise (Strength, Quantity of pixels hit, cell
/// Scale, its own Evolution, and how Colored it is). Target Point limits the glitch to a region
/// of the sphere (Radius times POI Scale, Feather, POI Aspect its width : height; radius 0 =
/// everywhere).
fn vr_glitch(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let pr = ctx.params;
    let amp = (pr.f("masterAmplitude") / 100.0).max(0.0);
    if amp <= 0.0 {
        return b;
    }
    let g = |id: &str, d: f64| gf(ctx, id, d);
    let rate = pr.f("distortionRate").max(0.0);
    let geo = pr.f("geometricDistortion") / 100.0 * amp;
    let hdisp = g("geometric/horizontalDisplacement", 100.0) / 100.0 + g("geometryDistortionX", 0.0) / 100.0;
    let vdisp = g("geometric/verticalDisplacement", 0.0) / 100.0 + g("geometryDistortionY", 0.0) / 100.0;
    let zoom_amt = g("geometryDistortionZ", 0.0) / 100.0;
    let complexity = pr.f("distortionComplexity").clamp(1.0, 100.0);
    let rgb = pr.f("colorDistortion") / 100.0 * amp;
    let offs = [g("color/redOffset", -1.0), g("color/greenOffset", 0.0), g("color/blueOffset", 1.0)];
    let scan = (pr.f("scanlines") / 100.0 * amp) as f32;
    let spacing = g("scanlineSpacing", 2.0).round().max(2.0) as usize;
    let seed = (pr.f("randomSeed") as u32) ^ ctx.seed;
    // Evolution: a fraction of a slot that blends towards the next pattern.
    let mut evo = g("distortionEvolution", 0.0) / 360.0;
    if pr.b("evolutionOptions/cycleEvolution") {
        evo = evo.rem_euclid(g("evolutionOptions/cycle", 1.0).round().max(1.0));
    }
    // Transform: the pattern's band height / block width, its slide and its time stretch.
    let scale_x = g("transform/scaleX", 100.0).max(1.0) / 100.0;
    let scale_y = g("transform/scaleY", 100.0).max(1.0) / 100.0;
    let scale_z = g("transform/scaleZ", 100.0).max(1.0) / 100.0;
    let (trans_x, trans_y, trans_z) = (g("transform/translateX", 0.0) / 100.0, g("transform/translateY", 0.0) / 100.0, g("transform/translateZ", 0.0) / 100.0);
    let base = (if rate > 0.0 { ctx.time * rate } else { 0.0 } + evo) / scale_z + trans_z;
    // Color Evolution: the colour split's pattern runs this far ahead of the geometry's.
    let base_color = base + g("colorEvolution", 0.0) / 360.0;
    // Sub Settings: a second, finer set of bands.
    let sub_infl = (g("subSettings/subInfluence", 0.0) / 100.0).clamp(0.0, 1.0);
    let sub_scale = (g("subSettings/subScaling", 50.0) / 100.0).clamp(0.1, 1.0);
    let noise = (g("noise/strength", 0.0) / 100.0 * amp) as f32;
    let noise_qty = (g("noise/quantity", 50.0) / 100.0).clamp(0.0, 1.0) as f32;
    let noise_px = g("noise/scale", 4.0).max(1.0) * b.scale;
    let noise_slot = ((base + g("noise/evolution", 0.0) / 360.0).floor() as i64) as u32;
    let noise_color = (g("noise/colorNoise", 0.0) / 100.0).clamp(0.0, 1.0) as f32;
    // Target Point.
    let trot = rotation(g("target/tilt", 0.0), g("target/pan", 0.0), 0.0);
    let target = mv(&trot, [0.0, 0.0, 1.0]);
    let (t_right, t_up) = (mv(&trot, [1.0, 0.0, 0.0]), mv(&trot, [0.0, 1.0, 0.0]));
    let poi_scale = g("poiScale", 100.0).max(0.0) / 100.0;
    let aspect = g("poiAspect", 1.0).clamp(0.01, 100.0);
    let restricted = g("target/radius", 0.0) > 0.0;
    let radius = g("target/radius", 0.0).to_radians() * poi_scale;
    let feather = g("target/feather", 0.0).to_radians() * poi_scale;
    // How much of the glitch reaches direction `d` (Target Point; 1 everywhere when unrestricted).
    let reach = |d: V3| {
        if !restricted {
            return 1.0;
        }
        let mut a = angle(d, target);
        if aspect != 1.0 {
            // POI Aspect: vertical distances count aspect times as much.
            let (lx, ly) = (dot(d, t_right), dot(d, t_up));
            let n = lx.hypot(ly);
            if n > 1e-9 {
                a *= lx.hypot(ly * aspect) / n;
            }
        }
        if a <= radius {
            1.0
        } else if feather > 0.0 {
            (1.0 - (a - radius) / feather).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    b.img = per_eye_fov(ctx, &b.img, |e, eye, k| {
        let (w, h) = (e.width as f64, e.height as f64);
        let noise_cell = (noise_px * k).max(1.0);
        // Scanlines are one layer row tall, Scanline Spacing layer rows apart: on a reduced work
        // image (k < 1) they are finer than its rows, so they are drawn afterwards at the eye's
        // own resolution (see `scanlines_at_eye_resolution`) and not here.
        let work_scan = if k < 1.0 { 0.0 } else { scan };
        let bands = (complexity.round() / scale_y).max(1.0);
        let block_w = (w * scale_x).max(1.0);
        // (geometry shift, colour split, zoom) of one band / block at a point in time.
        let pattern = |band: u32, base: f64| {
            let slot = base.floor() as i64 as u32;
            let frac = base - base.floor();
            let at = |s: u32| {
                let r0 = hash1(band, s, seed ^ (eye as u32 * 977));
                let on = r0 < 0.35;
                let shift = if on { (hash1(band, s.wrapping_add(1), seed) as f64 * 2.0 - 1.0) * geo } else { 0.0 };
                let split = if on { rgb * w * 0.01 * (1.0 + hash1(band, s.wrapping_add(2), seed) as f64) } else { 0.0 };
                let zoom = if on { (hash1(band, s.wrapping_add(3), seed) as f64 * 2.0 - 1.0) * geo } else { 0.0 };
                [shift, split, zoom]
            };
            let p0 = at(slot);
            if frac > 0.0 {
                let p1 = at(slot.wrapping_add(1));
                [0, 1, 2].map(|i| p0[i] + (p1[i] - p0[i]) * frac)
            } else {
                p0
            }
        };
        let combined = |band: u32, col: u32, y: f64, base: f64| {
            let mut p = pattern(band.wrapping_add(col.wrapping_mul(7919)), base);
            if sub_infl > 0.0 {
                let sb = ((y / h * bands / sub_scale + trans_y).floor() as i64 as u32).wrapping_add(100_003).wrapping_add(col.wrapping_mul(7919));
                let q = pattern(sb, base);
                for i in 0..3 {
                    p[i] += q[i] * sub_infl;
                }
            }
            p
        };
        let mut o = Image::new(e.width, e.height);
        o.rows_mut().for_each(|(y, row)| {
            let band = ((y as f64 / h) * bands + trans_y).floor() as i64 as u32;
            let dark = if y % spacing == 0 { 1.0 - work_scan * 0.5 } else { 1.0 };
            let mut cached: Option<(u32, [f64; 3], [f64; 3])> = None;
            for (x, px) in row.iter_mut().enumerate() {
                let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
                let col = (x as f64 / block_w + trans_x).floor() as i64 as u32;
                let (pg, pc) = match cached {
                    Some((c, pg, pc)) if c == col => (pg, pc),
                    _ => {
                        let pg = combined(band, col, y as f64, base);
                        let pc = if base_color == base { pg } else { combined(band, col, y as f64, base_color) };
                        cached = Some((col, pg, pc));
                        (pg, pc)
                    }
                };
                let (shift, split) = (pg[0], pc[1]);
                let (dx, dy) = (shift * w * 0.15 * hdisp, shift * h * 0.15 * vdisp);
                let k = if restricted { reach(equi_dir(fx, fy, w, h)) } else { 1.0 };
                let orig = e.data[y * e.width as usize + x];
                if k <= 0.0 {
                    *px = orig;
                    continue;
                }
                let (mut sx, sy) = (fx - dx * k, (fy - dy * k).clamp(0.5, h - 0.5));
                if zoom_amt != 0.0 {
                    // Geometry Distortion Z: the band swells or shrinks about the frame's centre.
                    let z = (1.0 + pg[2] * 0.15 * zoom_amt * k).max(0.05);
                    sx = w / 2.0 + (sx - w / 2.0) / z;
                }
                // Horizontal shifts wrap around the seam (the frame is a full turn).
                let c: [Px; 3] = std::array::from_fn(|i| sample_equi(e, sx + offs[i] * split * k, sy));
                let d = 1.0 - (1.0 - dark) * k as f32;
                let cover = c[0][3].max(c[1][3]).max(c[2][3]);
                let mut out = [c[0][0] * d, c[1][1] * d, c[2][2] * d, cover];
                if noise > 0.0 && noise_qty > 0.0 {
                    let (cx, cy) = ((fx / noise_cell) as u32, (fy / noise_cell) as u32);
                    let cell = cx.wrapping_add(cy.wrapping_mul(65_599)).wrapping_add(eye as u32 * 977);
                    if hash1(cell, noise_slot, seed.wrapping_add(11)) < noise_qty {
                        let mono = hash1(cell, noise_slot, seed.wrapping_add(12)) * 2.0 - 1.0;
                        for (i, v) in out.iter_mut().take(3).enumerate() {
                            let ch = hash1(cell, noise_slot, seed.wrapping_add(13 + i as u32)) * 2.0 - 1.0;
                            let n = mono + (ch - mono) * noise_color;
                            // Premultiplied by coverage so noise stays inside the picture.
                            *v = (*v + n * noise * k as f32 * cover).max(0.0);
                        }
                    }
                }
                *px = out;
            }
        });
        o
    });
    if scan > 0.0 {
        b.img = scanlines_at_eye_resolution(ctx, b.img, scan, spacing, &reach);
    }
    b
}

/// VR Digital Glitch's scanlines for eyes that were glitched on a reduced work image (a very
/// narrow field of view, see [`FovCanvas`]): every `spacing`-th row of the eye itself darkens by
/// `scan` / 2, scaled by how much of the glitch reaches it (`reach` of the row's direction on the
/// full-sphere canvas the eye sits in). Eyes worked on at full size already have their scanlines.
fn scanlines_at_eye_resolution(ctx: &EffectCtx, img: Image, scan: f32, spacing: usize, reach: &(impl Fn(V3) -> f64 + Sync)) -> Image {
    let (hf, vf) = fov_of(ctx.params);
    if hf >= 360.0 && vf >= 180.0 {
        return img;
    }
    per_eye(&img, layout(ctx), |e, _| {
        let mut o = e.clone();
        if e.width == 0 || e.height == 0 {
            return o;
        }
        let c = fov_canvas(e.width, e.height, hf, vf);
        if c.k >= 1.0 {
            return o;
        }
        // Eye pixel → position on the work canvas the glitch's directions were taken on.
        let (kx, ky) = (c.eye.0 as f64 / e.width as f64, c.eye.1 as f64 / e.height as f64);
        let (cw, ch) = (c.canvas.0 as f64, c.canvas.1 as f64);
        o.rows_mut().for_each(|(y, row)| {
            if y % spacing.max(1) != 0 {
                return;
            }
            let cy = c.at.1 as f64 + (y as f64 + 0.5) * ky;
            for (x, px) in row.iter_mut().enumerate() {
                let k = reach(equi_dir(c.at.0 as f64 + (x as f64 + 0.5) * kx, cy, cw, ch));
                if k <= 0.0 {
                    continue;
                }
                let d = 1.0 - scan * 0.5 * k as f32;
                for v in px.iter_mut().take(3) {
                    *v *= d;
                }
            }
        });
        o
    })
}

fn ang(id: &'static str, name: &'static str) -> crate::ParamSpec {
    p(id, name, num(0.0), ParamUi::Angle)
}

pub fn specs() -> Vec<EffectSpec> {
    let pct = |d: f64| (num(d), slider(0.0, 100.0, 0.0, 100.0, 1));
    let mut grad = vec![layout_param()];
    let defaults = [
        ([0.25, 0.5], [1.0, 0.0, 0.0]),
        ([0.5, 0.25], [1.0, 1.0, 0.0]),
        ([0.75, 0.5], [0.0, 0.0, 1.0]),
        ([0.5, 0.75], [0.0, 1.0, 0.0]),
        ([0.0, 0.5], [1.0, 0.0, 1.0]),
    ];
    const IDS: [[&str; 6]; 5] = [
        ["enablePoint1", "Enable Point 1", "point1", "Point 1", "color1", "Color 1"],
        ["enablePoint2", "Enable Point 2", "point2", "Point 2", "color2", "Color 2"],
        ["enablePoint3", "Enable Point 3", "point3", "Point 3", "color3", "Color 3"],
        ["enablePoint4", "Enable Point 4", "point4", "Point 4", "color4", "Color 4"],
        ["enablePoint5", "Enable Point 5", "point5", "Point 5", "color5", "Color 5"],
    ];
    for (i, (ids, (pt, c))) in IDS.iter().zip(defaults).enumerate() {
        grad.push(p(ids[0], ids[1], Value::Bool(i < 4), ParamUi::Checkbox));
        grad.push(p(ids[2], ids[3], Value::Vec2(pt), ParamUi::Point));
        grad.push(p(ids[4], ids[5], col(c[0], c[1], c[2]), ParamUi::Color));
    }
    grad.push(p("blend", "Gradient Power", num(2.0), slider(0.1, 10.0, 0.5, 6.0, 2)));
    grad.push(p("gradientBlend", "Gradient Blend", num(100.0), slider(0.0, 100.0, 0.0, 100.0, 1)));
    // Points 6 to 8, off until switched on like the first five.
    let extra = [([0.5, 0.0], [0.0, 1.0, 1.0]), ([1.0, 0.5], [1.0, 0.5, 0.0]), ([0.5, 1.0], [0.5, 0.0, 1.0])];
    const IDS8: [[&str; 6]; 3] = [
        ["enablePoint6", "Enable Point 6", "point6", "Point 6", "color6", "Color 6"],
        ["enablePoint7", "Enable Point 7", "point7", "Point 7", "color7", "Color 7"],
        ["enablePoint8", "Enable Point 8", "point8", "Point 8", "color8", "Color 8"],
    ];
    for (ids, (pt, c)) in IDS8.iter().zip(extra) {
        grad.push(p(ids[0], ids[1], Value::Bool(false), ParamUi::Checkbox));
        grad.push(p(ids[2], ids[3], Value::Vec2(pt), ParamUi::Point));
        grad.push(p(ids[4], ids[5], col(c[0], c[1], c[2]), ParamUi::Color));
    }
    let (v, u) = pct(100.0);
    grad.push(p("opacity", "Opacity", v, u));
    grad.push(p("blendingMode", "Blending Mode", Value::Enum(0), popup(&BLEND_OPTS)));
    let mut v = vec![
        spec("ec.vr.blur", "VR Blur", vec![layout_param(), p("blurriness", "Blurriness", num(10.0), slider(0.0, 1000.0, 0.0, 100.0, 1))], vr_blur),
        spec(
            "ec.vr.chromaticaberrations",
            "VR Chromatic Aberrations",
            vec![
                layout_param(),
                ang("centerTilt", "Center Tilt"),
                ang("centerPan", "Center Pan"),
                p("aberrationRed", "Aberration (Red)", num(10.0), slider(-100.0, 100.0, -100.0, 100.0, 1)),
                p("aberrationGreen", "Aberration (Green)", num(0.0), slider(-100.0, 100.0, -100.0, 100.0, 1)),
                p("aberrationBlue", "Aberration (Blue)", num(-10.0), slider(-100.0, 100.0, -100.0, 100.0, 1)),
                p("falloff", "Falloff Distance", num(50.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("falloffInvert", "Falloff Invert", Value::Bool(false), ParamUi::Checkbox),
            ],
            vr_chromatic,
        ),
        spec("ec.vr.colorgradients", "VR Color Gradients", grad, vr_gradients),
        spec(
            "ec.vr.converter",
            "VR Converter",
            vec![
                layout_param(),
                p("sourceProjection", "Source Projection", Value::Enum(0), popup(&PROJECTIONS)),
                p("sourceHorizontalFov", "Source Horizontal FOV", num(90.0), slider(1.0, 360.0, 1.0, 360.0, 1)),
                p("targetProjection", "Target Projection", Value::Enum(2), popup(&PROJECTIONS)),
                p("targetHorizontalFov", "Target Horizontal FOV", num(90.0), slider(1.0, 360.0, 1.0, 360.0, 1)),
                p("outputFrameWidth", "Output Frame Width", num(0.0), slider(0.0, 16384.0, 0.0, 8192.0, 0)),
                ang("tilt", "Tilt (X Axis)"),
                ang("pan", "Pan (Y Axis)"),
                ang("roll", "Roll (Z Axis)"),
                p("invertRotation", "Invert Rotation", Value::Bool(false), ParamUi::Checkbox),
                p("sourceFullDomeFov", "Source FullDome FOV", num(180.0), slider(1.0, 360.0, 1.0, 360.0, 1)),
                p("targetFullDomeFov", "Target FullDome FOV", num(180.0), slider(1.0, 360.0, 1.0, 360.0, 1)),
            ],
            vr_converter,
        ),
        spec(
            "ec.vr.denoise",
            "VR De-Noise",
            vec![
                layout_param(),
                p("noiseType", "Noise Type", Value::Enum(0), popup(&["Random Valued", "Salt-and-Pepper"])),
                p("noiseLevel", "Noise Level", num(20.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("detail", "Detail", num(0.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
            ],
            vr_denoise,
        ),
        spec(
            "ec.vr.digitalglitch",
            "VR Digital Glitch",
            vec![
                layout_param(),
                p("poiScale", "POI Scale", num(100.0), slider(0.0, 1000.0, 0.0, 400.0, 1)),
                p("poiAspect", "POI Aspect", num(1.0), slider(0.01, 100.0, 0.1, 10.0, 2)),
                p("masterAmplitude", "Master Amplitude", num(100.0), slider(0.0, 500.0, 0.0, 200.0, 1)),
                p("distortionRate", "Distortion Rate", num(5.0), slider(0.0, 60.0, 0.0, 30.0, 2)),
                p("distortionComplexity", "Distortion Complexity", num(16.0), slider(1.0, 100.0, 1.0, 64.0, 0)),
                ang("distortionEvolution", "Distortion Evolution"),
                p("evolutionOptions/cycleEvolution", "Cycle Evolution", Value::Bool(false), ParamUi::Checkbox),
                p("evolutionOptions/cycle", "Cycle (in Revolutions)", num(1.0), slider(1.0, 1000.0, 1.0, 20.0, 0)),
                p("geometricDistortion", "Geometric Distortion", num(50.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("geometryDistortionX", "Geometry Distortion X", num(0.0), slider(0.0, 400.0, 0.0, 200.0, 1)),
                p("geometryDistortionY", "Geometry Distortion Y", num(0.0), slider(0.0, 400.0, 0.0, 200.0, 1)),
                p("geometryDistortionZ", "Geometry Distortion Z", num(0.0), slider(0.0, 400.0, 0.0, 200.0, 1)),
                p("geometric/horizontalDisplacement", "Horizontal Displacement", num(100.0), slider(0.0, 400.0, 0.0, 200.0, 1)),
                p("geometric/verticalDisplacement", "Vertical Displacement", num(0.0), slider(0.0, 400.0, 0.0, 200.0, 1)),
                p("colorDistortion", "Color Distortion", num(50.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                ang("colorEvolution", "Color Evolution"),
                p("color/redOffset", "Red Offset", num(-1.0), slider(-10.0, 10.0, -2.0, 2.0, 2)),
                p("color/greenOffset", "Green Offset", num(0.0), slider(-10.0, 10.0, -2.0, 2.0, 2)),
                p("color/blueOffset", "Blue Offset", num(1.0), slider(-10.0, 10.0, -2.0, 2.0, 2)),
                p("scanlines", "Scanlines", num(20.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("scanlineSpacing", "Scanline Spacing", num(2.0), slider(2.0, 100.0, 2.0, 20.0, 0)),
                ang("target/tilt", "Target Tilt"),
                ang("target/pan", "Target Pan"),
                p("target/radius", "Target Radius", num(0.0), slider(0.0, 180.0, 0.0, 180.0, 1)),
                p("target/feather", "Target Feather", num(0.0), slider(0.0, 180.0, 0.0, 90.0, 1)),
                p("transform/scaleX", "Scale X", num(100.0), slider(1.0, 10000.0, 10.0, 600.0, 1)),
                p("transform/scaleY", "Scale Y", num(100.0), slider(1.0, 10000.0, 10.0, 600.0, 1)),
                p("transform/scaleZ", "Scale Z", num(100.0), slider(1.0, 10000.0, 10.0, 600.0, 1)),
                p("transform/translateX", "Translate X", num(0.0), slider(-10000.0, 10000.0, -1000.0, 1000.0, 1)),
                p("transform/translateY", "Translate Y", num(0.0), slider(-10000.0, 10000.0, -1000.0, 1000.0, 1)),
                p("transform/translateZ", "Translate Z", num(0.0), slider(-10000.0, 10000.0, -1000.0, 1000.0, 1)),
                p("subSettings/subInfluence", "Sub Influence", num(0.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("subSettings/subScaling", "Sub Scaling", num(50.0), slider(10.0, 100.0, 10.0, 100.0, 1)),
                p("noise/strength", "Noise Strength", num(0.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("noise/quantity", "Noise Quantity", num(50.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("noise/scale", "Noise Scale", num(4.0), slider(1.0, 100.0, 1.0, 50.0, 1)),
                ang("noise/evolution", "Noise Evolution"),
                p("noise/colorNoise", "Color Noise", num(0.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("randomSeed", "Random Seed", num(0.0), slider(0.0, 10000.0, 0.0, 1000.0, 0)),
            ],
            vr_glitch,
        ),
        spec(
            "ec.vr.fractalnoise",
            "VR Fractal Noise",
            vec![
                layout_param(),
                p("fractalType", "Fractal Type", Value::Enum(0), popup(&["Basic", "Turbulent Sharp", "Max", "Strings"])),
                p("contrast", "Contrast", num(100.0), slider(0.0, 10000.0, 0.0, 400.0, 1)),
                p("brightness", "Brightness", num(0.0), slider(-10000.0, 10000.0, -200.0, 200.0, 1)),
                p("invert", "Invert", Value::Bool(false), ParamUi::Checkbox),
                p("complexity", "Complexity", num(6.0), slider(1.0, 20.0, 1.0, 20.0, 1)),
                ang("evolution", "Evolution"),
                p("transform/scale", "Scale", num(100.0), slider(1.0, 10000.0, 10.0, 600.0, 1)),
                ang("transform/tilt", "Tilt (X Axis)"),
                ang("transform/pan", "Pan (Y Axis)"),
                ang("transform/roll", "Roll (Z Axis)"),
                p("subSettings/subInfluence", "Sub Influence", num(50.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("subSettings/subScaling", "Sub Scaling", num(50.0), slider(10.0, 100.0, 10.0, 100.0, 1)),
                ang("subSettings/subTilt", "Sub Tilt (X Axis)"),
                ang("subSettings/subPan", "Sub Pan (Y Axis)"),
                ang("subSettings/subRoll", "Sub Roll (Z Axis)"),
                p("randomSeed", "Random Seed", num(0.0), slider(0.0, 10000.0, 0.0, 1000.0, 0)),
                p("opacity", "Opacity", num(100.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("blendingMode", "Blending Mode", Value::Enum(0), popup(&BLEND_OPTS)),
            ],
            vr_fractal,
        ),
        spec(
            "ec.vr.glow",
            "VR Glow",
            vec![
                layout_param(),
                p("luminanceThreshold", "Luma Threshold", num(60.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("glowRadius", "Glow Radius", num(20.0), slider(0.0, 1000.0, 0.0, 200.0, 1)),
                p("glowBrightness", "Glow Brightness", num(100.0), slider(0.0, 1000.0, 0.0, 400.0, 1)),
                p("glowSaturation", "Glow Saturation", num(100.0), slider(0.0, 400.0, 0.0, 200.0, 1)),
                p("useTintColor", "Use Tint Color", Value::Bool(false), ParamUi::Checkbox),
                p("tintColor", "Tint Color", col(1.0, 0.8, 0.5), ParamUi::Color),
            ],
            vr_glow,
        ),
        spec(
            "ec.vr.planetosphere",
            "VR Plane to Sphere",
            vec![
                layout_param(),
                p("scale", "Scale (Degrees)", num(90.0), slider(1.0, 179.0, 1.0, 179.0, 1)),
                p("stereoDisparity", "Stereo Disparity (Degrees)", num(0.0), slider(-90.0, 90.0, -10.0, 10.0, 2)),
                p("feather", "Feather", num(0.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                ang("tilt", "Tilt (X Axis)"),
                ang("pan", "Pan (Y Axis)"),
                ang("roll", "Roll (Z Axis)"),
                ang("rotateProjection/tilt", "Projection Tilt (X Axis)"),
                ang("rotateProjection/pan", "Projection Pan (Y Axis)"),
                ang("rotateProjection/roll", "Projection Roll (Z Axis)"),
                // Version flag, see [`split_eyes`].
                p("splitEyes", "Split Eyes", Value::Bool(true), ParamUi::Hidden),
            ],
            vr_plane_to_sphere,
        ),
        spec(
            "ec.vr.rotatesphere",
            "VR Rotate Sphere",
            vec![
                layout_param(),
                p("invertRotation", "Invert Rotation", Value::Bool(false), ParamUi::Checkbox),
                ang("tilt", "Tilt (X Axis)"),
                ang("pan", "Pan (Y Axis)"),
                ang("roll", "Roll (Z Axis)"),
            ],
            vr_rotate,
        ),
        spec(
            "ec.vr.sharpen",
            "VR Sharpen",
            vec![layout_param(), p("sharpenAmount", "Sharpen Amount", num(20.0), slider(0.0, 100.0, 0.0, 100.0, 1))],
            vr_sharpen,
        ),
        spec(
            "ec.vr.spheretoplane",
            "VR Sphere to Plane",
            vec![
                layout_param(),
                p("inputFormat", "Input Format", Value::Enum(0), popup(&PROJECTIONS)),
                p("outputFrameWidth", "Output Frame Width", num(0.0), slider(0.0, 16384.0, 0.0, 8192.0, 0)),
                p("outputFrameRatio", "Output Frame Ratio", num(0.0), slider(0.0, 20.0, 0.0, 4.0, 3)),
                p("horizontalFov", "Horizontal FOV", num(90.0), slider(1.0, 179.0, 10.0, 170.0, 1)),
                ang("tilt", "Tilt (X Axis)"),
                ang("pan", "Pan (Y Axis)"),
                ang("roll", "Roll (Z Axis)"),
                p("invertRotation", "Invert Rotation", Value::Bool(false), ParamUi::Checkbox),
            ],
            vr_sphere_to_plane,
        ),
    ];
    // Every effect that works on a frame covering a sphere (all but the two converters, whose frame is a projection of their own) tells how much
    // of it the frame covers, right after its Frame Layout.
    for s in v.iter_mut().filter(|s| !matches!(s.id, "ec.vr.converter" | "ec.vr.spheretoplane")) {
        let [h, vf] = fov_params();
        s.params.splice(1..1, [h, vf]);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectEnv, Params, run_fx};

    /// A smooth function of the view direction rendered as an equirectangular image.
    fn sphere_img(w: u32, h: u32) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let d = equi_dir(x as f64 + 0.5, y as f64 + 0.5, w as f64, h as f64);
                img.set(x, y, [(0.5 + 0.4 * d[0]) as f32, (0.5 + 0.4 * d[1]) as f32, (0.5 + 0.4 * d[2]) as f32, 1.0]);
            }
        }
        img
    }

    #[test]
    fn projections_are_inverse() {
        for kind in 0..9u32 {
            let pr = Proj { kind, fov: if kind == 4 { 360.0 } else { 100.0 } };
            let (w, h) = (240.0, 120.0);
            for (x, y) in [(10.5, 20.5), (100.5, 60.5), (230.5, 110.5), (130.5, 33.5)] {
                let Some(d) = pr.dir(x, y, w, h) else { continue };
                let (px, py, _) = pr.pos(d, w, h).unwrap();
                assert!((px - x).abs() < 1e-6 && (py - y).abs() < 1e-6, "kind {kind}: ({x},{y}) → ({px},{py})");
            }
        }
    }

    #[test]
    fn sphere_to_plane_keeps_the_size_of_tiny_images() {
        for (w, h) in [(2u32, 2u32), (1, 1), (3, 2)] {
            let img = sphere_img(w, h);
            for fmt in 0..PROJECTIONS.len() as u32 {
                let out = run_fx("ec.vr.spheretoplane", &[("inputFormat", Value::Enum(fmt))], img.clone(), 0.0, EffectEnv::default());
                assert_eq!((out.img.width, out.img.height), (w, h));
            }
        }
    }

    #[test]
    fn converter_round_trips_equirect_through_cube_maps() {
        let img = sphere_img(128, 64);
        for target in [1u32, 2, 3, 6, 7] {
            let cube = run_fx("ec.vr.converter", &[("targetProjection", Value::Enum(target))], img.clone(), 0.0, EffectEnv::default());
            let back = run_fx(
                "ec.vr.converter",
                &[("sourceProjection", Value::Enum(target)), ("targetProjection", Value::Enum(0))],
                cube.img.clone(),
                0.0,
                EffectEnv::default(),
            );
            let mut worst = 0.0f32;
            let mut sum = 0.0f32;
            for (a, b) in back.img.data.iter().zip(&img.data) {
                let e = (0..3).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max);
                worst = worst.max(e);
                sum += e;
            }
            let mean = sum / img.data.len() as f32;
            // The 6:1 strip squeezes each face into a narrow cell, so its seams are coarser.
            let tol = if target == 3 { 0.25 } else { 0.08 };
            assert!(mean < 0.01 && worst < tol, "target {target}: mean {mean} worst {worst}");
            // Cube faces carry the expected directions: the front face centre looks at +Z.
            let pr = Proj { kind: target, fov: 90.0 };
            let (x, y, _) = pr.pos([0.0, 0.0, 1.0], 128.0, 64.0).unwrap();
            let px = cube.img.sample_bilinear_clamped(x, y);
            assert!((px[2] - 0.9).abs() < 0.02, "{px:?}");
        }
    }

    #[test]
    fn digital_glitch_full_controls() {
        let img = sphere_img(128, 64);
        let run = |vals: &[(&str, Value)], t: f64| run_fx("ec.vr.digitalglitch", vals, img.clone(), t, EffectEnv::default()).img;
        let base = run(&[], 0.0);
        for (id, v) in
            [("distortionEvolution", num(90.0)), ("geometric/verticalDisplacement", num(100.0)), ("color/redOffset", num(3.0)), ("scanlineSpacing", num(5.0))]
        {
            assert_ne!(run(&[(id, v.clone())], 0.0), base, "{id}");
        }
        // Cycle Evolution: one full cycle is the start again.
        let cyc =
            |e: f64| run(&[("distortionEvolution", num(e)), ("evolutionOptions/cycleEvolution", Value::Bool(true)), ("evolutionOptions/cycle", num(1.0))], 0.0);
        assert_eq!(cyc(0.0), cyc(360.0));
        // Target Point: a small region around the front; the back stays untouched.
        let t = run(&[("target/radius", num(30.0))], 0.0);
        assert_eq!(t.get(0, 32), img.get(0, 32), "behind the viewer");
    }

    #[test]
    fn scanline_darkening_is_the_same_on_a_partial_field() {
        let mut img = Image::new(128, 64);
        img.data.iter_mut().for_each(|p| *p = [0.5, 0.5, 0.5, 1.0]);
        let row = |i: &Image, y: u32| (0..i.width).map(|x| i.get(x as i64, y as i64)[0] as f64).sum::<f64>();
        // The default spacing of 2 is finer than the work rows: the picture keeps the same average darkening.
        let mean = |fov: [f64; 2]| {
            let go = |scan: f64| {
                let vals = [("scanlines", num(scan)), ("horizontalFieldOfView", num(fov[0])), ("verticalFieldOfView", num(fov[1]))];
                let o = run_fx("ec.vr.digitalglitch", &vals, img.clone(), 0.0, EffectEnv::default()).img;
                (0..64).map(|y| row(&o, y)).sum::<f64>()
            };
            go(100.0) / go(0.0)
        };
        let (full, part) = (mean([360.0, 180.0]), mean([90.0, 45.0]));
        assert!((full - part).abs() < 0.03, "{full} vs {part}");
        // So does a very narrow field, where a work row spans several scanlines.
        let narrow = mean([20.0, 10.0]);
        assert!((full - narrow).abs() < 0.03, "{full} vs {narrow}");
    }

    #[test]
    fn partial_field_canvas_stays_within_its_pixel_budget() {
        // A 4000 x 1 strip at 10 x 170 degrees: the work height rounds up to one pixel, which
        // used to give a 46656 x 1 canvas against a 16000 pixel budget.
        let c = fov_canvas(4000, 1, 10.0, 170.0);
        assert!(u64::from(c.canvas.0) * u64::from(c.canvas.1) <= 16_000, "{:?}", c.canvas);
        for (w, h) in [(4000u32, 1u32), (1, 4000), (1, 1), (2, 1), (7, 3), (33, 5), (640, 360), (1920, 1080), (4096, 2048)] {
            for (hf, vf) in [(1.0, 1.0), (10.0, 170.0), (350.0, 2.0), (33.3, 17.7), (90.0, 45.0), (180.0, 90.0), (200.0, 100.0), (359.0, 179.0)] {
                let (fh, fv) = (360.0 / hf, 180.0 / vf);
                let c = fov_canvas(w, h, hf, vf);
                let px = u64::from(c.canvas.0) * u64::from(c.canvas.1);
                assert!(px <= fov_canvas_budget(w, h, fh, fv), "{w}x{h} at {hf}x{vf}: canvas {:?}", c.canvas);
                assert!(px <= (4 * u64::from(w) * u64::from(h)).max(360 * 180), "{w}x{h} at {hf}x{vf}: canvas {:?}", c.canvas);
                assert!((1..=w).contains(&c.eye.0) && (1..=h).contains(&c.eye.1), "{w}x{h} at {hf}x{vf}: eye {:?}", c.eye);
                assert!(c.canvas.0 >= c.eye.0 && c.canvas.1 >= c.eye.1);
                assert!(c.k > 0.0 && c.k <= 1.0);
            }
        }
        // Effects on such a strip still render at its size.
        let strip = sphere_img(400, 1);
        let vals = [("blurriness", num(5.0)), ("horizontalFieldOfView", num(10.0)), ("verticalFieldOfView", num(170.0))];
        let out = run_fx("ec.vr.blur", &vals, strip, 0.0, EffectEnv::default()).img;
        assert_eq!((out.width, out.height), (400, 1));
    }

    #[test]
    fn partial_field_scanlines_alternate_at_the_default_spacing() {
        let mut img = Image::new(128, 64);
        img.data.iter_mut().for_each(|p| *p = [0.5, 0.5, 0.5, 1.0]);
        // A 90 x 45 field works at half resolution; with only scanlines on, the default spacing
        // of 2 must still darken every other output row, not tint the whole picture evenly.
        let run = |scan: f64, radius: f64| {
            let vals = [
                ("geometricDistortion", num(0.0)),
                ("colorDistortion", num(0.0)),
                ("scanlines", num(scan)),
                ("target/radius", num(radius)),
                ("horizontalFieldOfView", num(90.0)),
                ("verticalFieldOfView", num(45.0)),
            ];
            run_fx("ec.vr.digitalglitch", &vals, img.clone(), 0.0, EffectEnv::default()).img
        };
        let off = run(0.0, 0.0);
        let ratio = |i: &Image, x: u32, y: u32| i.get(x as i64, y as i64)[0] / off.get(x as i64, y as i64)[0].max(1e-9);
        let on = run(100.0, 0.0);
        for y in 0..64u32 {
            let want = if y % 2 == 0 { 0.5 } else { 1.0 };
            for x in [0u32, 40, 64, 127] {
                assert!((ratio(&on, x, y) - want).abs() < 1e-3, "row {y} column {x}: {}", ratio(&on, x, y));
            }
        }
        // Target Point still limits them: a 10 degree region at the front darkens the middle
        // rows but not the frame's sides, 45 degrees away.
        let t = run(100.0, 10.0);
        assert!((ratio(&t, 64, 32) - 0.5).abs() < 1e-3, "{}", ratio(&t, 64, 32));
        assert!((ratio(&t, 64, 33) - 1.0).abs() < 1e-3, "{}", ratio(&t, 64, 33));
        assert!((ratio(&t, 0, 32) - 1.0).abs() < 1e-3, "{}", ratio(&t, 0, 32));
    }

    #[test]
    fn shrinking_output_frame_width_keeps_minification_filtering() {
        // A one-pixel dark line every four columns of a 512 x 256 panorama.
        let mut img = Image::new(512, 256);
        for y in 0..256 {
            for x in 0..512 {
                let v = if x % 4 == 0 { 0.0 } else { 1.0 };
                img.set(x, y, [v, v, v, 1.0]);
            }
        }
        // Equirectangular to equirectangular at a quarter of the width: each output pixel covers
        // four source columns, one of them dark, so the lines average to an even 75% grey
        // instead of vanishing (one bilinear sample reads only the two light columns between).
        let eq = run_fx(
            "ec.vr.converter",
            &[("sourceProjection", Value::Enum(0)), ("targetProjection", Value::Enum(0)), ("outputFrameWidth", num(128.0))],
            img.clone(),
            0.0,
            EffectEnv::default(),
        )
        .img;
        assert_eq!((eq.width, eq.height), (128, 64));
        for (i, p) in eq.data.iter().enumerate() {
            assert!((p[0] - 0.75).abs() < 0.02 && (p[3] - 1.0).abs() < 1e-4, "pixel {i}: {p:?}");
        }
        // Sphere to Plane shrinking a wide view the same way: in the middle of the view, where an
        // output pixel spans several lines, every pixel is a mix of the lines and the gaps, never
        // a clean gap or a clean line (towards the sides the flat view magnifies again).
        let plane = run_fx("ec.vr.spheretoplane", &[("horizontalFov", num(120.0)), ("outputFrameWidth", num(32.0))], img, 0.0, EffectEnv::default()).img;
        assert_eq!((plane.width, plane.height), (32, 16));
        for x in 8..24 {
            let p = plane.get(x, 8);
            assert!((0.55..=0.95).contains(&p[0]), "column {x}: {p:?}");
        }
    }

    #[test]
    fn converter_fulldome_and_eac() {
        let img = sphere_img(128, 64);
        let dome = run_fx("ec.vr.converter", &[("targetProjection", Value::Enum(8))], img.clone(), 0.0, EffectEnv::default()).img;
        // The centre looks at the zenith (+Y); the bottom edge at the front (+Z).
        let c = dome.get(64, 32);
        assert!((c[1] - 0.9).abs() < 0.03, "{c:?}");
        let f = dome.get(64, 62);
        assert!(f[2] > 0.8, "{f:?}");
        // EAC faces are equi-angular: a quarter of the front face sits at 22.5 degrees.
        let eac = Proj { kind: 7, fov: 90.0 };
        let cw = 128.0 / 3.0;
        let d = eac.dir(cw + 0.25 * cw, 16.0, 128.0, 64.0).unwrap();
        assert!((d[0].atan2(d[2]).to_degrees() + 22.5).abs() < 0.5, "{d:?}");
    }

    #[test]
    fn fulldome_fov_changes_both_projection_directions_without_changing_the_default() {
        let img = sphere_img(128, 64);
        let render = |vals: &[(&str, Value)]| run_fx("ec.vr.converter", vals, img.clone(), 0.0, EffectEnv::default()).img;
        let dome = Value::Enum(FULL_DOME);
        let target = render(&[("targetProjection", dome.clone())]);
        let legacy = render(&[("targetProjection", dome.clone()), ("targetHorizontalFov", num(24.2))]);
        assert_eq!(legacy, target);
        let narrow = render(&[("targetProjection", dome.clone()), ("targetFullDomeFov", num(90.0))]);
        // A 90° dome's rim sees higher elevation (more green) than a 180° dome's rim.
        assert!(narrow.get(64, 62)[1] > target.get(64, 62)[1] + 0.2);

        let default = render(&[("sourceProjection", dome.clone()), ("targetProjection", Value::Enum(0))]);
        let narrow = render(&[("sourceProjection", dome.clone()), ("targetProjection", Value::Enum(0)), ("sourceFullDomeFov", num(90.0))]);
        assert_eq!(default.get(64, 25)[3], 1.0);
        assert_eq!(narrow.get(64, 25)[3], 0.0);

        let changed = render(&[("sourceProjection", dome.clone()), ("targetProjection", dome), ("targetFullDomeFov", num(120.0))]);
        assert_ne!(changed, img, "two domes with different fields of view still need reprojecting");
    }

    #[test]
    fn rotate_sphere_pans_and_round_trips() {
        let img = sphere_img(96, 48);
        let a = run_fx("ec.vr.rotatesphere", &[("pan", num(90.0))], img.clone(), 0.0, EffectEnv::default());
        let b = run_fx("ec.vr.rotatesphere", &[("pan", num(-90.0))], a.img.clone(), 0.0, EffectEnv::default());
        let err: f32 = b.img.data.iter().zip(&img.data).map(|(p, q)| (p[0] - q[0]).abs()).sum::<f32>() / img.data.len() as f32;
        assert!(err < 0.01, "{err}");
        // A 90° pan is a horizontal shift by a quarter turn.
        let (x, y) = (10u32, 24u32);
        let shifted = img.get(((x + 24) % 96) as i64, y as i64);
        let got = a.img.get(x as i64, y as i64);
        let alt = img.get(((x + 72) % 96) as i64, y as i64);
        assert!((got[0] - shifted[0]).abs() < 0.02 || (got[0] - alt[0]).abs() < 0.02);
    }

    #[test]
    fn blur_is_seamless() {
        // A frame whose left and right edges differ: after blurring, the two edge columns agree
        // (they are neighbours on the sphere).
        let mut img = Image::new(64, 32);
        for y in 0..32 {
            for x in 0..64 {
                let v = if x < 4 {
                    1.0
                } else if x >= 60 {
                    0.0
                } else {
                    0.5
                };
                img.set(x, y, [v, v, v, 1.0]);
            }
        }
        let out = run_fx("ec.vr.blur", &[("blurriness", num(8.0))], img.clone(), 0.0, EffectEnv::default());
        let (l, r) = (out.img.get(0, 16)[0], out.img.get(63, 16)[0]);
        assert!((l - r).abs() < 0.2, "{l} {r}");
        assert!(r > 0.2 && l < 0.85);
        // Pole rows are uniform (every pixel of the top row is the same point).
        let top: Vec<f32> = (0..64).map(|x| out.img.get(x, 0)[0]).collect();
        let spread = top.iter().cloned().fold(f32::MIN, f32::max) - top.iter().cloned().fold(f32::MAX, f32::min);
        assert!(spread < 0.1, "{spread}");
        // Constant images stay constant.
        let flat = Image::filled(32, 16, [0.3, 0.3, 0.3, 1.0]);
        let o = run_fx("ec.vr.blur", &[], flat, 0.0, EffectEnv::default());
        assert!(o.img.data.iter().all(|p| (p[0] - 0.3).abs() < 1e-4));
    }

    #[test]
    fn stereo_layouts_process_each_eye() {
        let mut img = Image::new(32, 32);
        for y in 0..32 {
            for x in 0..32 {
                let v = if y < 16 { 0.2 } else { 0.8 };
                img.set(x, y, [v, v, v, 1.0]);
            }
        }
        // Over/under: blurring each eye keeps the eyes separate.
        let o = run_fx("ec.vr.blur", &[("frameLayout", Value::Enum(1)), ("blurriness", num(10.0))], img.clone(), 0.0, EffectEnv::default());
        assert!((o.img.get(5, 15)[0] - 0.2).abs() < 1e-4 && (o.img.get(5, 16)[0] - 0.8).abs() < 1e-4);
        let mono = run_fx("ec.vr.blur", &[("blurriness", num(10.0))], img, 0.0, EffectEnv::default());
        assert!((mono.img.get(5, 15)[0] - 0.2).abs() > 0.01);
    }

    #[test]
    fn sphere_to_plane_and_back() {
        let img = sphere_img(128, 64);
        // The centre of a 2D view looking forward sees +Z (blue 0.9).
        let v = run_fx("ec.vr.spheretoplane", &[], img.clone(), 0.0, EffectEnv::default());
        let c = v.img.get(64, 32);
        assert!((c[2] - 0.9).abs() < 0.02, "{c:?}");
        // Looking up (tilt 90°): +Y (green 0.9).
        let up = run_fx("ec.vr.spheretoplane", &[("tilt", num(-90.0))], img.clone(), 0.0, EffectEnv::default());
        let u = up.img.get(64, 32);
        let dn = run_fx("ec.vr.spheretoplane", &[("tilt", num(90.0))], img, 0.0, EffectEnv::default());
        let d = dn.img.get(64, 32);
        assert!((u[1] - 0.9).abs() < 0.03 || (d[1] - 0.9).abs() < 0.03, "{u:?} {d:?}");
        // Plane to sphere puts the picture in front, transparent behind.
        let pic = Image::filled(64, 32, [1.0, 0.0, 0.0, 1.0]);
        let s = run_fx("ec.vr.planetosphere", &[], pic, 0.0, EffectEnv::default());
        assert!(s.img.get(32, 16)[3] > 0.99 && s.img.get(1, 16)[3] < 0.01);
    }

    #[test]
    fn rotate_invert_undoes_rotation_and_options_take_effect() {
        let img = sphere_img(64, 32);
        let rot = [("pan", num(40.0)), ("tilt", num(15.0))];
        let a = run_fx("ec.vr.rotatesphere", &rot, img.clone(), 0.0, EffectEnv::default());
        let mut inv = rot.to_vec();
        inv.push(("invertRotation", Value::Bool(true)));
        let back = run_fx("ec.vr.rotatesphere", &inv, a.img.clone(), 0.0, EffectEnv::default());
        let c = back.img.get(32, 16);
        let o = img.get(32, 16);
        assert!((0..3).all(|k| (c[k] - o[k]).abs() < 0.08), "{c:?} {o:?}");
        // Falloff Invert, salt-and-pepper De-Noise and the VR fractal types all change the output.
        let f0 = run_fx("ec.vr.chromaticaberrations", &[], img.clone(), 0.0, EffectEnv::default());
        let f1 = run_fx("ec.vr.chromaticaberrations", &[("falloffInvert", Value::Bool(true))], img.clone(), 0.0, EffectEnv::default());
        assert_ne!(f0.img.data, f1.img.data);
        let d0 = run_fx("ec.vr.denoise", &[], img.clone(), 0.0, EffectEnv::default());
        let d1 = run_fx("ec.vr.denoise", &[("noiseType", Value::Enum(1))], img.clone(), 0.0, EffectEnv::default());
        assert_ne!(d0.img.data, d1.img.data);
        let n: Vec<_> =
            (0..4).map(|t| run_fx("ec.vr.fractalnoise", &[("fractalType", Value::Enum(t))], img.clone(), 0.0, EffectEnv::default()).img.data).collect();
        assert!(n[0] != n[1] && n[1] != n[2] && n[2] != n[3]);
    }

    #[test]
    fn generators_and_filters_are_deterministic_and_seamless() {
        let img = sphere_img(64, 32);
        for (id, vals) in [
            ("ec.vr.fractalnoise", vec![]),
            ("ec.vr.colorgradients", vec![]),
            ("ec.vr.glow", vec![("luminanceThreshold", num(50.0))]),
            ("ec.vr.sharpen", vec![]),
            ("ec.vr.denoise", vec![]),
            ("ec.vr.chromaticaberrations", vec![]),
            ("ec.vr.digitalglitch", vec![]),
        ] {
            let a = run_fx(id, &vals, img.clone(), 0.5, EffectEnv::default());
            let b = run_fx(id, &vals, img.clone(), 0.5, EffectEnv::default());
            assert_eq!(a.img.data, b.img.data, "{id}");
            assert!(a.img.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "{id}");
        }
        // Fractal noise is continuous across the seam: the first and last columns are close.
        let n = run_fx("ec.vr.fractalnoise", &[], img.clone(), 0.0, EffectEnv::default());
        let mut worst = 0.0f32;
        for y in 0..32 {
            worst = worst.max((n.img.get(0, y)[0] - n.img.get(63, y)[0]).abs());
        }
        assert!(worst < 0.15, "{worst}");
        // Gradients reach the point colour at the point.
        let pts = [
            ("point1", Value::Vec2([16.0, 16.0])),
            ("point2", Value::Vec2([32.0, 8.0])),
            ("point3", Value::Vec2([48.0, 16.0])),
            ("point4", Value::Vec2([32.0, 24.0])),
        ];
        let g = run_fx("ec.vr.colorgradients", &pts, img.clone(), 0.0, EffectEnv::default());
        let px = g.img.get(16, 16);
        assert!(px[0] > 0.8 && px[1] < 0.3, "{px:?}");
        // Glitch changes over time.
        let g0 = run_fx("ec.vr.digitalglitch", &[], img.clone(), 0.0, EffectEnv::default());
        let g1 = run_fx("ec.vr.digitalglitch", &[], img.clone(), 3.3, EffectEnv::default());
        assert_ne!(g0.img.data, g1.img.data);
    }

    // ---------------------------------------------------------------- #4368: AE's missing properties

    /// The properties After Effects has that these effects lacked (#4368), by effect id.
    const NEW_PROPS: &[(&str, &[&str])] = &[
        (
            "ec.vr.digitalglitch",
            &[
                "Horizontal Field of View",
                "Vertical Field of View",
                "POI Scale",
                "POI Aspect",
                "Geometry Distortion X",
                "Geometry Distortion Y",
                "Geometry Distortion Z",
                "Color Evolution",
                "Scale X",
                "Scale Y",
                "Scale Z",
                "Translate X",
                "Translate Y",
                "Translate Z",
                "Sub Influence",
                "Sub Scaling",
                "Noise Strength",
                "Noise Quantity",
                "Noise Scale",
                "Noise Evolution",
                "Color Noise",
            ],
        ),
        (
            "ec.vr.colorgradients",
            &["Horizontal Field of View", "Vertical Field of View", "Gradient Blend", "Point 6", "Color 6", "Point 7", "Color 7", "Point 8", "Color 8"],
        ),
        (
            "ec.vr.planetosphere",
            &[
                "Horizontal Field of View",
                "Vertical Field of View",
                "Stereo Disparity (Degrees)",
                "Projection Tilt (X Axis)",
                "Projection Pan (Y Axis)",
                "Projection Roll (Z Axis)",
            ],
        ),
        ("ec.vr.fractalnoise", &["Horizontal Field of View", "Vertical Field of View", "Sub Tilt (X Axis)", "Sub Pan (Y Axis)", "Sub Roll (Z Axis)"]),
        ("ec.vr.spheretoplane", &["Input Format", "Output Frame Width", "Output Frame Ratio", "Invert Rotation"]),
        ("ec.vr.converter", &["Output Frame Width", "Invert Rotation"]),
        ("ec.vr.blur", &["Horizontal Field of View", "Vertical Field of View"]),
        ("ec.vr.chromaticaberrations", &["Horizontal Field of View", "Vertical Field of View"]),
        ("ec.vr.denoise", &["Horizontal Field of View", "Vertical Field of View"]),
        ("ec.vr.glow", &["Horizontal Field of View", "Vertical Field of View"]),
        ("ec.vr.rotatesphere", &["Horizontal Field of View", "Vertical Field of View"]),
        ("ec.vr.sharpen", &["Horizontal Field of View", "Vertical Field of View"]),
    ];

    #[test]
    fn after_effects_properties_are_present_and_fov_follows_the_frame_layout() {
        let all = specs();
        for (id, names) in NEW_PROPS {
            let s = all.iter().find(|s| s.id == *id).unwrap();
            let have: Vec<&str> = s.params.iter().map(|p| p.name).collect();
            for n in *names {
                assert!(have.contains(n), "{id} lacks {n}");
            }
            if !matches!(*id, "ec.vr.converter" | "ec.vr.spheretoplane") {
                assert_eq!(&have[..3], ["Frame Layout", "Horizontal Field of View", "Vertical Field of View"], "{id}");
            }
        }
        let names = |id: &str| all.iter().find(|s| s.id == id).unwrap().params.iter().map(|p| p.name).collect::<Vec<_>>();
        // After Effects' order within the groups the effects share.
        let order = |id: &str, seq: &[&str]| {
            let n = names(id);
            let at: Vec<usize> = seq.iter().map(|s| n.iter().position(|x| x == s).unwrap_or_else(|| panic!("{id} lacks {s}"))).collect();
            assert!(at.windows(2).all(|w| w[0] < w[1]), "{id}: {seq:?} out of order {at:?}");
        };
        order(
            "ec.vr.digitalglitch",
            &[
                "Horizontal Field of View",
                "Vertical Field of View",
                "POI Scale",
                "POI Aspect",
                "Master Amplitude",
                "Color Distortion",
                "Color Evolution",
                "Scale X",
                "Sub Influence",
                "Noise Strength",
                "Color Noise",
                "Random Seed",
            ],
        );
        order("ec.vr.colorgradients", &["Gradient Power", "Gradient Blend", "Point 6", "Color 8", "Opacity", "Blending Mode"]);
        order(
            "ec.vr.planetosphere",
            &["Scale (Degrees)", "Stereo Disparity (Degrees)", "Feather", "Tilt (X Axis)", "Projection Tilt (X Axis)", "Projection Roll (Z Axis)"],
        );
        order("ec.vr.fractalnoise", &["Sub Scaling", "Sub Tilt (X Axis)", "Sub Roll (Z Axis)", "Random Seed"]);
        order("ec.vr.spheretoplane", &["Input Format", "Output Frame Width", "Output Frame Ratio", "Horizontal FOV", "Roll (Z Axis)", "Invert Rotation"]);
        order("ec.vr.converter", &["Target Horizontal FOV", "Output Frame Width", "Tilt (X Axis)", "Roll (Z Axis)", "Invert Rotation"]);
        // Parameter ids stay unique within each effect.
        for s in &all {
            let mut ids: Vec<&str> = s.params.iter().map(|p| p.id).collect();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), s.params.len(), "{}", s.id);
        }
    }

    /// An instance saved before the new controls existed has none of them.
    #[test]
    fn projects_saved_without_the_new_controls_render_unchanged() {
        let img = sphere_img(96, 48);
        for (id, names) in NEW_PROPS {
            let s = crate::find(id).unwrap();
            let size = [96.0, 48.0];
            let full = Params { values: s.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, size))).collect() };
            let mut old = full.clone();
            for p in s.params.iter().filter(|p| names.contains(&p.name)) {
                old.values.remove(p.id);
            }
            assert!(old.values.len() < full.values.len(), "{id}");
            assert!(!cpu_only(id, &old), "{id}: an old instance stays on the GPU path");
            assert!(!cpu_only(id, &full), "{id}: the defaults stay on the GPU path");
            let render = |pr: &Params| {
                let ctx = EffectCtx { params: pr, time: 0.7, layer_size: size, seed: 1, adjustment: false, env: EffectEnv::default() };
                crate::apply(s, &ctx, Buf { img: img.clone(), offset: [0.0; 2], scale: 1.0 }).img
            };
            assert_eq!(render(&old), render(&full), "{id}");
        }
    }

    #[test]
    fn a_partial_field_of_view_works_on_the_sphere_the_frame_sits_in() {
        // A 180 x 90 degree frame: its left and right edges are not neighbours on the sphere.
        let mut img = Image::new(64, 32);
        for y in 0..32 {
            for x in 0..64 {
                let v = if x < 32 { 1.0 } else { 0.0 };
                img.set(x, y, [v, v, v, 1.0]);
            }
        }
        let blur = |vals: &[(&str, Value)]| run_fx("ec.vr.blur", vals, img.clone(), 0.0, EffectEnv::default()).img;
        let whole = blur(&[("blurriness", num(12.0))]);
        let part = blur(&[("blurriness", num(12.0)), ("horizontalFieldOfView", num(180.0)), ("verticalFieldOfView", num(90.0))]);
        assert_eq!((part.width, part.height), (64, 32));
        // Whole sphere: the seam mixes the white left edge with the black right edge.
        assert!(whole.get(0, 16)[0] < 0.9, "{:?}", whole.get(0, 16));
        // Partial frame: nothing continues past the edge, the white stays white.
        // (colour over coverage: the frame's own edge fades into the transparent surroundings.)
        let white = |i: &Image| i.get(0, 16)[0] / i.get(0, 16)[3].max(1e-6);
        assert!(white(&part) > white(&whole) + 0.05, "{:?} vs {:?}", part.get(0, 16), whole.get(0, 16));
        // A frame with the full field is the frame itself.
        let same = blur(&[("blurriness", num(12.0)), ("horizontalFieldOfView", num(360.0)), ("verticalFieldOfView", num(180.0))]);
        assert_eq!(same, whole);
        // Every field-aware effect accepts a narrow field without growing or failing.
        for s in specs().iter().filter(|s| s.params.iter().any(|p| p.id == "horizontalFieldOfView")) {
            let o = run_fx(s.id, &[("horizontalFieldOfView", num(20.0)), ("verticalFieldOfView", num(10.0))], img.clone(), 0.0, EffectEnv::default()).img;
            assert_eq!((o.width, o.height), (64, 32), "{}", s.id);
        }
    }

    #[test]
    fn every_vr_effect_survives_empty_images_with_full_and_partial_fov() {
        let on: Vec<(&str, Value)> = vec![
            ("noiseLevel", num(50.0)),
            ("sharpenAmount", num(50.0)),
            ("aberrationRed", num(50.0)),
            ("tilt", num(10.0)),
            ("blurriness", num(12.0)),
            ("glowBrightness", num(100.0)),
            ("outputFrameRatio", num(2.0)),
        ];
        for s in specs() {
            for fov in [(360.0, 180.0), (90.0, 60.0)] {
                for layout in [0u32, 1, 2] {
                    for (w, h) in [(0u32, 0u32), (0, 4), (4, 0), (1, 1)] {
                        let mut ov = on.clone();
                        ov.push(("horizontalFieldOfView", num(fov.0)));
                        ov.push(("verticalFieldOfView", num(fov.1)));
                        ov.push(("frameLayout", Value::Enum(layout)));
                        ov.retain(|(k, _)| s.params.iter().any(|p| p.id == *k));
                        let o = run_fx(s.id, &ov, Image::new(w, h), 0.0, EffectEnv::default()).img;
                        assert_eq!((o.width, o.height), (w, h), "{} {fov:?} layout {layout}", s.id);
                    }
                }
            }
        }
    }

    /// The six faces of a 3 x 2 cube map in contrasting flat colours.
    fn colored_cube(face: u32) -> (Image, [Px; 6]) {
        let cols: [Px; 6] =
            [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 0.0, 1.0], [0.0, 1.0, 1.0, 1.0], [1.0, 0.0, 1.0, 1.0]];
        let (grid, cells) = cube_grid(2);
        let mut img = Image::new(grid.0 * face, grid.1 * face);
        for (i, (cx, cy)) in cells.iter().enumerate() {
            for y in 0..face {
                for x in 0..face {
                    img.set(cx * face + x, cy * face + y, cols[i]);
                }
            }
        }
        (img, cols)
    }

    #[test]
    fn output_frame_width_projects_from_the_original_cube_faces() {
        let (img, cols) = colored_cube(20);
        // 60 x 40 atlas to a 40-wide frame: the 20-pixel faces do not line up with the new pixels.
        let out = run_fx(
            "ec.vr.converter",
            &[("sourceProjection", Value::Enum(2)), ("targetProjection", Value::Enum(0)), ("outputFrameWidth", num(40.0))],
            img.clone(),
            0.0,
            EffectEnv::default(),
        );
        assert_eq!((out.img.width, out.img.height), (40, 27));
        assert!((out.scale - 40.0 / 60.0).abs() < 1e-9);
        let pure = |p: &Px| cols.iter().any(|c| (0..4).all(|k| (p[k] - c[k]).abs() < 1e-4));
        assert!(out.img.data.iter().all(pure), "a face bled into its neighbour");
        // Sphere to Plane reads a cube-map input the same way.
        let plane = run_fx("ec.vr.spheretoplane", &[("inputFormat", Value::Enum(2)), ("outputFrameWidth", num(40.0))], img, 0.0, EffectEnv::default());
        assert_eq!((plane.img.width, plane.img.height), (40, 27));
        assert!(plane.img.data.iter().all(pure), "a face bled into its neighbour");
    }

    #[test]
    fn cube_faces_with_fractional_edges_do_not_pick_up_their_neighbours() {
        // Atlases whose faces are not whole pixels (42.67 wide; 32.5 wide with an edge on a pixel
        // centre): the edges cut through or sit on pixels. Each pixel takes the colour of the face
        // its centre is in, so a clean read of a face is one flat colour.
        let cols: [Px; 6] =
            [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 0.0, 1.0], [0.0, 1.0, 1.0, 1.0], [1.0, 0.0, 1.0, 1.0]];
        let pure = |p: &Px| cols.iter().any(|c| (0..4).all(|k| (p[k] - c[k]).abs() < 1e-4));
        for (kind, aw, ah) in [(2u32, 128u32, 64u32), (1, 130, 96)] {
            let (grid, cells) = cube_grid(kind);
            let mut img = Image::new(aw, ah);
            for y in 0..ah {
                for x in 0..aw {
                    let cell = (((x as f64 + 0.5) * grid.0 as f64 / aw as f64) as u32, ((y as f64 + 0.5) * grid.1 as f64 / ah as f64) as u32);
                    img.set(x, y, cells.iter().position(|c| *c == cell).map_or([0.2, 0.2, 0.2, 1.0], |f| cols[f]));
                }
            }
            // Just inside every edge of every face reads that face.
            let pr = Proj { kind, fov: 360.0 };
            for (f, (fwd, right, up)) in FACES.iter().enumerate() {
                for (a, b) in [(0.9999, 0.0), (-0.9999, 0.0), (0.0, 0.9999), (0.0, -0.9999), (0.9999, 0.9999), (-0.9999, -0.9999)] {
                    let d = [fwd[0] + right[0] * a + up[0] * b, fwd[1] + right[1] * a + up[1] * b, fwd[2] + right[2] * a + up[2] * b];
                    let got = pr.sample(&img, norm(d));
                    assert!((0..4).all(|k| (got[k] - cols[f][k]).abs() < 1e-4), "kind {kind} face {f} edge ({a}, {b}): {got:?}");
                }
            }
            let plane = run_fx("ec.vr.spheretoplane", &[("inputFormat", Value::Enum(kind))], img.clone(), 0.0, EffectEnv::default());
            assert!(plane.img.data.iter().all(pure), "Sphere to Plane blended a neighbouring face (kind {kind})");
            let eq =
                run_fx("ec.vr.converter", &[("sourceProjection", Value::Enum(kind)), ("targetProjection", Value::Enum(0))], img, 0.0, EffectEnv::default());
            assert!(eq.img.data.iter().all(pure), "VR Converter blended a neighbouring face (kind {kind})");
        }
    }

    #[test]
    fn partial_field_fractal_noise_is_the_centre_of_the_full_sphere_result() {
        let img = sphere_img(64, 32);
        for (evo, kind) in [(0.0, 0u32), (120.0, 1)] {
            let vals = [("evolution", num(evo)), ("fractalType", Value::Enum(kind)), ("opacity", num(60.0))];
            let mut part: Vec<(&str, Value)> = vals.to_vec();
            part.extend([("horizontalFieldOfView", num(180.0)), ("verticalFieldOfView", num(90.0))]);
            let got = run_fx("ec.vr.fractalnoise", &part, img.clone(), 0.0, EffectEnv::default()).img;
            // The full-sphere frame the 180 x 90 view sits in: twice as wide and tall, the view in the middle.
            let canvas = img.crop(-32, -16, 128, 64);
            let full = run_fx("ec.vr.fractalnoise", &vals, canvas, 0.0, EffectEnv::default()).img;
            assert_eq!(got, full.crop(32, 16, 64, 32), "fractal type {kind}");
        }
    }

    #[test]
    fn digital_glitch_new_controls_each_change_the_picture() {
        let img = sphere_img(128, 64);
        let run = |vals: &[(&str, Value)]| run_fx("ec.vr.digitalglitch", vals, img.clone(), 0.5, EffectEnv::default()).img;
        let still = [("geometric/verticalDisplacement", num(100.0)), ("distortionRate", num(0.0))];
        let base = run(&still);
        let with = |extra: &[(&str, Value)]| {
            let mut v = still.to_vec();
            v.extend_from_slice(extra);
            run(&v)
        };
        for (id, v) in [
            ("geometryDistortionX", num(100.0)),
            ("geometryDistortionY", num(100.0)),
            ("geometryDistortionZ", num(200.0)),
            ("transform/scaleX", num(25.0)),
            ("transform/scaleY", num(300.0)),
            ("transform/translateX", num(50.0)),
            ("transform/translateY", num(50.0)),
            ("subSettings/subInfluence", num(100.0)),
            ("noise/strength", num(50.0)),
            ("target/radius", num(40.0)),
        ] {
            assert_ne!(with(&[(id, v.clone())]), base, "{id}");
        }
        // Scale Z / Translate Z / Color Evolution move the pattern in time.
        let moving = |extra: &[(&str, Value)]| {
            let mut v = vec![("distortionRate", num(8.0))];
            v.extend_from_slice(extra);
            run(&v)
        };
        let m = moving(&[]);
        assert_ne!(moving(&[("transform/scaleZ", num(400.0))]), m, "scaleZ");
        assert_ne!(moving(&[("transform/translateZ", num(250.0))]), m, "translateZ");
        assert_ne!(moving(&[("colorEvolution", num(135.0))]), m, "colorEvolution");
        // Color Evolution only moves the colour split: with no colour split nothing changes.
        assert_eq!(moving(&[("colorDistortion", num(0.0)), ("colorEvolution", num(135.0))]), moving(&[("colorDistortion", num(0.0))]));
        // Noise: Quantity, Scale, Evolution and Color Noise shape it.
        let noisy = |extra: &[(&str, Value)]| {
            let mut v = vec![("noise/strength", num(60.0))];
            v.extend_from_slice(extra);
            run(&v)
        };
        let n = noisy(&[]);
        for (id, v) in [("noise/quantity", num(100.0)), ("noise/scale", num(9.0)), ("noise/evolution", num(200.0)), ("noise/colorNoise", num(100.0))] {
            assert_ne!(noisy(&[(id, v.clone())]), n, "{id}");
        }
        // Mono noise moves the three channels together.
        let px = noisy(&[("noise/quantity", num(100.0)), ("noise/strength", num(10.0))]);
        let src = run(&[("noise/strength", num(0.0))]);
        let diff = |i: usize| px.get(40, 20)[i] - src.get(40, 20)[i];
        assert!((diff(0) - diff(1)).abs() < 1e-5 && (diff(1) - diff(2)).abs() < 1e-5);
        // POI Scale grows the target region; POI Aspect reshapes it.
        let region = |extra: &[(&str, Value)]| {
            let mut v = vec![("target/radius", num(30.0)), ("geometric/verticalDisplacement", num(100.0)), ("distortionRate", num(0.0))];
            v.extend_from_slice(extra);
            run(&v)
        };
        let r = region(&[]);
        assert_ne!(region(&[("poiScale", num(300.0))]), r, "poiScale");
        assert_ne!(region(&[("poiAspect", num(3.0))]), r, "poiAspect");
        let touched = |i: &Image| i.data.iter().zip(&img.data).filter(|(a, b)| a != b).count();
        assert!(touched(&region(&[("poiScale", num(300.0))])) > touched(&r), "a bigger region touches more");
        assert!(touched(&region(&[("poiScale", num(30.0))])) < touched(&r), "a smaller region touches less");
    }

    #[test]
    fn color_gradients_new_points_and_blend() {
        let img = sphere_img(64, 32);
        let run = |vals: &[(&str, Value)]| run_fx("ec.vr.colorgradients", vals, img.clone(), 0.0, EffectEnv::default()).img;
        let base = run(&[]);
        let six = run(&[("enablePoint6", Value::Bool(true))]);
        assert_ne!(six, base, "point 6");
        let eight = run(&[("enablePoint6", Value::Bool(true)), ("enablePoint7", Value::Bool(true)), ("enablePoint8", Value::Bool(true))]);
        assert_ne!(eight, six, "points 7 and 8");
        assert_ne!(run(&[("enablePoint8", Value::Bool(true))]), base, "point 8");
        // Gradient Blend 0: every place takes its nearest point's colour (few distinct colours).
        let hard = run(&[("gradientBlend", num(0.0))]);
        let distinct = |i: &Image| {
            let mut v: Vec<[u32; 3]> = i.data.iter().map(|p| [p[0].to_bits(), p[1].to_bits(), p[2].to_bits()]).collect();
            v.sort_unstable();
            v.dedup();
            v.len()
        };
        assert!(distinct(&hard) <= 4, "{}", distinct(&hard));
        assert!(distinct(&base) > 8);
        let half = run(&[("gradientBlend", num(50.0))]);
        assert!(half != hard && half != base);
    }

    #[test]
    fn fractal_sub_rotation_and_plane_to_sphere_projection_rotation() {
        let img = sphere_img(64, 32);
        let fr = |vals: &[(&str, Value)]| run_fx("ec.vr.fractalnoise", vals, img.clone(), 0.0, EffectEnv::default()).img;
        let base = fr(&[]);
        for id in ["subSettings/subTilt", "subSettings/subPan", "subSettings/subRoll"] {
            assert_ne!(fr(&[(id, num(40.0))]), base, "{id}");
        }
        // One octave has no finer octave to turn.
        assert_eq!(fr(&[("complexity", num(1.0)), ("subSettings/subPan", num(40.0))]), fr(&[("complexity", num(1.0))]));

        let pts = |vals: &[(&str, Value)]| run_fx("ec.vr.planetosphere", vals, img.clone(), 0.0, EffectEnv::default()).img;
        let p0 = pts(&[]);
        for id in ["rotateProjection/tilt", "rotateProjection/pan", "rotateProjection/roll"] {
            assert_ne!(pts(&[(id, num(30.0))]), p0, "{id}");
        }
        // Stereo Disparity separates the eyes, and means nothing for a mono frame.
        let stereo = |d: f64| pts(&[("frameLayout", Value::Enum(1)), ("stereoDisparity", num(d))]);
        assert_ne!(stereo(10.0), stereo(0.0));
        assert_eq!(pts(&[("stereoDisparity", num(10.0))]), p0);
    }

    #[test]
    fn converters_size_and_invert_their_output() {
        let img = sphere_img(64, 32);
        // Output Frame Width: the layer keeps its size, the conversion gets more pixels.
        let wide = run_fx("ec.vr.converter", &[("outputFrameWidth", num(128.0)), ("targetProjection", Value::Enum(0))], img.clone(), 0.0, EffectEnv::default());
        assert_eq!((wide.img.width, wide.img.height), (128, 64));
        assert!((wide.scale - 2.0).abs() < 1e-9);
        let unchanged = run_fx("ec.vr.converter", &[("targetProjection", Value::Enum(0))], img.clone(), 0.0, EffectEnv::default());
        assert_eq!(unchanged.img, img);
        // Invert Rotation undoes the rotation.
        let turn = [("targetProjection", Value::Enum(0)), ("pan", num(50.0)), ("tilt", num(20.0))];
        let fwd = run_fx("ec.vr.converter", &turn, img.clone(), 0.0, EffectEnv::default()).img;
        let mut inverted = turn.to_vec();
        inverted.push(("invertRotation", Value::Bool(true)));
        let back = run_fx("ec.vr.converter", &inverted, fwd, 0.0, EffectEnv::default()).img;
        let err: f32 = back.data.iter().zip(&img.data).map(|(a, b)| (a[0] - b[0]).abs()).sum::<f32>() / img.data.len() as f32;
        assert!(err < 0.02, "{err}");

        // Sphere to Plane: width, ratio, input format and inverted rotation.
        let sp = |vals: &[(&str, Value)]| run_fx("ec.vr.spheretoplane", vals, img.clone(), 0.0, EffectEnv::default());
        let base = sp(&[]);
        let w = sp(&[("outputFrameWidth", num(96.0))]);
        assert_eq!((w.img.width, w.img.height), (96, 48));
        let tall = sp(&[("outputFrameRatio", num(4.0))]).img;
        assert_eq!((tall.width, tall.height), (64, 32));
        assert_eq!(tall.get(32, 0)[3], 0.0, "letterbox");
        assert!(tall.get(32, 16)[3] > 0.99);
        assert_ne!(sp(&[("inputFormat", Value::Enum(1))]).img, base.img, "input format");
        assert_ne!(sp(&[("tilt", num(30.0)), ("invertRotation", Value::Bool(true))]).img, sp(&[("tilt", num(30.0))]).img, "invert");
    }

    #[test]
    fn partial_fov_keeps_points_pictures_and_target_restriction_true() {
        // A positive target radius scaled to nothing stays a restriction (it does not turn into "everywhere").
        let img = sphere_img(128, 64);
        let run = |vals: &[(&str, Value)]| run_fx("ec.vr.digitalglitch", vals, img.clone(), 0.5, EffectEnv::default()).img;
        let off = run(&[("target/radius", num(30.0)), ("poiScale", num(0.0)), ("geometric/verticalDisplacement", num(100.0))]);
        assert_eq!(off, img);

        // A gradient point keeps its colour at the point on a partial frame: point 1 (red) at the middle.
        let g = |vals: &[(&str, Value)]| run_fx("ec.vr.colorgradients", vals, sphere_img(64, 32), 0.0, EffectEnv::default()).img;
        let at = [
            ("horizontalFieldOfView", num(180.0)),
            ("enablePoint2", Value::Bool(false)),
            ("enablePoint3", Value::Bool(false)),
            ("enablePoint4", Value::Bool(false)),
            ("enablePoint5", Value::Bool(false)),
            ("point1", Value::Vec2([32.0, 16.0])),
        ];
        let o = g(&at);
        let c = o.get(32, 16);
        assert!(c[0] > 0.9 && c[1] < 0.1, "{c:?}");

        // Plane to Sphere keeps the picture's size: the same 90 degrees wide on a 180 degree frame.
        let mut flat = Image::new(64, 32);
        flat.data.iter_mut().for_each(|p| *p = [1.0, 1.0, 1.0, 1.0]);
        let pts = |vals: &[(&str, Value)]| run_fx("ec.vr.planetosphere", vals, flat.clone(), 0.0, EffectEnv::default()).img;
        let covered = |i: &Image| i.data.iter().filter(|p| p[3] > 0.5).count() as f64 / i.data.len() as f64;
        let whole = covered(&pts(&[]));
        let part = covered(&pts(&[("horizontalFieldOfView", num(180.0)), ("verticalFieldOfView", num(180.0))]));
        // Half the sphere's width in the frame: the picture covers about twice the share of it.
        assert!((part / whole - 2.0).abs() < 0.3, "{whole} {part}");
    }
}
