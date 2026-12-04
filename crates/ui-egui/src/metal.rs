//! Metal and glass surfaces for the editing interface: raised machined buttons, lit "on" buttons,
//! recessed wells and a glass sheen laid over something already drawn. Every piece starts from a
//! theme colour and only adds black or white light and shade, so each theme still applies.
//!
//! Adapted from Beethoven Craft's `src/ui/metal.rs` (same author, MIT OR Apache-2.0).
use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2, pos2, vec2};
use std::f32::consts::PI;

/// From `a` to `b` by `k`.
pub fn mix(a: Color32, b: Color32, k: f32) -> Color32 {
    a.lerp_to_gamma(b, k)
}

/// A rounded rectangle filled from `top` to `bottom`.
pub fn gradient(p: &Painter, r: Rect, cr: CornerRadius, top: Color32, bottom: Color32) {
    p.add(Shape::mesh(mesh(r, cr, top, bottom, 1.0 / p.pixels_per_point())));
}

/// A raised button like an instrument's key: a shadow under it, light to dark, a lit top edge
/// and a dark rim. `pressed` sinks it, with the shade inside.
pub fn raised(p: &Painter, r: Rect, rad: u8, base: Color32, hover: bool, pressed: bool) {
    let base = if hover && !pressed { mix(base, Color32::WHITE, 0.07) } else { base };
    let cr = CornerRadius::same(rad);
    if pressed {
        gradient(p, r, cr, mix(base, Color32::BLACK, 0.35), mix(base, Color32::BLACK, 0.12));
        inner_top_shade(p, r, cr, 110);
        p.rect_stroke(r, cr, Stroke::new(1.0, Color32::from_black_alpha(150)), StrokeKind::Outside);
        return;
    }
    p.rect_filled(r.translate(vec2(0.0, 1.5)).expand(0.5), cr, Color32::from_black_alpha(90));
    gradient(p, r, cr, mix(base, Color32::WHITE, 0.14), mix(base, Color32::BLACK, 0.24));
    bevel(p, r, rad);
    p.rect_stroke(r, cr, Stroke::new(1.0, Color32::from_black_alpha(150)), StrokeKind::Outside);
}

/// A button that is on: lit in its colour, with a little glow around it and a chrome reflection.
pub fn lit(p: &Painter, r: Rect, rad: u8, col: Color32) {
    for (e, a) in [(4.0, 0.05), (2.5, 0.08), (1.2, 0.12)] {
        p.rect_filled(r.expand(e), CornerRadius::same(rad + e as u8), col.gamma_multiply(a));
    }
    gradient(p, r, CornerRadius::same(rad), mix(col, Color32::WHITE, 0.30), mix(col, Color32::BLACK, 0.15));
    let shine = Rect::from_min_max(r.min + vec2(1.0, 1.0), pos2(r.right() - 1.0, r.top() + r.height() * 0.55));
    let rr = rad.saturating_sub(1);
    gradient(p, shine, CornerRadius { nw: rr, ne: rr, sw: 0, se: 0 }, Color32::from_white_alpha(110), Color32::from_white_alpha(0));
    let k = (rad as f32 * 0.7).max(1.5);
    p.hline(r.left() + k..=r.right() - k, r.top() + 0.75, Stroke::new(1.0, Color32::from_white_alpha(120)));
    p.rect_stroke(r, CornerRadius::same(rad), Stroke::new(1.0, mix(col, Color32::BLACK, 0.55)), StrokeKind::Outside);
}

/// A well set into the panel (meters, fields, grooves): dark, shaded at the top, lit at the bottom.
pub fn well(p: &Painter, r: Rect, rad: u8, fill: Color32) {
    let cr = CornerRadius::same(rad);
    p.rect_filled(r, cr, fill);
    inner_top_shade(p, r, cr, 120);
    let k = rad as f32 * 0.7;
    p.hline(r.left() + k..=r.right() - k, r.bottom() + 0.5, Stroke::new(1.0, Color32::from_white_alpha(18)));
}

/// Glass over something already drawn: a sheen on the upper part that stops sharply, light rising
/// from the bottom in `tint`, a white inner edge and a dark outer rim. No blur, so it costs little.
pub fn glass(p: &Painter, r: Rect, rad: u8, tint: Color32, hover: bool) {
    if r.width() < 3.0 || r.height() < 3.0 {
        return;
    }
    let k = if hover { 1.35 } else { 1.0 };
    let white = |a: f32| Color32::from_white_alpha((a * k).min(255.0) as u8);
    let cut = r.top() + (r.height() * 0.46).min(r.height());
    gradient(p, Rect::from_min_max(r.min, pos2(r.right(), cut)), CornerRadius { nw: rad, ne: rad, sw: 0, se: 0 }, white(46.0), white(10.0));
    let light = mix(tint, Color32::WHITE, 0.45);
    let tinted = |a: f32| Color32::from_rgba_unmultiplied(light.r(), light.g(), light.b(), (a * k).min(255.0) as u8);
    gradient(
        p,
        Rect::from_min_max(pos2(r.left(), r.bottom() - r.height() * 0.38), r.max),
        CornerRadius { nw: 0, ne: 0, sw: rad, se: rad },
        tinted(0.0),
        tinted(40.0),
    );
    p.rect_stroke(r.shrink(0.5), CornerRadius::same(rad.saturating_sub(1)), Stroke::new(1.0, white(40.0)), StrokeKind::Inside);
    let f = (rad as f32 * 0.7).max(1.5);
    p.hline(r.left() + f..=r.right() - f, r.top() + 0.75, Stroke::new(1.0, white(110.0)));
    p.rect_stroke(r, CornerRadius::same(rad), Stroke::new(1.0, mix(tint, Color32::BLACK, 0.78)), StrokeKind::Outside);
}

/// A metal faceplate behind a group of controls, such as a mixer channel strip: brushed from a
/// lighter top to a darker bottom of `base`, with a lit top edge and a dark rim.
pub fn plate(p: &Painter, r: Rect, rad: u8, base: Color32) {
    gradient(p, r, CornerRadius::same(rad), mix(base, Color32::WHITE, 0.08), mix(base, Color32::BLACK, 0.35));
    p.hline(r.left() + f32::from(rad)..=r.right() - f32::from(rad), r.top() + 0.75, Stroke::new(1.0, Color32::from_white_alpha(34)));
    p.rect_stroke(r, CornerRadius::same(rad), Stroke::new(1.0, Color32::from_black_alpha(170)), StrokeKind::Inside);
}

/// A small polished screw head of radius `r` at `o`, its slot turned `turn` radians.
pub fn screw(p: &Painter, o: Pos2, r: f32, turn: f32) {
    let (light, dark) = (Color32::from_rgb(0xd4, 0xd6, 0xda), Color32::from_rgb(0x5a, 0x5c, 0x61));
    p.circle_filled(o, r + 1.0, Color32::from_black_alpha(150));
    p.circle_filled(o + vec2(0.0, 0.6), r + 0.6, Color32::from_white_alpha(22));
    p.circle_filled(o, r, dark);
    p.circle_filled(o - vec2(0.0, r * 0.18), r * 0.82, mix(dark, light, 0.55));
    p.circle_filled(o - vec2(r * 0.15, r * 0.34), r * 0.45, light);
    let d = Vec2::angled(turn) * r * 0.8;
    p.line_segment([o - d, o + d], Stroke::new((r * 0.36).max(0.8), Color32::from_black_alpha(190)));
}

/// Where the light comes from: above, a little to the left. Every machined edge is lit or shaded
/// by which way it faces.
const LIGHT: Vec2 = vec2(-0.42, -0.9);

/// How much a direction faces the light, −1 … 1.
fn facing(u: Vec2) -> f32 {
    u.x * LIGHT.x + u.y * LIGHT.y
}

/// The sheen of turned metal: two opposite reflections, as on a watch case.
fn turned(a: f32) -> f32 {
    let light = LIGHT.angle();
    let shine = |turn: f32, edge: i32| (0.5 + 0.5 * (2.0 * (a - light - turn)).cos()).powi(edge);
    (0.16 + 0.72 * shine(0.0, 3) + 0.3 * shine(1.15, 8) + 0.14 * shine(-0.8, 12)).min(1.0)
}

/// A ring spanning radii `(r0, r1)` around `o`, each edge coloured by angle; `soft` feathers the outer edge.
fn ring(m: &mut Mesh, o: Pos2, (r0, r1): (f32, f32), n: usize, inner: impl Fn(f32) -> Color32, outer: impl Fn(f32) -> Color32, soft: bool) {
    let per = if soft { 3 } else { 2 };
    let base = m.vertices.len() as u32;
    for i in 0..=n {
        let a = std::f32::consts::TAU * i as f32 / n as f32;
        let u = Vec2::angled(a);
        m.vertices.push(Vertex { pos: o + u * r0, uv: WHITE_UV, color: inner(a) });
        m.vertices.push(Vertex { pos: o + u * (r1 - if soft { 0.5 } else { 0.0 }), uv: WHITE_UV, color: outer(a) });
        if soft {
            m.vertices.push(Vertex { pos: o + u * (r1 + 0.5), uv: WHITE_UV, color: Color32::TRANSPARENT });
        }
    }
    for i in 0..n as u32 {
        for k in 0..per - 1 {
            let (x, y) = (base + i * per + k, base + (i + 1) * per + k);
            m.indices.extend([x, x + 1, y, x + 1, y + 1, y]);
        }
    }
}

/// A turned control knob of radius `r` at `o`: a soft shadow, a knurled skirt whose ridges catch
/// the light, a groove, a lit chamfer and a face with lathe marks, and a pointer at `angle`
/// (radians, 0 = right) in `pointer`. `metal` is the knob's colour; `hover` brightens it.
pub fn knob(p: &Painter, o: Pos2, r: f32, angle: f32, metal: Color32, pointer: Color32, hover: bool) {
    let metal = if hover { mix(metal, Color32::WHITE, 0.14) } else { metal };
    let (light, dark) = (mix(metal, Color32::WHITE, 0.72), mix(metal, Color32::BLACK, 0.72));
    let tone = |t: f32| mix(dark, light, t.clamp(0.0, 1.0));
    p.circle_filled(o + vec2(0.0, r * 0.28), r * 1.04, Color32::from_black_alpha(110));
    p.circle_filled(o + vec2(0.0, 1.0), r + 0.5, Color32::from_black_alpha(160));
    let mut m = Mesh::default();
    let teeth = ((r * 1.1) as usize).clamp(9, 44);
    let ridge = |a: f32, edge: f32| {
        let side = ((a - angle) * teeth as f32).sin();
        tone(0.3 + 0.22 * facing(Vec2::angled(a)) + 0.26 * side - edge)
    };
    ring(&mut m, o, (r * 0.8, r), teeth * 6, |a| ridge(a, 0.0), |a| ridge(a, 0.2), true);
    ring(&mut m, o, (r * 0.76, r * 0.82), 64, |_| tone(0.0), |_| tone(0.02), false);
    ring(&mut m, o, (r * 0.66, r * 0.77), 64, |a| tone(0.42 + 0.4 * facing(Vec2::angled(a))), |a| tone(0.5 + 0.56 * facing(Vec2::angled(a))), false);
    let face = if r < 13.0 { 0.45 } else { 0.74 };
    ring(&mut m, o, (0.0, r * 0.66), 72, |a| tone(0.1 + 0.62 * turned(a)), |a| tone(0.14 + face * turned(a)), false);
    p.add(Shape::mesh(m));
    if r > 11.0 {
        let mut k = r * 0.1;
        while k < r * 0.64 {
            p.circle_stroke(o, k, Stroke::new(0.6, Color32::from_black_alpha(26)));
            p.circle_stroke(o, k + 0.8, Stroke::new(0.5, Color32::from_white_alpha(16)));
            k += (r * 0.075).max(2.0);
        }
    }
    // a small knob's pointer is white and longer, or it would not read
    let u = Vec2::angled(angle);
    let small = r < 13.0;
    let col = if small { Color32::from_gray(0xf4) } else { pointer };
    let (a, b) = (o + u * r * if small { 0.1 } else { 0.26 }, o + u * r * 0.95);
    let w = (r * 0.11).clamp(1.6, 4.5);
    p.line_segment([a + vec2(0.0, 0.8), b + vec2(0.0, 0.8)], Stroke::new(w + 1.6, Color32::from_white_alpha(60)));
    p.line_segment([a, b], Stroke::new(w + 1.4, Color32::from_black_alpha(230)));
    p.line_segment([a, b], Stroke::new(w * 0.62, mix(col, Color32::WHITE, 0.25)));
}

/// The value arc around a knob of radius `r`: a dark channel, then `col` from `from` to `to`
/// (0 … 1 along the knob's 270° travel, starting at the lower left).
pub fn knob_arc(p: &Painter, o: Pos2, r: f32, from: f32, to: f32, col: Color32) {
    let ang = |x: f32| PI * (0.75 + 1.5 * x);
    let arc = |a: f32, b: f32, w: f32, c: Color32| {
        let pts: Vec<Pos2> = (0..=32).map(|i| o + r * Vec2::angled(ang(a + (b - a) * i as f32 / 32.0))).collect();
        p.add(Shape::line(pts, Stroke::new(w, c)));
    };
    arc(0.0, 1.0, 3.6, Color32::from_black_alpha(200));
    if (to - from).abs() > 1e-3 {
        arc(from, to, 5.6, col.gamma_multiply(0.16));
        arc(from, to, 2.4, col);
        arc(from, to, 0.9, mix(col, Color32::WHITE, 0.55));
    }
}

/// A console fader cap centred in `r`: a black base and a wedge that rises to a groove across its
/// middle and falls again, with grip ridges, a bevel and an index line in `index`.
pub fn fader_cap(p: &Painter, r: Rect, index: Color32, hover: bool) {
    p.rect_filled(r.translate(vec2(0.0, 3.0)).expand(1.0), 4.0, Color32::from_black_alpha(130));
    let base = Color32::from_gray(if hover { 0x92 } else { 0x7e });
    p.rect_filled(r, 3.0, Color32::BLACK);
    let d = r.shrink(1.0);
    let (top, bottom) = d.split_top_bottom_at_fraction(0.5);
    gradient(p, top, CornerRadius { nw: 2, ne: 2, sw: 0, se: 0 }, mix(base, Color32::WHITE, 0.4), mix(base, Color32::BLACK, 0.55));
    gradient(p, bottom, CornerRadius { nw: 0, ne: 0, sw: 2, se: 2 }, mix(base, Color32::WHITE, 0.28), mix(base, Color32::BLACK, 0.68));
    for e in [0.16, 0.29, 0.71, 0.84] {
        let y = d.top() + d.height() * e;
        p.hline(d.left() + 2.0..=d.right() - 2.0, y, Stroke::new(1.0, Color32::from_black_alpha(130)));
        p.hline(d.left() + 2.0..=d.right() - 2.0, y + 1.0, Stroke::new(1.0, Color32::from_white_alpha(60)));
    }
    bevel(p, r, 3);
    p.hline(d.left()..=d.right(), d.center().y, Stroke::new(3.4, Color32::from_black_alpha(220)));
    p.hline(d.left()..=d.right(), d.center().y, Stroke::new(1.8, mix(index, Color32::WHITE, 0.2)));
}

/// A 1 pt bevel: light on the top edge and shade on the bottom one, inside. It reads as machined.
fn bevel(p: &Painter, r: Rect, rad: u8) {
    let k = (rad as f32 * 0.7).max(1.5);
    if r.width() > 2.0 * k {
        p.hline(r.left() + k..=r.right() - k, r.top() + 0.75, Stroke::new(1.0, Color32::from_white_alpha(45)));
        p.hline(r.left() + k..=r.right() - k, r.bottom() - 0.75, Stroke::new(1.0, Color32::from_black_alpha(60)));
    }
}

/// The shade a sunken piece has along its top edge, inside.
fn inner_top_shade(p: &Painter, r: Rect, cr: CornerRadius, alpha: u8) {
    let top = Rect::from_min_max(r.min, pos2(r.right(), r.top() + 3.0));
    p.with_clip_rect(top.intersect(p.clip_rect())).rect_stroke(r.shrink(0.5), cr, Stroke::new(2.0, Color32::from_black_alpha(alpha)), StrokeKind::Inside);
}

/// The outline of a rounded rectangle, clockwise, with a few points per corner.
fn outline(r: Rect, cr: CornerRadius) -> Vec<Pos2> {
    let cap = r.width().min(r.height()) / 2.0;
    let mut v: Vec<Pos2> = vec![];
    for (rad, x, y, a0) in
        [(cr.nw, r.left(), r.top(), PI), (cr.ne, r.right(), r.top(), 1.5 * PI), (cr.se, r.right(), r.bottom(), 0.0), (cr.sw, r.left(), r.bottom(), 0.5 * PI)]
    {
        let rad = (rad as f32).min(cap);
        if rad < 0.5 {
            v.push(pos2(x, y));
            continue;
        }
        let c = pos2(if x == r.left() { x + rad } else { x - rad }, if y == r.top() { y + rad } else { y - rad });
        let n = ((rad * 0.6).ceil() as usize).clamp(2, 8);
        for i in 0..=n {
            v.push(c + rad * Vec2::angled(a0 + 0.5 * PI * i as f32 / n as f32));
        }
    }
    v.dedup_by(|a, b| a.distance(*b) < 0.05);
    if v.len() > 1 && v[0].distance(v[v.len() - 1]) < 0.05 {
        v.pop();
    }
    v
}

fn between(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()), m(a.a(), b.a()))
}

/// A mesh of a rounded rectangle coloured from `top` to `bottom`, its edge feathered over `soft` pt.
fn mesh(r: Rect, cr: CornerRadius, top: Color32, bottom: Color32, soft: f32) -> Mesh {
    let mut m = Mesh::default();
    if r.width() <= 0.0 || r.height() <= 0.0 {
        return m;
    }
    let pts = outline(r, cr);
    let n = pts.len();
    if n < 3 {
        return m;
    }
    let col = |y: f32| between(top, bottom, ((y - r.top()) / r.height()).clamp(0.0, 1.0));
    let o = r.center();
    m.vertices.push(Vertex { pos: o, uv: WHITE_UV, color: col(o.y) });
    for i in 0..n {
        let (prev, q, next) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
        let d1 = (q - prev).normalized();
        let d2 = (next - q).normalized();
        // outward: the outline runs clockwise with y down
        let out = (vec2(d1.y, -d1.x) + vec2(d2.y, -d2.x)).normalized();
        let (inside, outside) = (q - out * soft * 0.5, q + out * soft * 0.5);
        m.vertices.push(Vertex { pos: inside, uv: WHITE_UV, color: col(q.y) });
        m.vertices.push(Vertex { pos: outside, uv: WHITE_UV, color: Color32::TRANSPARENT });
    }
    let n = n as u32;
    for i in 0..n {
        let j = (i + 1) % n;
        let (di, fi, dj, fj) = (1 + 2 * i, 2 + 2 * i, 1 + 2 * j, 2 + 2 * j);
        m.indices.extend([0, di, dj, di, fi, dj, fi, fj, dj]);
    }
    m
}
