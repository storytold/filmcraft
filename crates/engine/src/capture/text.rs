//! Text layer rendering: rasterizes a text box to an RGBA8 frame with filmcraft-text and caches
//! the result so static titles do not re-rasterize every frame.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_text::{Align, ParagraphStyle, TextStyle, layout, render};

use super::Frame;
use super::scene::LayerSource;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TextKey {
    text: String,
    font: String,
    bold: bool,
    shadow: bool,
    align: u32,
    color: [u8; 4],
    background: Option<[u8; 4]>,
    box_w: u32,
    box_h: u32,
    size_bits: u32,
}

/// Maximum frame pixels a text layer may rasterize (bounds memory from a crafted scene).
const MAX_TEXT_PIXELS: f32 = 8_388_608.0;

/// Renders the text in `source` into a `box_w` × `box_h` RGBA8 frame, or returns `None` when the
/// source is not a text layer.
pub(super) fn text_frame(source: &LayerSource, box_w: u32, box_h: u32) -> Option<Arc<Frame>> {
    let LayerSource::Text { text, size, color, background, align, bold, shadow, font } = source else {
        return None;
    };
    let key = TextKey {
        text: text.clone(),
        font: font.clone(),
        bold: *bold,
        shadow: *shadow,
        align: *align,
        color: *color,
        background: *background,
        box_w,
        box_h,
        size_bits: size.to_bits(),
    };
    static CACHE: OnceLock<Mutex<HashMap<TextKey, Arc<Frame>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(frame) = guard.get(&key)
    {
        return Some(Arc::clone(frame));
    }
    let spec = RenderSpec { text, size: *size, color: *color, background: *background, align: *align, bold: *bold, shadow: *shadow, font };
    let frame = Arc::new(render_text(&spec, box_w, box_h));
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 32 {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&frame));
    }
    Some(frame)
}

/// A dark rounded-ish callout picture for one keystroke label, scaled to about `font_px` pixels
/// of text. Cached like text layers so repeated preview frames reuse the rasterized label.
pub(super) fn callout_frame(label: &str, font_px: u32, background: bool) -> Option<Arc<Frame>> {
    let label = label.trim();
    if label.is_empty() || font_px == 0 {
        return None;
    }
    let size = 0.68f32;
    let box_h = ((font_px as f32) / size).ceil().max(2.0) as u32;
    let box_w = ((label.chars().count() as f32 * font_px as f32 * 0.62) + font_px as f32).ceil().max(box_h as f32) as u32;
    let source = LayerSource::Text {
        text: label.to_string(),
        size,
        color: [255; 4],
        background: background.then_some([0, 0, 0, 190]),
        align: 1,
        bold: true,
        shadow: false,
        font: "Inter".into(),
    };
    text_frame(&source, box_w, box_h)
}

/// Clamps a layer's pixel box to a bounded size (keeping proportions when too large).
pub(super) fn bounded_box(width: f32, height: f32) -> (u32, u32) {
    let mut w = if width.is_finite() { width.clamp(2.0, 8192.0) } else { 2.0 };
    let mut h = if height.is_finite() { height.clamp(2.0, 8192.0) } else { 2.0 };
    let area = w * h;
    if area > MAX_TEXT_PIXELS {
        let k = (MAX_TEXT_PIXELS / area).sqrt();
        w = (w * k).max(2.0);
        h = (h * k).max(2.0);
    }
    (w.round() as u32, h.round() as u32)
}

struct RenderSpec<'a> {
    text: &'a str,
    size: f32,
    color: [u8; 4],
    background: Option<[u8; 4]>,
    align: u32,
    bold: bool,
    shadow: bool,
    font: &'a str,
}

fn render_text(spec: &RenderSpec<'_>, box_w: u32, box_h: u32) -> Frame {
    let RenderSpec { text, size, color, background, align, bold, shadow, font } = *spec;
    let (w, h) = (box_w.max(1) as usize, box_h.max(1) as usize);
    let mut rgba = vec![0u8; w.saturating_mul(h).saturating_mul(4)];
    if let Some(bg) = background {
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&bg);
        }
    }
    let mut frame = Frame { width: w as u32, height: h as u32, rgba };
    if text.is_empty() || w == 0 || h == 0 {
        return frame;
    }
    let font_px = ((box_h as f32) * size.clamp(0.05, 2.0)).clamp(4.0, 4096.0);
    let style = TextStyle { family: font.to_string(), style: if bold { "Bold".into() } else { "Regular".into() }, size: font_px, ..Default::default() };
    let alignment = match align {
        0 => Align::Left,
        2 => Align::Right,
        _ => Align::Center,
    };
    let pad = font_px * 0.2;
    let wrap = (box_w as f32 - 2.0 * pad).max(font_px * 0.5);
    let lay = layout(text, &style, &ParagraphStyle { align: alignment, width: Some(wrap), height: None, ..Default::default() });
    let (mask, x0, y0) = render::rasterize(&lay, &render::at(pad, pad));
    if shadow {
        let offset = (font_px * 0.04).max(1.0).round() as i32;
        paint_mask(&mut frame, &mask, x0 + offset, y0 + offset, [0, 0, 0, 255], 0.6);
    }
    paint_mask(&mut frame, &mask, x0, y0, color, 1.0);
    frame
}

fn paint_mask(frame: &mut Frame, mask: &filmcraft_text::Mask, x0: i32, y0: i32, color: [u8; 4], opacity: f32) {
    let (w, h) = (frame.width as i32, frame.height as i32);
    let alpha = (color[3] as f32 / 255.0) * opacity;
    if alpha <= 0.0 {
        return;
    }
    for my in 0..mask.h {
        let py = y0 + my as i32;
        if py < 0 || py >= h {
            continue;
        }
        let mrow = &mask.a[my * mask.w..(my + 1) * mask.w];
        for (mx, &cov) in mrow.iter().enumerate() {
            let px = x0 + mx as i32;
            if px < 0 || px >= w {
                continue;
            }
            let a = cov * alpha;
            if a <= 0.0 {
                continue;
            }
            let i = ((py as usize) * frame.width as usize + px as usize) * 4;
            let dst = &mut frame.rgba[i..i + 4];
            let da = dst[3] as f32 / 255.0;
            let out_a = a + da * (1.0 - a);
            if out_a <= 1e-6 {
                continue;
            }
            let inv = 1.0 / out_a;
            for k in 0..3 {
                let v = (color[k] as f32 * a + dst[k] as f32 * da * (1.0 - a)) * inv;
                dst[k] = v.round().clamp(0.0, 255.0) as u8;
            }
            dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}
