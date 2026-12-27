//! Moving-frame transitions: Animation, Slide, Transformers and the camera-style Smart Tools.

use std::f32::consts::{FRAC_PI_2, PI};
use std::ops::RangeInclusive;

use rayon::prelude::*;

use super::cards::{Card, V3, eye, focal_for};
use super::{
    MAX_BLUR_SAMPLES, Tx, bell, ease_in, ease_in_out, ease_out, hash, line_frame, mean_of_few, mix, mix_frames, over, paint, peak_travel, push_gap,
    push_shutter, sample_times, samples_for, scale4, shutter, shutter_along, smear, smoothstep, spread_few, spread_samples, temporal, zoom_frame,
};
use crate::image::Image;

/// One textured card in a 3D scene.
#[derive(Clone, Copy)]
pub(crate) struct Layer<'a> {
    pub card: Card,
    pub front: &'a Image,
    /// Image on the back face (mirrored so it reads correctly after a half turn about
    /// the y axis (`mirror_y = false`) or the x axis (`mirror_y = true`)); `None` = one-sided.
    pub back: Option<&'a Image>,
    pub mirror_y: bool,
    /// Visible part of the card in image pixels (x0, y0, x1, y1).
    pub clip: [f32; 4],
    pub shade: bool,
    pub opacity: f32,
}

impl<'a> Layer<'a> {
    pub fn new(card: Card, front: &'a Image) -> Self {
        Layer { card, front, back: None, mirror_y: false, clip: [0.0, 0.0, front.w as f32, front.h as f32], shade: false, opacity: 1.0 }
    }
    fn with_back(mut self, back: &'a Image, mirror_y: bool) -> Self {
        self.back = Some(back);
        self.mirror_y = mirror_y;
        self
    }
    fn clipped(mut self, c: [f32; 4]) -> Self {
        self.clip = c;
        self
    }
    fn shaded(mut self) -> Self {
        self.shade = true;
        self
    }
}

/// Composite the layers seen through screen pixel (x, y), nearest last.
pub(crate) fn composite(layers: &[Layer], eye: V3, x: f32, y: f32) -> [f32; 4] {
    const MAX: usize = 8;
    let mut hits = [(0.0f32, [0.0f32; 4]); MAX];
    let mut nh = 0;
    for l in layers {
        let Some((lx, ly, depth, front)) = l.card.hit(eye, x, y) else { continue };
        let [x0, y0, x1, y1] = l.clip;
        let edge = (lx - x0).min(x1 - lx).min(ly - y0).min(y1 - ly);
        let cov = (edge + 0.5).clamp(0.0, 1.0);
        if cov <= 0.0 {
            continue;
        }
        let (img, sx, sy) = if front {
            (l.front, lx, ly)
        } else if let Some(b) = l.back {
            if l.mirror_y { (b, lx, b.h as f32 - ly) } else { (b, b.w as f32 - lx, ly) }
        } else {
            continue;
        };
        let mut c = img.sample_bilinear_clamped(sx, sy);
        let mut k = cov * l.opacity;
        if l.shade {
            let n = cross(l.card.ex, l.card.ey);
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-9);
            let facing = (n[2] / len).abs();
            let light = 0.45 + 0.55 * facing;
            c = [c[0] * light, c[1] * light, c[2] * light, c[3]];
        }
        k = k.clamp(0.0, 1.0);
        if nh < MAX {
            hits[nh] = (depth, scale4(c, k));
            nh += 1;
        }
    }
    let hits = &mut hits[..nh];
    hits.sort_by(|a, b| b.0.total_cmp(&a.0));
    hits.iter().fold([0.0; 4], |acc, (_, c)| over(acc, *c))
}

fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Render a card scene built for each motion-blur time sample.
///
/// With a real shutter (`Tx::frames`) the sample count is the distance the fastest card corner
/// moves on screen while the shutter is open.
fn scene<'a>(t: &Tx<'a>, focal: f32, blur: (f32, usize), build: impl Fn(f32) -> Vec<Layer<'a>> + Sync) -> Image {
    let (sh, n) = blur;
    let n = if t.frames.is_some() && sh > 0.0 && n > 1 { corner_travel(t, focal, sh, &build).map_or(n, samples_for) } else { n };
    scene_sampled(t, focal, (sh, n), build)
}

/// The pixels a card corner moves on screen over the shutter, at the speed of the fastest one ([`peak_travel`]).
/// `None` where the scene changes its cards in between or a corner passes behind the eye.
fn corner_travel<'a>(t: &Tx<'a>, focal: f32, sh: f32, build: &impl Fn(f32) -> Vec<Layer<'a>>) -> Option<f32> {
    let e = eye(t.wf, t.hf, focal);
    let on_screen = |l: &Layer, lx: f32, ly: f32| -> Option<(f32, f32)> {
        let c = l.card;
        let world = [c.origin[0] + lx * c.ex[0] + ly * c.ey[0], c.origin[1] + lx * c.ex[1] + ly * c.ey[1], c.origin[2] + lx * c.ex[2] + ly * c.ey[2]];
        let depth = world[2] - e[2];
        if depth <= 1e-3 {
            return None;
        }
        let k = -e[2] / depth;
        Some((e[0] + (world[0] - e[0]) * k, e[1] + (world[1] - e[1]) * k))
    };
    // the same corners all through: the ones the frame's own time has
    let clips: Vec<[f32; 4]> = build(t.p).iter().map(|l| l.clip).collect();
    peak_travel(|k| {
        let layers = build((t.p + (k - 0.5) * sh).clamp(0.0, 1.0));
        if layers.len() != clips.len() {
            return None;
        }
        let corners = layers.iter().zip(&clips).flat_map(|(l, c)| [(c[0], c[1]), (c[2], c[1]), (c[0], c[3]), (c[2], c[3])].map(|(x, y)| on_screen(l, x, y)));
        corners.collect()
    })
}

/// Render a card scene as the mean of `n` samples spread over `sh` of the transition.
fn scene_sampled<'a>(t: &Tx<'a>, focal: f32, blur: (f32, usize), build: impl Fn(f32) -> Vec<Layer<'a>> + Sync) -> Image {
    let (sh, n) = blur;
    let qs: Vec<f32> = if n <= 1 || sh <= 0.0 { vec![t.p] } else { (0..n).map(|i| (t.p + (i as f32 / (n - 1) as f32 - 0.5) * sh).clamp(0.0, 1.0)).collect() };
    let scenes: Vec<Vec<Layer>> = qs.iter().map(|&q| build(q)).collect();
    let e = eye(t.wf, t.hf, focal);
    let inv = 1.0 / scenes.len() as f32;
    paint(t.w, t.h, |x, y| {
        let mut acc = [0.0; 4];
        for s in &scenes {
            let c = composite(s, e, x, y);
            for k in 0..4 {
                acc[k] += c[k];
            }
        }
        scale4(acc, inv)
    })
}

/// How Block Motion cuts the frame into lanes of blocks that leave along the direction, one after the other.
struct Blocks {
    /// Whether the blocks go along x.
    horiz: bool,
    /// The way they go along it, 1 or −1.
    sgn: f32,
    lanes: usize,
    /// Blocks in a lane.
    cells: usize,
    /// The frame's extent along the direction, and across it.
    len_al: f32,
    len_ac: f32,
}

fn blocks(t: &Tx) -> Blocks {
    let (dx, dy) = t.dir();
    let horiz = dx != 0.0;
    let cols = t.num("blocks").round().clamp(2.0, 32.0);
    let rows = (cols * t.hf / t.wf).round().clamp(1.0, 32.0);
    let (lanes, cells) = if horiz { (rows, cols) } else { (cols, rows) };
    let (len_al, len_ac) = if horiz { (t.wf, t.hf) } else { (t.hf, t.wf) };
    Blocks { horiz, sgn: if horiz { dx } else { dy }, lanes: lanes as usize, cells: cells as usize, len_al, len_ac }
}

impl Blocks {
    /// How far block `ci` of `lane` is along its way across the frame at progress `q`, 0 to 1. The leading blocks
    /// (towards the exit side) leave first.
    fn eased(&self, ci: usize, lane: usize, q: f32) -> f32 {
        let order = if self.sgn > 0.0 { (self.cells as i32 - 1 - ci as i32) as f32 } else { ci as f32 } / self.cells as f32;
        let delay = 0.6 * (0.6 * order + 0.4 * hash(ci as i32, lane as i32, 17));
        ease_in_out(((q - delay) / (1.0 - 0.6)).clamp(0.0, 1.0))
    }
}

/// Block Motion's blur: with a real shutter the fastest block sets the samples. Without one a few, as before.
pub(super) fn block_motion_blur(t: &Tx) -> (f32, usize) {
    if t.frames.is_none() {
        let (sh, n) = shutter(t, 0.08);
        return (sh, n.min(4));
    }
    let g = blocks(t);
    shutter_along(t, 0.08, |q| {
        let mut at = Vec::with_capacity(g.lanes * g.cells);
        for lane in 0..g.lanes {
            at.extend((0..g.cells).map(|ci| (g.len_al * g.eased(ci, lane, q), 0.0)));
        }
        at
    })
}

/// Where Motion Camera has its pictures at progress `q`: the zoom and the turn, in radians, of A and of B. A pushes
/// in and turns; B arrives from the same push, settling to rest.
fn motion_camera_at(zoom: f32, rot: f32, q: f32) -> [(f32, f32); 2] {
    [(1.0 + zoom * ease_in(q.min(0.7) / 0.7), rot * ease_in(q)), (1.0 + zoom * (1.0 - ease_out(((q - 0.3) / 0.7).clamp(0.0, 1.0))), -rot * (1.0 - ease_out(q)))]
}

/// Motion Camera's blur with a real shutter: the samples of the way the corners of its two pictures go. Without one
/// it is a zoom blur of each picture, not a shutter.
pub(super) fn motion_camera_blur(t: &Tx) -> (f32, usize) {
    if t.frames.is_none() {
        return (0.0, 1);
    }
    let (zoom, rot) = (t.frac("zoom"), t.num("rotation").to_radians());
    let (cx, cy) = (t.wf / 2.0, t.hf / 2.0);
    shutter_along(t, 0.0, |q| {
        let corners = |(z, r): (f32, f32)| {
            let (s, c) = r.sin_cos();
            [(-cx, -cy), (cx, -cy), (-cx, cy), (cx, cy)].map(|(x, y)| (z * (x * c - y * s), z * (x * s + y * c)))
        };
        motion_camera_at(zoom, rot, q).into_iter().flat_map(corners).collect()
    })
}

/// Film Roll's blur: the strip moves one picture and one gap along the direction.
pub(super) fn film_roll_blur(t: &Tx) -> (f32, usize) {
    let step = t.travel() + t.px("gap");
    shutter_along(t, 0.1, |q| vec![(step * ease_in_out(q), 0.0)])
}

/// How Slice cuts the frame: the band count, the direction the bands slide along (`ax`, `ay`),
/// the axis across them (`px_`, `py_`) with the frame's extent on it (`lo`, `span`), and how far a
/// band slides.
struct Slices {
    n: f32,
    ax: f32,
    ay: f32,
    px_: f32,
    py_: f32,
    lo: f32,
    span: f32,
    dist: f32,
}

fn slices(t: &Tx) -> Slices {
    let (w, h) = (t.wf, t.hf);
    let n = t.num("slices").round().clamp(1.0, 64.0);
    let ang = t.num("angle").to_radians();
    let (ax, ay) = (ang.cos(), ang.sin()); // slice direction (they slide along this)
    let (px_, py_) = (-ay, ax); // across
    let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)];
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for (cx, cy) in corners {
        let v = cx * px_ + cy * py_;
        lo = lo.min(v);
        hi = hi.max(v);
    }
    let span = (hi - lo).max(1.0);
    let dist = w.abs() * ax.abs() + h * ay.abs() + span * 0.2;
    Slices { n, ax, ay, px_, py_, lo, span, dist }
}

/// How far band `i` of `n` has slid at progress `q`: neighbours leave to opposite sides, one after
/// the other.
fn slice_slide(n: f32, dist: f32, i: f32, q: f32) -> f32 {
    let sign = if (i as i32) % 2 == 0 { 1.0 } else { -1.0 };
    let qi = ((q - 0.3 * i / n.max(1.0)) / 0.7).clamp(0.0, 1.0);
    sign * dist * ease_in(qi)
}

/// Slice's blur: the fastest band sets the samples.
pub(super) fn slice_blur(t: &Tx) -> (f32, usize) {
    let s = slices(t);
    shutter_along(t, 0.08, |q| (0..s.n as usize).map(|i| (slice_slide(s.n, s.dist, i as f32, q), 0.0)).collect())
}

fn center3(t: &Tx) -> V3 {
    [t.wf / 2.0, t.hf / 2.0, 0.0]
}

/// "Back-out" easing with overshoot `s` (0 = plain ease-out).
fn back_out(x: f32, s: f32) -> f32 {
    let x = x.clamp(0.0, 1.0) - 1.0;
    1.0 + (s + 1.0) * x * x * x + s * x * x
}

/// Damped spring from 0 to exactly 1.
fn spring(x: f32, bounce: f32) -> f32 {
    let w = (2.0 + 4.0 * bounce) * PI;
    let k = 4.0 + 6.0 * (1.0 - bounce);
    let f = |u: f32| 1.0 - (-k * u).exp() * (w * u).cos();
    // a slower start (u = x^1.6) so the move reads before the bounce
    let x = x.clamp(0.0, 1.0).powf(1.6);
    f(x) + x * (1.0 - f(1.0))
}

/// Move alternating copies of A and B along the requested axis. The bow is
/// evaluated in screen space so both sides of the moving join bend together.
fn rolling(t: &Tx) -> Image {
    let (sin, cos) = t.num("angle").to_radians().sin_cos();
    let sign = if t.flag("reverse_direction") { -1.0 } else { 1.0 };
    let (dx, dy) = (sign * sin, -sign * cos);
    let (w, h) = (t.wf, t.hf);
    let span = (w * dx.abs() + h * dy.abs()).max(1.0);
    let passes = 2.0 * t.num("rolls").round().clamp(1.0, 3.0) - 1.0;
    let amplitude = t.num("amplitude").clamp(-200.0, 200.0) / 200.0;
    let edge = t.choice("edge_behavior");
    let strength = bell(t.p);
    // A small lead per pass carries the join farther by the cut for each
    // additional roll. The lead falls away towards the two clean endpoints.
    let travel = smoothstep(0.0, 1.0, t.p) + 0.05 * (PI * t.p).sin().powi(2);
    let phase = passes * travel;
    let curvature = amplitude * strength;
    // Bend along the roll as well as across it. In normalized coordinates
    // s + k*s*(1-s²) fixes both ends and stays monotone for -1 <= k <= 1/2.
    let stretch = curvature / (1.0 + curvature.max(0.0));
    let strip = paint(t.w, t.h, |x, y| {
        let (x, y) = (x - w * 0.5, y - h * 0.5);
        let along = x * dx + y * dy;
        let across = y * dx - x * dy;
        let profile = 1.0 - (2.0 * along / span).powi(2);
        let bend = curvature * profile;
        // Use the same coordinate to select the shot and sample its image.
        let along = along * (1.0 + stretch * profile);
        let tile = (phase + 0.5 - along / span).floor();
        let src = if tile as i32 % 2 == 0 { t.a } else { t.b };
        let u = along - (phase - tile) * span;
        let v = if bend >= 0.0 { across * (1.0 + bend) } else { across / (1.0 - bend) };
        let sx = w * 0.5 + dx * u - dy * v;
        let sy = h * 0.5 + dy * u + dx * v;
        match edge {
            0 => src.sample_bilinear_clamped(sx.rem_euclid(w), sy.rem_euclid(h)),
            1 => {
                let reflect = |p: f32, size: f32| size - (p.rem_euclid(2.0 * size) - size).abs();
                src.sample_bilinear_clamped(reflect(sx, w), reflect(sy, h))
            }
            _ => src.sample_bilinear(sx, sy),
        }
    });
    // At full speed, sparse shutter samples produce several distinct copies
    // of thin edges. Integrate along the travel direction like Whip.
    let length = t.frac("motion_blur").clamp(0.0, 1.0) * span * passes * strength * 0.02;
    if t.flag("blur_enabled") && length >= 0.75 {
        // Cover both endpoints with no more than one pixel between samples.
        let samples = (2.0 * length).ceil() as usize + 1;
        line_frame(&strip, dx * length, dy * length, samples, |x, y| (x, y))
    } else {
        strip
    }
}

pub(super) fn apply(id: &str, t: &Tx) -> Option<Image> {
    let c = center3(t);
    let (w, h) = (t.wf, t.hf);
    let (dx, dy) = t.dir();
    let horiz = dx != 0.0;
    let travel = t.travel();
    let far = focal_for(w, h, 0.0);
    Some(match id {
        // ---------------- Slide ----------------
        "push" => {
            let img = scene_sampled(t, far, push_shutter(t.e, t.p, t.frames, w, h), |q| {
                let e = ease_in_out(q);
                vec![
                    Layer::new(Card::flat().translate([dx * travel * e, dy * travel * e, 0.0]), t.a),
                    Layer::new(Card::flat().translate([dx * travel * (e - 1.0), dy * travel * (e - 1.0), 0.0]), t.b),
                ]
            });
            // the whole frame moves as one, so the gap between two samples is the same everywhere
            match push_gap(t.e, t.p, t.frames, w, h) {
                Some(gap) => smear(&img, |_, _| (dx * gap, dy * gap)),
                None => img,
            }
        }
        "slide" => scene(t, far, shutter(t, 0.12), |q| {
            let e = ease_in_out(q);
            vec![Layer::new(Card::flat(), t.a), Layer::new(Card::flat().translate([dx * travel * (e - 1.0), dy * travel * (e - 1.0), 0.0]), t.b)]
        }),
        "split" => {
            let vertical_cut = t.choice("orientation") == 0;
            scene(t, far, shutter(t, 0.12), move |q| {
                let e = ease_in_out(q);
                let (half_l, half_r) =
                    if vertical_cut { ([0.0, 0.0, w / 2.0, h], [w / 2.0, 0.0, w, h]) } else { ([0.0, 0.0, w, h / 2.0], [0.0, h / 2.0, w, h]) };
                let (ox, oy) = if vertical_cut { (w / 2.0 * e, 0.0) } else { (0.0, h / 2.0 * e) };
                vec![
                    Layer::new(Card::flat(), t.b),
                    Layer::new(Card::flat().translate([-ox, -oy, -0.01]), t.a).clipped(half_l),
                    Layer::new(Card::flat().translate([ox, oy, -0.01]), t.a).clipped(half_r),
                ]
            })
        }
        "whip" => {
            let e = {
                let p = t.p;
                // fast in the middle: a steep sigmoid normalised to 0..1
                let s = |u: f32| 1.0 / (1.0 + (-(u - 0.5) * 14.0).exp());
                (s(p) - s(0.0)) / (s(1.0) - s(0.0))
            };
            let pushed = scene(t, far, (0.0, 1), |_| {
                vec![
                    Layer::new(Card::flat().translate([dx * travel * e, dy * travel * e, 0.0]), t.a),
                    Layer::new(Card::flat().translate([dx * travel * (e - 1.0), dy * travel * (e - 1.0), 0.0]), t.b),
                ]
            });
            let len = t.frac("blur") * bell(t.p) * travel * 0.18;
            if len < 0.75 {
                pushed
            } else {
                let n = super::taps(len * 2.0);
                line_frame(&pushed, dx * len, dy * len, n, |x, y| (x, y))
            }
        }
        "roll" => {
            // A and B ride a big wheel whose hub sits below (or beside) the frame.
            let r = if horiz { h * 2.0 } else { w * 2.0 };
            let hub: V3 = if horiz { [w / 2.0, h / 2.0 + r, 0.0] } else { [w / 2.0 - r, h / 2.0, 0.0] };
            let gap = (if horiz { w } else { h }) * 1.15 / r;
            let sign = if horiz { dx.signum() } else { dy.signum() };
            scene(t, far, shutter(t, 0.1), move |q| {
                let a = ease_in_out(q) * gap * sign;
                vec![Layer::new(Card::flat().rot_z(hub, a), t.a), Layer::new(Card::flat().rot_z(hub, a - gap * sign), t.b)]
            })
        }
        "roll_3d" if filmcraft_project::vtransition::repeated_roll(t.e) => rolling(t),
        "roll_3d" => {
            // a cube: A on the front face, B on the face that turns to the front
            let side = if horiz { w } else { h };
            let cc: V3 = [w / 2.0, h / 2.0, side / 2.0];
            let focal = focal_for(w, h, t.frac("perspective"));
            let sign = if horiz { dx.signum() } else { -dy.signum() };
            scene(t, focal, (0.0, 1), move |q| {
                let a = ease_in_out(q) * FRAC_PI_2 * sign;
                let back = side * 0.45 * bell(q);
                let rot = |k: Card, ang: f32| if horiz { k.rot_y(cc, ang) } else { k.rot_x(cc, ang) };
                vec![
                    Layer::new(rot(Card::flat(), a).translate([0.0, 0.0, back]), t.a).shaded(),
                    Layer::new(rot(rot(Card::flat(), -FRAC_PI_2 * sign), a).translate([0.0, 0.0, back]), t.b).shaded(),
                ]
            })
        }
        "film_roll" => {
            let gap = t.px("gap");
            let gcol = t.color("gap_color");
            let step = travel + gap;
            let (sh, n) = film_roll_blur(t);
            let inside = move |u: f32, v: f32| u >= 0.0 && v >= 0.0 && u < w && v < h;
            paint(t.w, t.h, |x, y| {
                temporal(x, y, t.p, sh, n, &|x, y, q| {
                    let off = step * ease_in_out(q);
                    let (ax, ay) = (x - dx * off, y - dy * off);
                    if inside(ax, ay) {
                        return t.sac(ax, ay);
                    }
                    let (bx, by) = (ax + dx * step, ay + dy * step);
                    if inside(bx, by) {
                        return t.sbc(bx, by);
                    }
                    // the gap between the frames, with sprocket holes along both edges
                    let across = if horiz { y } else { x };
                    let across_len = if horiz { h } else { w };
                    let along = if horiz { ax } else { ay };
                    let edge_band = (across / across_len < 0.12) || (across / across_len > 0.88);
                    let pitch = across_len / 14.0;
                    let f = (across / pitch).fract();
                    let g = ((along.rem_euclid(step) - travel) / gap.max(1.0)).clamp(0.0, 1.0);
                    let hole = !edge_band && (0.25..0.75).contains(&f) && (0.3..0.7).contains(&g);
                    if hole { [0.5, 0.5, 0.5, 1.0] } else { gcol }
                })
            })
        }
        "stretch" => {
            let e = ease_in_out(t.p);
            // B grows from the entry side while A squeezes towards the exit side
            let (len, axis_x) = if horiz { (w, true) } else { (h, false) };
            let fwd = if horiz { dx > 0.0 } else { dy > 0.0 };
            let split = if fwd { len * e } else { len * (1.0 - e) };
            paint(t.w, t.h, |x, y| {
                let s = if axis_x { x } else { y };
                let (in_b, local) = if fwd {
                    if s < split { (true, s / split.max(1e-3) * len) } else { (false, (s - split) / (len - split).max(1e-3) * len) }
                } else if s >= split {
                    (true, (s - split) / (len - split).max(1e-3) * len)
                } else {
                    (false, s / split.max(1e-3) * len)
                };
                let (sx, sy) = if axis_x { (local, y) } else { (x, local) };
                if in_b { t.sbc(sx, sy) } else { t.sac(sx, sy) }
            })
        }
        // ---------------- Animation ----------------
        "block_motion" => {
            let g = blocks(t);
            let (sh, n) = block_motion_blur(t);
            let times = sample_times(t.p, sh, n);
            // where every block is at every sample, worked out once and not at each pixel
            let mut eased = Vec::with_capacity(times.len() * g.lanes * g.cells);
            for &q in &times {
                for lane in 0..g.lanes {
                    eased.extend((0..g.cells).map(|ci| g.eased(ci, lane, q)));
                }
            }
            let cell_len = g.len_al / g.cells as f32;
            let place = |x: f32, y: f32| {
                let (along, across) = if g.horiz { (x, y) } else { (y, x) };
                (along, (across / g.len_ac * g.lanes as f32).floor().clamp(0.0, g.lanes as f32 - 1.0) as usize)
            };
            // where the blocks of a lane are at a sample
            let of_lane = |sample: usize, lane: usize| &eased[(sample * g.lanes + lane) * g.cells..][..g.cells];
            // the block of A (0) or B (1) that lies at a point at a sample, and the way it is moved then
            let lying = |picture: usize, sample: usize, x: f32, y: f32| {
                let (along, lane) = place(x, y);
                of_lane(sample, lane).iter().enumerate().find_map(|(ci, &e)| {
                    let off = g.sgn * g.len_al * (e - picture as f32);
                    let (lo, hi) = (ci as f32 * cell_len, (ci + 1) as f32 * cell_len);
                    let from = along - off;
                    (from >= lo && from < hi).then_some((ci, from))
                })
            };
            // what a picture shows there: nothing where none of its blocks lies
            let shown = |picture: usize, sample: usize, x: f32, y: f32| {
                let Some((_, from)) = lying(picture, sample, x, y) else { return [0.0; 4] };
                let (sx, sy) = if g.horiz { (from, y) } else { (x, from) };
                if picture == 0 { t.sac(sx, sy) } else { t.sbc(sx, sy) }
            };
            let at = |sample: usize, x: f32, y: f32| over(shown(1, sample, x, y), shown(0, sample, x, y));
            if times.len() >= MAX_BLUR_SAMPLES {
                // Each picture is spread by how its own blocks move, then A goes over B: a block at rest stays sharp, and
                // B is seen wherever A does not cover it (a clip with no picture before it, a small or see-through one).
                let spread = |picture: usize, few: RangeInclusive<usize>| {
                    spread_few(
                        (t.w, t.h),
                        few,
                        |sample, x, y| shown(picture, sample, x, y),
                        |first, last, x, y| {
                            // the fastest block that lies here in that time: at its edge the one it uncovers can be at rest
                            let (_, lane) = place(x, y);
                            let (from, to) = (of_lane(first, lane), of_lane(last, lane));
                            let ways = (first..=last).filter_map(|i| lying(picture, i, x, y)).map(|(ci, _)| (to[ci] - from[ci]).abs());
                            let most = g.len_al * ways.fold(0.0, f32::max);
                            if g.horiz { (most, 0.0) } else { (0.0, most) }
                        },
                    )
                };
                return Some(mean_of_few((t.w, t.h), times.len(), |few| {
                    let (mut out, a) = (spread(1, few.clone()), spread(0, few));
                    out.px.par_chunks_exact_mut(4).zip(a.px.par_chunks_exact(4)).for_each(|(b, a)| {
                        b.copy_from_slice(&over([b[0], b[1], b[2], b[3]], [a[0], a[1], a[2], a[3]]));
                    });
                    out
                }));
            }
            paint(t.w, t.h, |x, y| {
                if times.len() == 1 {
                    return at(0, x, y);
                }
                let mut acc = [0.0; 4];
                for sample in 0..times.len() {
                    let c = at(sample, x, y);
                    for k in 0..4 {
                        acc[k] += c[k];
                    }
                }
                scale4(acc, 1.0 / times.len() as f32)
            })
        }
        "flip_motion" | "spin_3d" => {
            let focal = focal_for(w, h, t.frac("perspective"));
            let flip = id == "flip_motion";
            let sign = if horiz { dx.signum() } else { -dy.signum() };
            let blur = if flip { shutter(t, 0.06) } else { (0.0, 1) };
            scene(t, focal, blur, move |q| {
                let (e, back) = if flip {
                    // ease in, then settle with a small overshoot
                    (if q < 0.5 { ease_in(q * 2.0) * 0.5 } else { 0.5 + back_out(q * 2.0 - 1.0, 1.2) * 0.5 }, 0.25 * bell(q))
                } else {
                    (ease_in_out(q), 0.8 * bell(q))
                };
                let a = e * PI * sign;
                let card = if horiz { Card::flat().rot_y(c, a) } else { Card::flat().rot_x(c, a) };
                let card = card.translate([0.0, 0.0, back * w.max(h)]);
                vec![Layer::new(card, t.a).with_back(t.b, !horiz).shaded()]
            })
        }
        "spinback_3d" => {
            let depth = t.frac("depth");
            let focal = focal_for(w, h, 0.6);
            let sign = if horiz { dx.signum() } else { -dy.signum() };
            scene(t, focal, (0.0, 1), move |q| {
                let z = depth * w.max(h) * 1.5 * bell(q);
                if q < 0.5 {
                    let a = ease_in(q * 2.0) * FRAC_PI_2 * sign;
                    let k = if horiz { Card::flat().rot_x(c, a) } else { Card::flat().rot_y(c, a) };
                    vec![Layer::new(k.translate([0.0, 0.0, z]), t.a).shaded()]
                } else {
                    let a = -(1.0 - ease_out((q - 0.5) * 2.0)) * FRAC_PI_2 * sign;
                    let k = if horiz { Card::flat().rot_x(c, a) } else { Card::flat().rot_y(c, a) };
                    vec![Layer::new(k.translate([0.0, 0.0, z]), t.b).shaded()]
                }
            })
        }
        "fold_motion" => {
            // The entry half folds over onto the exit half (showing its back), then the folded
            // stack swings towards the viewer about the exit edge, revealing B.
            let focal = focal_for(w, h, t.frac("perspective"));
            let sg = if dx > 0.0 || dy > 0.0 { 1.0 } else { -1.0 };
            let (entry, mid_axis, exit_axis): ([f32; 4], V3, V3) = match (horiz, sg > 0.0) {
                (true, true) => ([0.0, 0.0, w / 2.0, h], [w / 2.0, 0.0, 0.0], [w, 0.0, 0.0]),
                (true, false) => ([w / 2.0, 0.0, w, h], [w / 2.0, 0.0, 0.0], [0.0, 0.0, 0.0]),
                (false, true) => ([0.0, 0.0, w, h / 2.0], [0.0, h / 2.0, 0.0], [0.0, h, 0.0]),
                (false, false) => ([0.0, h / 2.0, w, h], [0.0, h / 2.0, 0.0], [0.0, 0.0, 0.0]),
            };
            let exit = match (horiz, sg > 0.0) {
                (true, true) => [w / 2.0, 0.0, w, h],
                (true, false) => [0.0, 0.0, w / 2.0, h],
                (false, true) => [0.0, h / 2.0, w, h],
                (false, false) => [0.0, 0.0, w, h / 2.0],
            };
            scene(t, focal, (0.0, 1), move |q| {
                let phi = PI * ease_in_out((q * 2.0).min(1.0)) * sg;
                let psi = FRAC_PI_2 * ease_in(((q - 0.5) * 2.0).clamp(0.0, 1.0)) * sg;
                let rot = |k: Card, axis: V3, a: f32| if horiz { k.rot_y(axis, a) } else { k.rot_x(axis, -a) };
                let flap = rot(rot(Card::flat().translate([0.0, 0.0, -0.5]), mid_axis, phi), exit_axis, psi);
                let base = rot(Card::flat(), exit_axis, psi);
                vec![
                    Layer::new(Card::flat().translate([0.0, 0.0, 1.0]), t.b),
                    Layer::new(base, t.a).clipped(exit).shaded(),
                    Layer::new(flap, t.a).with_back(t.a, !horiz).clipped(entry).shaded(),
                ]
            })
        }
        "pop_motion" => {
            let s = t.frac("overshoot") * 4.0;
            scene(t, far, shutter(t, 0.05), move |q| {
                let sa = 1.0 - 0.3 * ease_in((q / 0.6).min(1.0));
                let qb = ((q - 0.15) / 0.85).clamp(0.0, 1.0);
                let sb = back_out(qb, s).max(0.0);
                let mut la = Layer::new(Card::flat().scale_about(c, sa), t.a);
                la.opacity = 1.0 - smoothstep(0.35, 0.8, q);
                let mut lb = Layer::new(Card::flat().scale_about(c, sb.max(1e-3)).translate([0.0, 0.0, -0.01]), t.b);
                lb.opacity = smoothstep(0.1, 0.3, q);
                vec![la, lb]
            })
        }
        "pull_motion" => scene(t, far, shutter(t, 0.1), move |q| {
            let e = ease_in_out(q);
            let s = 1.0 - 0.25 * bell(q);
            vec![
                Layer::new(Card::flat().scale_about(c, s).translate([dx * travel * e, dy * travel * e, 0.0]), t.a),
                Layer::new(Card::flat().scale_about(c, s).translate([dx * travel * (e - 1.0), dy * travel * (e - 1.0), 0.0]), t.b),
            ]
        }),
        "spin_motion" => {
            let turn = t.num("rotation").to_radians() * if t.choice("spin") == 1 { -1.0 } else { 1.0 };
            scene(t, far, shutter(t, 0.06), move |q| {
                if q < 0.5 {
                    let k = ease_in(q * 2.0);
                    vec![Layer::new(Card::flat().rot_z(c, turn * 0.5 * k).scale_about(c, (1.0 - k).max(1e-3)), t.a)]
                } else {
                    let k = ease_out((q - 0.5) * 2.0);
                    vec![Layer::new(Card::flat().rot_z(c, -turn * 0.5 * (1.0 - k)).scale_about(c, k.max(1e-3)), t.b)]
                }
            })
        }
        "spring_motion" => {
            let bounce = t.frac("bounce");
            scene(t, far, shutter(t, 0.08), move |q| {
                let e = spring(q, bounce);
                vec![
                    Layer::new(Card::flat().translate([dx * travel * e, dy * travel * e, 0.0]), t.a),
                    Layer::new(Card::flat().translate([dx * travel * (e - 1.0), dy * travel * (e - 1.0), 0.0]), t.b),
                ]
            })
        }
        "travel_motion" => {
            let zoom = t.frac("zoom");
            let step = travel * 1.08;
            scene(t, far, shutter(t, 0.08), move |q| {
                let s = 1.0 - zoom * bell(q);
                let pan = step * ease_in_out(q);
                vec![
                    Layer::new(Card::flat().translate([dx * pan, dy * pan, 0.0]).scale_about(c, s), t.a),
                    Layer::new(Card::flat().translate([dx * (pan - step), dy * (pan - step), 0.0]).scale_about(c, s), t.b),
                ]
            })
        }
        // ---------------- Transformers ----------------
        "frame" => {
            let fw = t.px("frame_width");
            let fc = t.color("frame_color");
            let smin = t.frac("scale").clamp(0.05, 1.0);
            let p = t.p;
            // phase: shrink into a frame, travel across, grow out of the frame
            let shrink = smoothstep(0.0, 0.3, p) * (1.0 - smoothstep(0.7, 1.0, p));
            let s = 1.0 - (1.0 - smin) * shrink;
            let move_t = ease_in_out(((p - 0.25) / 0.5).clamp(0.0, 1.0));
            let border = fw * shrink;
            // just far enough that the off-stage frame (and its border) is fully out of view
            let step = travel * 0.5 * (1.0 + s) + border * 2.0 + 2.0;
            let layers = [(t.a, move_t * step), (t.b, (move_t - 1.0) * step)];
            paint(t.w, t.h, |x, y| {
                let mut out = [0.0; 4];
                for (img, off) in layers {
                    // inverse of: scale about centre, then translate along the direction
                    let (ux, uy) = (x - dx * off, y - dy * off);
                    let lx = (ux - w / 2.0) / s + w / 2.0;
                    let ly = (uy - h / 2.0) / s + h / 2.0;
                    let bpx = border / s;
                    let inside = lx >= 0.0 && lx < w && ly >= 0.0 && ly < h;
                    let in_frame = lx >= -bpx && lx < w + bpx && ly >= -bpx && ly < h + bpx;
                    let c = if inside {
                        img.sample_bilinear_clamped(lx, ly)
                    } else if in_frame && bpx > 0.0 {
                        fc
                    } else {
                        continue;
                    };
                    out = over(out, c);
                }
                out
            })
        }
        "louver" => {
            let n = t.num("slats").round().clamp(1.0, 64.0);
            let horizontal_slats = t.choice("orientation") == 0;
            let p = t.p;
            paint(t.w, t.h, |x, y| {
                let (pos, len) = if horizontal_slats { (y, h) } else { (x, w) };
                let sl = len / n;
                let i = (pos / sl).floor().clamp(0.0, n - 1.0);
                let mid = (i + 0.5) * sl;
                let stagger = 0.4 * i / n.max(1.0);
                let q = ((p - stagger) / 0.6).clamp(0.0, 1.0);
                let th = ease_in_out(q) * PI;
                let co = th.cos();
                if co.abs() < 1e-3 {
                    return [0.0, 0.0, 0.0, 1.0];
                }
                let d = pos - mid;
                let local = d / co; // A (front) for cos > 0, B (back, re-flipped) for cos < 0
                if local.abs() > sl / 2.0 {
                    return [0.0, 0.0, 0.0, 1.0];
                }
                let src = mid + if co > 0.0 { local } else { -local };
                let (sx, sy) = if horizontal_slats { (x, src) } else { (src, y) };
                let c = if co > 0.0 { t.sac(sx, sy) } else { t.sbc(sx, sy) };
                let light = 0.5 + 0.5 * co.abs();
                [c[0] * light, c[1] * light, c[2] * light, c[3]]
            })
        }
        "mirror_transition" => {
            let (lo, hi) = (0.0f32, travel);
            let refl = travel * 0.3;
            let e = lo - refl + ease_in_out(t.p) * (hi - lo + 2.0 * refl);
            let neg = dx + dy < 0.0;
            paint(t.w, t.h, |x, y| {
                // along-axis coordinate measured from the entry side
                let s = if horiz {
                    if neg { w - x } else { x }
                } else if neg {
                    h - y
                } else {
                    y
                };
                if s < e {
                    return t.pb(x, y);
                }
                let a = t.pa(x, y);
                let d = s - e;
                if d < refl {
                    let m = e - d; // mirror of s about the moving line
                    let (sx, sy) = if horiz { (if neg { w - m } else { m }, y) } else { (x, if neg { h - m } else { m }) };
                    let r = t.sbc(sx, sy);
                    return mix(a, r, 0.75 * (1.0 - d / refl));
                }
                a
            })
        }
        "page_peel" => page_peel(t),
        "slice" => {
            let Slices { n, ax, ay, px_, py_, lo, span, dist } = slices(t);
            let (sh, ns) = slice_blur(t);
            paint(t.w, t.h, |x, y| {
                temporal(x, y, t.p, sh, ns, &|x, y, q| {
                    let i = (((x * px_ + y * py_) - lo) / span * n).floor().clamp(0.0, n - 1.0);
                    let off = slice_slide(n, dist, i, q);
                    let (sx, sy) = (x - ax * off, y - ay * off);
                    let zb = 1.0 + 0.05 * (1.0 - q);
                    let b = t.sbc((x - w / 2.0) / zb + w / 2.0, (y - h / 2.0) / zb + h / 2.0);
                    if sx >= 0.0 && sx < w && sy >= 0.0 && sy < h {
                        // keep the slice's own band only (slices do not bleed into each other)
                        let j = (((sx * px_ + sy * py_) - lo) / span * n).floor().clamp(0.0, n - 1.0);
                        if j == i {
                            return over(b, t.sac(sx, sy));
                        }
                    }
                    b
                })
            })
        }
        "wave" => {
            let amp = t.px("amplitude");
            let lambda = t.px("wavelength").max(4.0);
            let neg = dx + dy < 0.0;
            let len = travel;
            let band = len * 0.25;
            let e = -band + t.p * (len + 2.0 * band);
            let env = bell(t.p);
            paint(t.w, t.h, |x, y| {
                let s = if horiz {
                    if neg { w - x } else { x }
                } else if neg {
                    h - y
                } else {
                    y
                };
                let across = if horiz { y } else { x };
                let near = (-((s - e) / band).powi(2)).exp();
                let disp = amp * env * near * (2.0 * PI * (across / lambda) - t.p * 6.0).sin();
                let (sx, sy) = if horiz { (x + disp, y + disp * 0.3) } else { (x + disp * 0.3, y + disp) };
                let k = 1.0 - smoothstep(-band * 0.3, band * 0.3, s - e);
                mix(t.sac(sx, sy), t.sbc(sx, sy), k)
            })
        }
        // ---------------- Smart Tools (camera-style) ----------------
        "motion_camera" => {
            let zoom = t.frac("zoom");
            let rot = t.num("rotation").to_radians();
            let mb = t.frac("motion_blur");
            let p = t.p;
            // Position divides the time outside the dissolve between A and B. A full
            // dissolve spans the shot, and older edits keep the original 30–70% mix.
            let duration = t.frac("dissolve_duration").clamp(0.0, 1.0);
            let position = t.frac("dissolve_position").clamp(0.0, 1.0);
            let rest = 1.0 - duration;
            let start = rest * position;
            let end = if duration == 0.0 { start } else { 1.0 - rest * (1.0 - position) };
            // how far B has replaced A at time `q`. Without a dissolve the shots change in a cut: the shutter stays on
            // the frame's own side of it
            let dissolve = |q: f32| smoothstep(start, end, if duration == 0.0 { p } else { q });
            // the picture `img` pushed in by `z` and turned by the angle of sine `s` and cosine `co`, at (x, y)
            let pushed = |img: &Image, (z, s, co): (f32, f32, f32), x: f32, y: f32| {
                let (ux, uy) = ((x - w / 2.0) / z, (y - h / 2.0) / z);
                img.sample_bilinear_clamped(ux * co - uy * s + w / 2.0, ux * s + uy * co + h / 2.0)
            };
            let turned = |(z, r): (f32, f32)| {
                let (s, co) = (-r).sin_cos();
                (z, s, co)
            };
            let (sh, n) = motion_camera_blur(t);
            if n > 1 {
                // a real shutter: the push and the turn as they are at each sample, and no blur of its own
                let cameras: Vec<_> = sample_times(p, sh, n).into_iter().map(|q| (motion_camera_at(zoom, rot, q).map(turned), dissolve(q))).collect();
                // `cameras`, not `n`: a shutter too short to sample holds one
                if cameras.len() >= MAX_BLUR_SAMPLES {
                    // each picture on its own, as they go different ways, and weighed as they mix
                    let one = |img: &Image, which: usize| {
                        let sample = |i: usize, x: f32, y: f32| {
                            let (at, k) = cameras[i];
                            let weight = if which == 0 { 1.0 - k } else { k };
                            if weight > 0.0 { scale4(pushed(img, at[which], x, y), weight) } else { [0.0; 4] }
                        };
                        spread_samples((t.w, t.h), cameras.len(), sample, |first, last, x, y| {
                            // the point of the picture that lies here in the middle, and where it is at the first and the last
                            let (z, s, co) = cameras[(first + last) / 2].0[which];
                            let (ux, uy) = ((x - w / 2.0) / z, (y - h / 2.0) / z);
                            let (px, py) = (ux * co - uy * s, ux * s + uy * co);
                            let [from, to] = [first, last].map(|i| {
                                let (z, s, co) = cameras[i].0[which];
                                (z * (px * co + py * s), z * (py * co - px * s))
                            });
                            (to.0 - from.0, to.1 - from.1)
                        })
                    };
                    let (mut out, b) = (one(t.a, 0), one(t.b, 1));
                    out.px.iter_mut().zip(&b.px).for_each(|(a, b)| *a += *b);
                    return Some(out);
                }
                paint(t.w, t.h, |x, y| {
                    let mut acc = [0.0; 4];
                    for &([a, b], k) in &cameras {
                        let a = if k < 1.0 { pushed(t.a, a, x, y) } else { [0.0; 4] };
                        let b = if k > 0.0 { pushed(t.b, b, x, y) } else { [0.0; 4] };
                        let c = mix(a, b, k);
                        for i in 0..4 {
                            acc[i] += c[i];
                        }
                    }
                    scale4(acc, 1.0 / cameras.len() as f32)
                })
            } else {
                let k = dissolve(p);
                let [(za, ra), (zb, rb)] = motion_camera_at(zoom, rot, p);
                // without the transition's length, a zoom blur of each picture that is a share of the transition
                let blur = if t.frames.is_some() { 0.0 } else { mb * bell(p) * 0.35 };
                let n = super::taps(blur * w * 0.3);
                let sample = |img: &Image, z: f32, r: f32| {
                    let (s, co) = (-r).sin_cos();
                    zoom_frame(img, w / 2.0, h / 2.0, blur, n, |x, y| {
                        let (ux, uy) = ((x - w / 2.0) / z, (y - h / 2.0) / z);
                        (ux * co - uy * s + w / 2.0, ux * s + uy * co + h / 2.0)
                    })
                };
                let a = (k < 1.0).then(|| sample(t.a, za, ra));
                let b = (k > 0.0).then(|| sample(t.b, zb, rb));
                mix_frames(t.w, t.h, a, b, k)
            }
        }
        "motion_tween" => {
            let s = t.frac("scale");
            let p = t.p;
            let e = ease_in_out(p);
            let (za, zb) = (1.0 + s * e, 1.0 + s * (e - 1.0));
            paint(t.w, t.h, |x, y| {
                let a = t.sac((x - w / 2.0) / za + w / 2.0, (y - h / 2.0) / za + h / 2.0);
                let b = t.sbc((x - w / 2.0) / zb + w / 2.0, (y - h / 2.0) / zb + h / 2.0);
                mix(a, b, e)
            })
        }
        _ => return None,
    })
}

/// Page Peel: the corner lifts and rolls over a cylinder of radius `r`; the peeled part lies
/// face-down on top of the page (its back shows a washed-out mirror of A) and B shows beneath.
fn page_peel(t: &Tx) -> Image {
    let (w, h) = (t.wf, t.hf);
    let r = t.px("radius").max(1.0);
    let shadow = t.flag("shadow");
    let (ox, oy) = match t.choice("corner") {
        0 => (0.0, 0.0),
        1 => (w, 0.0),
        3 => (0.0, h),
        _ => (w, h),
    };
    let (mut nx, mut ny) = (w / 2.0 - ox, h / 2.0 - oy);
    let nl = (nx * nx + ny * ny).sqrt().max(1e-3);
    nx /= nl;
    ny /= nl;
    let smax = (w - 2.0 * ox).abs() * nx.abs() + (h - 2.0 * oy).abs() * ny.abs();
    let f = -1.0 + t.p * (smax + r * 1.2 + 2.0);
    let inside = |px: f32, py: f32| px >= 0.0 && py >= 0.0 && px < w && py < h;
    paint(t.w, t.h, |x, y| {
        let s = (x - ox) * nx + (y - oy) * ny;
        let page_at = |so: f32| (x - nx * (s - so), y - ny * (s - so));
        let back = |c: [f32; 4], light: f32| {
            let m = mix(c, [c[3], c[3], c[3], c[3]], 0.6);
            [m[0] * light, m[1] * light, m[2] * light, m[3]]
        };
        // 1. the flipped flat part (height 2r) over the unpeeled page
        if s >= f {
            let so = 2.0 * f - s - PI * r;
            let (px, py) = page_at(so);
            if inside(px, py) {
                return back(t.sac(px, py), 0.95);
            }
        }
        let d = f - s;
        if (0.0..r).contains(&d) {
            // 2. upper half of the cylinder (back side)
            let phi = PI - (d / r).asin();
            let so = f - r * phi;
            let (px, py) = page_at(so);
            if inside(px, py) {
                return back(t.sac(px, py), 0.75 + 0.25 * phi.sin());
            }
            // 3. lower half (front side, shaded)
            let phi = (d / r).asin();
            let so = f - r * phi;
            let (px, py) = page_at(so);
            if inside(px, py) {
                let c = t.sac(px, py);
                let l = 1.0 - 0.45 * (phi / FRAC_PI_2);
                return [c[0] * l, c[1] * l, c[2] * l, c[3]];
            }
        }
        if s >= f {
            return t.pa(x, y);
        }
        // 4. revealed incoming clip, with a soft shadow along the curl
        let b = t.pb(x, y);
        if shadow {
            let k = 1.0 - 0.45 * (-(d - r).max(0.0) / (r * 1.5)).exp() * smoothstep(0.0, 0.05, t.p) * (1.0 - smoothstep(0.9, 1.0, t.p));
            return [b[0] * k, b[1] * k, b[2] * k, b[3]];
        }
        b
    })
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn easings_hit_their_ends() {
        for f in [spring(0.0, 0.4), back_out(0.0, 1.0)] {
            assert!(f.abs() < 1e-5);
        }
        assert!((spring(1.0, 0.4) - 1.0).abs() < 1e-5);
        assert!((back_out(1.0, 1.0) - 1.0).abs() < 1e-5);
        assert!(back_out(0.8, 1.6) > 1.0, "overshoots");
    }

    #[test]
    fn flat_card_maps_pixels_to_themselves() {
        let e = eye(64.0, 36.0, 500.0);
        let (lx, ly, _, front) = Card::flat().hit(e, 10.5, 20.5).unwrap();
        assert!((lx - 10.5).abs() < 1e-3 && (ly - 20.5).abs() < 1e-3 && front);
        let flipped = Card::flat().rot_y([32.0, 18.0, 0.0], PI);
        let (lx, _, _, front) = flipped.hit(e, 10.5, 20.5).unwrap();
        assert!(!front && (lx - 53.5).abs() < 1e-2, "{lx}");
    }
}
