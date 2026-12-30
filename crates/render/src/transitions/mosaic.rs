//! Count-based Mosaic. All distances on the grid are in units of one tile pitch.

use super::{Tx, bell, ease_in, ease_in_out, ease_out, hash, mix, paint, smoothstep};
use crate::image::Image;

const ROW: f32 = 0.866_025_4; // sin(60°)

/// Nearest tile centre, and distance to its boundary along the nearest face normal.
fn cell(x: f32, y: f32, hex: bool) -> (f32, f32, f32) {
    if !hex {
        let (u, v) = (x.floor() + 0.5, y.floor() + 0.5);
        return (u, v, 0.5 - (x - u).abs().max((y - v).abs()));
    }
    // The Voronoi cells of staggered rows are regular hexagons. Only the rows
    // immediately above and below the point can contain the closest centre.
    let candidate = |row: f32| {
        let offset = if row as i32 & 1 == 0 { 0.5 } else { 0.0 };
        let u = (x - offset).round() + offset;
        let v = (row + 0.5) * ROW;
        (u, v, (x - u).powi(2) + (y - v).powi(2))
    };
    let row = (y / ROW - 0.5).floor();
    let (a, b) = (candidate(row), candidate(row + 1.0));
    let (u, v, _) = if a.2 <= b.2 { a } else { b };
    let dx = (x - u).abs();
    (u, v, 0.5 - dx.max(0.5 * dx + ROW * (y - v).abs()))
}

/// Tile centre relative to a tile at the frame centre, in units of one pitch.
pub(super) fn centred_cell(x: f32, y: f32, hex: bool) -> (f32, f32) {
    let y0 = if hex { ROW * 0.5 } else { 0.5 };
    let (u, v, _) = cell(x + 0.5, y + y0, hex);
    (u - 0.5, v - y0)
}

/// The same sample and reveal time apply to every pixel in a tile.
fn reveal(t: &Tx) -> impl Fn(f32, f32, f32) -> f32 {
    let p = match t.choice("easing") {
        1 => ease_in(t.p),
        2 => ease_out(t.p),
        3 => ease_in_out(t.p),
        _ => t.p,
    };
    let wipe = t.choice("wipe");
    let dissolve = t.flag("dissolve");
    let (cx, cy) = t.center();
    let radius = cx.abs().max((t.wf - cx).abs()).hypot(cy.abs().max((t.hf - cy).abs())).max(1.0);
    let (dx, dy) = t.dir();
    let (w, h) = (t.wf, t.hf);
    let width = t.frac("overlap").max(0.001);
    let variation = t.frac("variation");
    move |x, y, random| {
        let rank = match wipe {
            1 => 0.5 + dx * (x / w - 0.5) + dy * (y / h - 0.5),
            // At this distance every cell is as far as the farthest corner
            // to f32 precision. Avoid dividing two overflowing lengths.
            2 if radius.is_infinite() => 1.0,
            2 => (x - cx).hypot(y - cy) / radius,
            _ if dissolve => return smoothstep(random, random + 0.3, 1.3 * p),
            _ => return p,
        };
        let start = (rank.clamp(0.0, 1.0) * (1.0 - variation) + random * variation) * (1.0 - width);
        smoothstep(start, start + width, p)
    }
}

fn colour(pixel: [f32; 4], rgb: [f32; 4], amount: f32) -> [f32; 4] {
    let a = pixel[3];
    mix(pixel, [rgb[0] * a, rgb[1] * a, rgb[2] * a, a], amount)
}

pub(super) fn apply(t: &Tx) -> Image {
    let pitch = t.wf / t.num("tile_count").round().clamp(1.0, 100.0);
    let hex = t.choice("tile_shape") == 1;
    // Two finite angles can overflow when subtracted before wrapping.
    let rotation = t.num("tile_rotation") % 360.0;
    let light_angle = t.num("light_angle") % 360.0;
    let (sin, cos) = rotation.to_radians().sin_cos();
    let (cx, cy) = (t.wf * 0.5, t.hf * 0.5);
    let distortion = t.frac("distortion") * 0.5;
    let rounding = t.frac("rounding");
    let (ly, lx) = (light_angle - rotation).to_radians().sin_cos();
    let relief = t.frac("relief") * t.frac("light_strength");
    let tint = t.color("tint_color");
    let amount = t.frac("tint_amount");
    let variation = t.frac("tint_variation");
    let outline = t.color("outline_color");
    let width = t.frac("outline_width");
    let opacity = t.frac("outline_opacity");
    let weight = reveal(t);
    let strength = bell(t.p);
    paint(t.w, t.h, |x, y| {
        let mut gx = (cos * (x - cx) + sin * (y - cy) + cx) / pitch;
        let mut gy = (cos * (y - cy) - sin * (x - cx) + cy) / pitch;
        if distortion > 0.0 {
            (gx, gy) = (gx + distortion * gy.sin(), gy + distortion * gx.sin());
        }
        let (u, v, mut edge) = cell(gx, gy, hex);
        let (dx, dy) = (gx - u, gy - v);
        if rounding > 0.0 {
            edge += rounding * (0.5 - dx.hypot(dy) - edge);
        }
        let sx = cos * (u * pitch - cx) - sin * (v * pitch - cy) + cx;
        let sy = cos * (v * pitch - cy) + sin * (u * pitch - cx) + cy;
        let (i, j) = ((2.0 * u).round() as i32, (2.0 * v).round() as i32);
        let k = weight(sx.clamp(0.0, t.wf), sy.clamp(0.0, t.hf), hash(i, j, 7));
        let base = mix(t.pa(x, y), t.pb(x, y), k);
        let mut tile = mix(t.sac(sx, sy), t.sbc(sx, sy), k);
        if amount > 0.0 {
            tile = colour(tile, tint, amount * (1.0 - variation * hash(i, j, 23)));
        }
        if relief > 0.0 {
            let light = relief * (dx * lx + dy * ly);
            tile = colour(tile, [if light > 0.0 { 1.0 } else { 0.0 }; 4], light.abs());
        }
        if width > 0.0 {
            tile = colour(tile, outline, opacity * ((width - edge) * pitch + 0.5).clamp(0.0, 1.0));
        }
        let coverage = if rounding > 0.0 { (edge * pitch + 0.5).clamp(0.0, 1.0) } else { 1.0 };
        mix(tile, base, 1.0 - strength * coverage)
    })
}
