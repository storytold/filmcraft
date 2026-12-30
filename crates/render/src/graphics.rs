//! Text and vector graphics drawn with `filmcraft-text`: the Timecode / Clip Name burn-ins and
//! (see below) graphic clips' text and shape layers.

use filmcraft_color::srgb_to_linear;
use filmcraft_geom::Vec2;
use filmcraft_text::{Align, Mask, ParagraphStyle, TextStyle, layout, render};
use rayon::prelude::*;

use crate::image::Image;

/// Effect text is metadata-controlled; do not let its measured bounds allocate an unbounded mask.
const MAX_BURN_TEXT_PIXELS: usize = 16 << 20;

pub(crate) fn bounded_raster_size(w: f32, h: f32) -> Option<(usize, usize)> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let (w, h) = (w.ceil() as usize, h.ceil() as usize);
    (w.checked_mul(h)? <= MAX_BURN_TEXT_PIXELS).then_some((w, h))
}

/// sRGB-encoded straight colour (0..1) → premultiplied linear.
pub fn premul_linear(c: [f32; 4]) -> [f32; 4] {
    let a = c[3].clamp(0.0, 1.0);
    [srgb_to_linear(c[0]) * a, srgb_to_linear(c[1]) * a, srgb_to_linear(c[2]) * a, a]
}

/// Blend two sRGB straight colours in linear light, then premultiply. `t` is 0 at `start`.
pub fn premul_linear_lerp(start: [f32; 4], end: [f32; 4], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    let s = [srgb_to_linear(start[0]), srgb_to_linear(start[1]), srgb_to_linear(start[2]), start[3].clamp(0.0, 1.0)];
    let e = [srgb_to_linear(end[0]), srgb_to_linear(end[1]), srgb_to_linear(end[2]), end[3].clamp(0.0, 1.0)];
    let a = s[3] * (1.0 - t) + e[3] * t;
    [(s[0] * (1.0 - t) + e[0] * t) * a, (s[1] * (1.0 - t) + e[1] * t) * a, (s[2] * (1.0 - t) + e[2] * t) * a, a]
}

/// Composite `color` (premultiplied linear) through coverage `m` placed at (`x0`, `y0`), scaled by
/// `opacity`, over `img`.
pub fn paint_mask(img: &mut Image, m: &Mask, x0: i32, y0: i32, color: [f32; 4], opacity: f32) {
    if m.w == 0 || m.h == 0 || color[3] <= 0.0 || opacity <= 0.0 {
        return;
    }
    let w = img.w;
    let ys = y0.max(0) as usize..((y0 + m.h as i32).min(img.h as i32)).max(0) as usize;
    if ys.is_empty() {
        return;
    }
    let xs = x0.max(0)..(x0 + m.w as i32).min(w as i32);
    if xs.is_empty() {
        return;
    }
    let rows = &mut img.px[ys.start * w * 4..ys.end * w * 4];
    rows.par_chunks_mut(w * 4).enumerate().for_each(|(ry, row)| {
        let my = (ys.start + ry) as i32 - y0;
        let mrow = &m.a[my as usize * m.w..(my as usize + 1) * m.w];
        for x in xs.clone() {
            let cov = mrow[(x - x0) as usize] * opacity;
            if cov <= 0.0 {
                continue;
            }
            let p = &mut row[x as usize * 4..x as usize * 4 + 4];
            let k = 1.0 - color[3] * cov;
            for c in 0..4 {
                p[c] = color[c] * cov + p[c] * k;
            }
        }
    });
}

/// Draw `text` centred on `pos` (layer pixels) at `px` pixels in white over a black box of
/// `box_alpha` (the Timecode and Clip Name effects).
pub fn burn_text(img: &mut Image, text: &str, family: &str, pos: Vec2, px: f32, box_alpha: f32) {
    if text.is_empty() || !pos.x.is_finite() || !pos.y.is_finite() || !px.is_finite() || px <= 0.0 {
        return;
    }
    let st = TextStyle { family: family.into(), style: "Regular".into(), size: px, ..Default::default() };
    let l = layout(text, &st, &ParagraphStyle { align: Align::Center, ..Default::default() });
    let vm = filmcraft_text::fonts::face(filmcraft_text::resolve(family, "Regular").face).metrics(px);
    // centre the cap height on pos
    let (bx, by) = (pos.x as f32, pos.y as f32 + vm.cap_height / 2.0);
    let pad = px * 0.25;
    let b = l.bounds;
    let boxp = filmcraft_text::Path::rect(bx + b[0] - pad, by - vm.cap_height - pad, bx + b[2] + pad, by + vm.descent * 0.6 + pad);
    if let Some(bb) = boxp.bounds() {
        let (x0, y0) = (bb.0.floor() as i32, bb.1.floor() as i32);
        if let Some((w, h)) = bounded_raster_size(bb.2 - x0 as f32, bb.3 - y0 as f32) {
            let m = filmcraft_text::raster::fill(&boxp, w, h, -x0 as f32, -y0 as f32);
            paint_mask(img, &m, x0, y0, [0.0, 0.0, 0.0, 1.0], box_alpha);
        }
    }
    let bounds = l.bounds;
    if bounded_raster_size(bounds[2] - bounds[0], bounds[3] - bounds[1]).is_none() {
        return;
    }
    let (m, x0, y0) = render::rasterize(&l, &render::at(bx, by.round()));
    paint_mask(img, &m, x0, y0, [1.0, 1.0, 1.0, 1.0], 1.0);
}

/// One text burn-in callout: anchor `pos` (layer pixels), alignment (0 left, 1 centre, 2 right),
/// text pixel size `px`, box style (0 box, 1 pill, 2 text only), opacity and sRGB straight colour.
#[derive(Clone, Copy)]
pub(crate) struct Callout<'a> {
    pub text: &'a str,
    pub family: &'a str,
    pub pos: Vec2,
    pub px: f32,
    pub align: u32,
    pub style: u32,
    pub opacity: f32,
    pub color: [f32; 4],
}

/// Draw a text callout described by `c`.
pub(crate) fn burn_callout(img: &mut Image, c: Callout<'_>) {
    let Callout { text, family, pos, px, align, style, opacity, color } = c;
    if text.is_empty() || !pos.x.is_finite() || !pos.y.is_finite() || !px.is_finite() || px <= 0.0 || opacity <= 0.0 {
        return;
    }
    let al = match align {
        0 => Align::Left,
        2 => Align::Right,
        _ => Align::Center,
    };
    let st = TextStyle { family: family.into(), style: "SemiBold".into(), size: px, ..Default::default() };
    let l = layout(text, &st, &ParagraphStyle { align: al, ..Default::default() });
    let vm = filmcraft_text::fonts::face(filmcraft_text::resolve(family, "SemiBold").face).metrics(px);
    let (bx, by) = (pos.x as f32, pos.y as f32 + vm.cap_height / 2.0);
    let b = l.bounds;
    const MAX_DEVICE_COORD: f32 = (1u32 << 29) as f32;
    if ![bx + b[0], by + b[1], bx + b[2], by + b[3]].iter().all(|v| v.is_finite() && v.abs() < MAX_DEVICE_COORD) {
        return;
    }
    let opacity = opacity.clamp(0.0, 1.0);
    if style != 2 {
        let pad = px * 0.28;
        let (x0, y0, x1, y1) = (bx + b[0] - pad, by - vm.cap_height - pad, bx + b[2] + pad, by + vm.descent * 0.6 + pad);
        let path =
            if style == 1 { filmcraft_text::Path::round_rect(x0, y0, x1, y1, ((y1 - y0) * 0.5).max(0.0)) } else { filmcraft_text::Path::rect(x0, y0, x1, y1) };
        if let Some(bb) = path.bounds() {
            let rx0 = bb.0.floor() as i32;
            let ry0 = bb.1.floor() as i32;
            if let Some((w, h)) = bounded_raster_size(bb.2.ceil() - rx0 as f32, bb.3.ceil() - ry0 as f32) {
                let m = filmcraft_text::raster::fill(&path, w, h, -rx0 as f32, -ry0 as f32);
                paint_mask(img, &m, rx0, ry0, [0.0, 0.0, 0.0, 1.0], 0.72 * opacity);
            }
        }
    }
    let db = render::device_bounds(&l, &render::at(bx, by.round()));
    let (rx0, ry0) = (f64::from(db[0]).floor() - 1.0, f64::from(db[1]).floor() - 1.0);
    if bounded_raster_size((f64::from(db[2]).ceil() + 1.0 - rx0).max(1.0) as f32, (f64::from(db[3]).ceil() + 1.0 - ry0).max(1.0) as f32).is_none() {
        return;
    }
    let (m, x0, y0) = render::rasterize(&l, &render::at(bx, by.round()));
    let text_color = [
        srgb_to_linear(color[0].clamp(0.0, 1.0)) * color[3].clamp(0.0, 1.0),
        srgb_to_linear(color[1].clamp(0.0, 1.0)) * color[3].clamp(0.0, 1.0),
        srgb_to_linear(color[2].clamp(0.0, 1.0)) * color[3].clamp(0.0, 1.0),
        color[3].clamp(0.0, 1.0),
    ];
    paint_mask(img, &m, x0, y0, text_color, opacity);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burn_in_raster_budget_rejects_huge_and_non_finite_bounds() {
        assert_eq!(bounded_raster_size(4096.0, 4096.0), Some((4096, 4096)));
        assert_eq!(bounded_raster_size(4097.0, 4096.0), None);
        assert_eq!(bounded_raster_size(f32::INFINITY, 1.0), None);
    }
}
