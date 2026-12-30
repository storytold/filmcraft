//! CPU compositor for capture scenes: paints a background then draws color and frame layers with
//! normalized placement, rotation, cropping and opacity, in straight RGBA8.

use rayon::prelude::*;

use super::Frame;
use super::scene::LayerTransform;

/// One layer fed to [`compose`].
pub(super) enum LayerInput<'a> {
    Frame { frame: &'a Frame, transform: LayerTransform, opacity: f32 },
    Color { rgba: [u8; 4], transform: LayerTransform, opacity: f32 },
}

/// Composes a canvas of `width` × `height` from `background` and the layers bottom to top.
pub(super) fn compose(width: u32, height: u32, background: [u8; 4], layers: &[LayerInput<'_>]) -> Frame {
    let (w, h) = (width.max(1) as usize, height.max(1) as usize);
    let mut rgba = vec![0u8; w.saturating_mul(h).saturating_mul(4)];
    if background != [0, 0, 0, 0] {
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&background);
        }
    }
    let mut canvas = Frame { width: w as u32, height: h as u32, rgba };
    for layer in layers {
        match layer {
            LayerInput::Frame { frame, transform, opacity } => draw_frame(&mut canvas, frame, *transform, opacity.clamp(0.0, 1.0)),
            LayerInput::Color { rgba, transform, opacity } => draw_color(&mut canvas, *rgba, *transform, opacity.clamp(0.0, 1.0)),
        }
    }
    canvas
}

struct Geometry {
    cx: f32,
    cy: f32,
    /// Reciprocal of the layer's pixel width and height.
    inv_w: f32,
    inv_h: f32,
    sin: f32,
    cos: f32,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
}

fn geometry(canvas_w: usize, canvas_h: usize, t: &LayerTransform) -> Option<Geometry> {
    if canvas_w == 0 || canvas_h == 0 || t.width <= 0.0 || t.height <= 0.0 {
        return None;
    }
    let cw = canvas_w as f32;
    let ch = canvas_h as f32;
    let cx = t.x * cw;
    let cy = t.y * ch;
    let layer_w = t.width * cw;
    let layer_h = t.height * ch;
    if !layer_w.is_finite() || !layer_h.is_finite() || layer_w <= 0.0 || layer_h <= 0.0 {
        return None;
    }
    let (sin, cos) = t.rotation.to_radians().sin_cos();
    let hw = layer_w * 0.5;
    let hh = layer_h * 0.5;
    let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)];
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for (lx, ly) in corners {
        let px = cx + lx * cos - ly * sin;
        let py = cy + lx * sin + ly * cos;
        min_x = min_x.min(px);
        max_x = max_x.max(px);
        min_y = min_y.min(py);
        max_y = max_y.max(py);
    }
    let x0 = min_x.floor().clamp(0.0, cw) as usize;
    let x1 = max_x.ceil().clamp(0.0, cw) as usize;
    let y0 = min_y.floor().clamp(0.0, ch) as usize;
    let y1 = max_y.ceil().clamp(0.0, ch) as usize;
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    Some(Geometry { cx, cy, inv_w: 1.0 / layer_w, inv_h: 1.0 / layer_h, sin, cos, x0, x1, y0, y1 })
}

#[inline]
fn over(dst: &mut [u8], src: [u8; 4], opacity: f32) {
    let sa = (src[3] as f32 / 255.0) * opacity;
    if sa <= 0.0 {
        return;
    }
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        return;
    }
    let inv = 1.0 / out_a;
    for k in 0..3 {
        let v = (src[k] as f32 * sa + dst[k] as f32 * da * (1.0 - sa)) * inv;
        dst[k] = v.round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Bilinear sample of a frame at normalized layer coordinates `(u, v)` with clamped edges.
fn sample(frame: &Frame, u: f32, v: f32) -> [u8; 4] {
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    if fw == 0 || fh == 0 || frame.rgba.len() != fw * fh * 4 {
        return [0, 0, 0, 0];
    }
    let fx = (u * fw as f32 - 0.5).clamp(0.0, fw.saturating_sub(1) as f32);
    let fy = (v * fh as f32 - 0.5).clamp(0.0, fh.saturating_sub(1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(fw - 1);
    let y1 = (y0 + 1).min(fh - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let at = |x: usize, y: usize| {
        let i = (y * fw + x) * 4;
        [frame.rgba[i], frame.rgba[i + 1], frame.rgba[i + 2], frame.rgba[i + 3]]
    };
    let (a, b, c, d) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    let mut out = [0u8; 4];
    for k in 0..4 {
        let top = a[k] as f32 + (b[k] as f32 - a[k] as f32) * tx;
        let bot = c[k] as f32 + (d[k] as f32 - c[k] as f32) * tx;
        out[k] = (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8;
    }
    out
}

fn draw_color(canvas: &mut Frame, rgba: [u8; 4], transform: LayerTransform, opacity: f32) {
    if opacity <= 0.0 || rgba[3] == 0 {
        return;
    }
    let w = canvas.width as usize;
    let h = canvas.height as usize;
    let Some(g) = geometry(w, h, &transform) else {
        return;
    };
    let (x0, x1, y0, y1) = (g.x0, g.x1, g.y0, g.y1);
    canvas.rgba.par_chunks_mut(w * 4).enumerate().skip(y0).take(y1 - y0).for_each(|(py, row)| {
        let dy = (py as f32 + 0.5) - g.cy;
        for px in x0..x1 {
            let dx = (px as f32 + 0.5) - g.cx;
            let lx = dx * g.cos + dy * g.sin;
            let ly = -dx * g.sin + dy * g.cos;
            let u = lx * g.inv_w + 0.5;
            let v = ly * g.inv_h + 0.5;
            if (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) {
                over(&mut row[px * 4..px * 4 + 4], rgba, opacity);
            }
        }
    });
}

fn draw_frame(canvas: &mut Frame, frame: &Frame, transform: LayerTransform, opacity: f32) {
    if opacity <= 0.0 || frame.width == 0 || frame.height == 0 || frame.rgba.len() != frame.width as usize * frame.height as usize * 4 {
        return;
    }
    let w = canvas.width as usize;
    let h = canvas.height as usize;
    if transform.is_full() && opacity >= 0.999 && frame.width == canvas.width && frame.height == canvas.height && frame.rgba.len() == canvas.rgba.len() {
        canvas.rgba.par_chunks_mut(w * 4).zip(frame.rgba.par_chunks(w * 4)).for_each(|(dst, src)| {
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                if s[3] == 255 {
                    d.copy_from_slice(s);
                } else if s[3] != 0 {
                    over(d, *s, opacity);
                }
            }
        });
        return;
    }
    let Some(g) = geometry(w, h, &transform) else {
        return;
    };
    let (x0, x1, y0, y1) = (g.x0, g.x1, g.y0, g.y1);
    canvas.rgba.par_chunks_mut(w * 4).enumerate().skip(y0).take(y1 - y0).for_each(|(py, row)| {
        let dy = (py as f32 + 0.5) - g.cy;
        for px in x0..x1 {
            let dx = (px as f32 + 0.5) - g.cx;
            let lx = dx * g.cos + dy * g.sin;
            let ly = -dx * g.sin + dy * g.cos;
            let u = lx * g.inv_w + 0.5;
            let v = ly * g.inv_h + 0.5;
            if (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) {
                over(&mut row[px * 4..px * 4 + 4], sample(frame, u, v), opacity);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(frame: &Frame, x: usize, y: usize) -> [u8; 4] {
        let i = (y * frame.width as usize + x) * 4;
        [frame.rgba[i], frame.rgba[i + 1], frame.rgba[i + 2], frame.rgba[i + 3]]
    }

    fn color_layer(rgba: [u8; 4], x: f32, y: f32, w: f32, h: f32, opacity: f32) -> LayerInput<'static> {
        LayerInput::Color { rgba, transform: LayerTransform { x, y, width: w, height: h, rotation: 0.0 }, opacity }
    }

    #[test]
    fn background_and_color_layers_follow_transform_order_and_opacity() {
        let canvas = compose(8, 8, [10, 20, 30, 255], &[]);
        assert_eq!(pixel(&canvas, 0, 0), [10, 20, 30, 255]);

        // Left half red, then right half blue on top.
        let canvas =
            compose(8, 8, [0, 0, 0, 255], &[color_layer([255, 0, 0, 255], 0.25, 0.5, 0.5, 1.0, 1.0), color_layer([0, 0, 255, 255], 0.75, 0.5, 0.5, 1.0, 1.0)]);
        assert_eq!(pixel(&canvas, 1, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&canvas, 6, 4), [0, 0, 255, 255]);

        // Half-opacity green over black gives ~128 green, opaque result.
        let canvas = compose(4, 4, [0, 0, 0, 255], &[color_layer([0, 255, 0, 255], 0.5, 0.5, 1.0, 1.0, 0.5)]);
        let p = pixel(&canvas, 1, 1);
        assert!(p[1] >= 127 && p[1] <= 128 && p[3] == 255, "{p:?}");

        // A semi-transparent colour over transparent background keeps straight colour and alpha.
        let canvas = compose(4, 4, [0, 0, 0, 0], &[color_layer([200, 100, 50, 255], 0.5, 0.5, 1.0, 1.0, 0.5)]);
        let p = pixel(&canvas, 1, 1);
        assert_eq!((p[0], p[1], p[2]), (200, 100, 50));
        assert!(p[3] >= 127 && p[3] <= 128, "{p:?}");
    }

    #[test]
    fn frame_layers_are_scaled_bilinear_and_blended() {
        let mut src = Frame { width: 2, height: 2, rgba: vec![0; 16] };
        // left column red, right column blue
        for y in 0..2 {
            for x in 0..2 {
                let i = (y * 2 + x) * 4;
                let c = if x == 0 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
                src.rgba[i..i + 4].copy_from_slice(&c);
            }
        }
        let transform = LayerTransform { x: 0.5, y: 0.5, width: 1.0, height: 1.0, rotation: 0.0 };
        let canvas = compose(8, 8, [0, 255, 0, 255], &[LayerInput::Frame { frame: &src, transform, opacity: 1.0 }]);
        assert_eq!(pixel(&canvas, 1, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&canvas, 6, 4), [0, 0, 255, 255]);
        // Placing the frame on the right quarter leaves the left side showing the green background.
        let quarter = LayerTransform { x: 0.75, y: 0.5, width: 0.5, height: 1.0, rotation: 0.0 };
        let canvas = compose(8, 8, [0, 255, 0, 255], &[LayerInput::Frame { frame: &src, transform: quarter, opacity: 1.0 }]);
        assert_eq!(pixel(&canvas, 1, 4), [0, 255, 0, 255]);
        assert_eq!(pixel(&canvas, 4, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&canvas, 7, 4), [0, 0, 255, 255]);
    }

    #[test]
    fn rotated_layers_cover_their_centre_and_leave_corners_clear() {
        let t = LayerTransform { x: 0.5, y: 0.5, width: 0.25, height: 1.0, rotation: 45.0 };
        let canvas = compose(32, 32, [0, 0, 0, 255], &[color_layer([255, 255, 255, 255], t.x, t.y, t.width, t.height, 1.0)]);
        assert_eq!(pixel(&canvas, 16, 16), [255, 255, 255, 255]);
        assert_eq!(pixel(&canvas, 2, 2), [0, 0, 0, 255]);
    }
}
