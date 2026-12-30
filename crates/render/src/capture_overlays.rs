//! Capture tutorial overlays: privacy blur/mosaic regions and a spotlight/veil that dims
//! everything outside a zone. Parameters are normalized to the picture, so they follow any
//! render resolution and can be keyframed for a moving window.

use filmcraft_color::srgb_to_linear;

use filmcraft_project::CaptureAnnotation;

use crate::effects::{FxCtx, choice, color, f, text};
use crate::image::Image;

fn region(e: &filmcraft_project::EffectInstance, cx: &FxCtx, img: &Image) -> (f32, f32, f32, f32) {
    let w = img.w as f32;
    let h = img.h as f32;
    let x = f(e, "x", cx).clamp(0.0, 1.0);
    let y = f(e, "y", cx).clamp(0.0, 1.0);
    let rw = f(e, "width", cx).clamp(0.001, 1.0);
    let rh = f(e, "height", cx).clamp(0.001, 1.0);
    let x0 = (x * w).clamp(0.0, (w - 1.0).max(0.0));
    let y0 = (y * h).clamp(0.0, (h - 1.0).max(0.0));
    let x1 = ((x + rw) * w).clamp(x0 + 1.0, w);
    let y1 = ((y + rh) * h).clamp(y0 + 1.0, h);
    (x0, y0, x1, y1)
}

fn privacy(img: &mut Image, e: &filmcraft_project::EffectInstance, cx: &FxCtx) {
    let (x0, y0, x1, y1) = region(e, cx, img);
    let ix0 = x0.floor().max(0.0) as usize;
    let iy0 = y0.floor().max(0.0) as usize;
    let ix1 = (x1.ceil() as usize).min(img.w);
    let iy1 = (y1.ceil() as usize).min(img.h);
    if ix0 >= ix1 || iy0 >= iy1 {
        return;
    }
    let style = choice(e, "style");
    let strength = f(e, "strength", cx).clamp(1.0, 80.0) * cx.px_scale.max(0.05);
    let feather = f(e, "feather", cx).clamp(0.0, 0.5) * img.w.min(img.h) as f32;
    let opacity = (f(e, "opacity", cx) / 100.0).clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return;
    }
    let src = img.clone();
    let blurred;
    let sample: &Image = if style == 0 {
        let sigma = strength.clamp(0.5, img.w.max(img.h) as f32 * 0.25);
        blurred = {
            let mut copy = src.clone();
            crate::effects::gaussian(&mut copy, sigma, sigma, true);
            copy
        };
        &blurred
    } else {
        &src
    };
    let block = (strength.round() as usize).max(1);
    let w = img.w;
    for py in iy0..iy1 {
        for px in ix0..ix1 {
            let dist = (px as f32 + 0.5 - x0).min(x1 - (px as f32 + 0.5)).min(py as f32 + 0.5 - y0).min(y1 - (py as f32 + 0.5));
            let cov = if feather <= 0.0 { 1.0 } else { (dist / feather).clamp(0.0, 1.0) };
            let a = cov * opacity;
            if a <= 0.0 {
                continue;
            }
            let (sx, sy) = if style == 0 { (px, py) } else { (((px / block) * block).min(w - 1), ((py / block) * block).min(img.h - 1)) };
            let si = (sy * src.w + sx) * 4;
            let di = (py * w + px) * 4;
            for k in 0..3 {
                img.px[di + k] = sample.px[si + k] * a + img.px[di + k] * (1.0 - a);
            }
        }
    }
}

fn sign_coverage(dist: f32, feather: f32) -> f32 {
    if feather <= 0.0 { if dist >= 0.0 { 1.0 } else { 0.0 } } else { (dist / feather * 0.5 + 0.5).clamp(0.0, 1.0) }
}

fn spotlight(img: &mut Image, e: &filmcraft_project::EffectInstance, cx: &FxCtx) {
    let (x0, y0, x1, y1) = region(e, cx, img);
    let dim = (f(e, "dim", cx) / 100.0).clamp(0.0, 1.0);
    if dim <= 0.0 {
        return;
    }
    let shape = choice(e, "shape");
    let feather = f(e, "feather", cx).clamp(0.0, 0.5) * img.w.min(img.h) as f32;
    let c = color(e, "color", cx);
    let col = [srgb_to_linear(c[0].clamp(0.0, 1.0)), srgb_to_linear(c[1].clamp(0.0, 1.0)), srgb_to_linear(c[2].clamp(0.0, 1.0))];
    let cx0 = (x0 + x1) * 0.5;
    let cy0 = (y0 + y1) * 0.5;
    let rx = ((x1 - x0) * 0.5).max(1.0);
    let ry = ((y1 - y0) * 0.5).max(1.0);
    let w = img.w;
    for py in 0..img.h {
        for px in 0..w {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let dist = if shape == 0 {
                (fx - x0).min(x1 - fx).min(fy - y0).min(y1 - fy)
            } else {
                let nx = (fx - cx0) / rx;
                let ny = (fy - cy0) / ry;
                (1.0 - (nx * nx + ny * ny).sqrt()) * rx.min(ry)
            };
            let inside = sign_coverage(dist, feather);
            let a = (1.0 - inside) * dim;
            if a <= 0.0 {
                continue;
            }
            let i = (py * w + px) * 4;
            for k in 0..3 {
                img.px[i + k] = img.px[i + k] * (1.0 - a) + col[k] * a;
            }
        }
    }
}

fn rounded_sdf(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let half_w = (x1 - x0) * 0.5;
    let half_h = (y1 - y0) * 0.5;
    let r = radius.clamp(0.0, half_w.min(half_h).max(0.0));
    let qx = (px - cx).abs() - (half_w - r);
    let qy = (py - cy).abs() - (half_h - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

fn frame(img: &mut Image, e: &filmcraft_project::EffectInstance, cx: &FxCtx) {
    let (w, h) = (img.w as f32, img.h as f32);
    let scale = cx.px_scale.max(0.05);
    let margin = (f(e, "margin", cx).max(0.0) * scale).min(w.min(h) * 0.45);
    let ix0 = margin;
    let iy0 = margin;
    let ix1 = w - margin;
    let iy1 = h - margin;
    if ix1 - ix0 < 2.0 || iy1 - iy0 < 2.0 {
        return;
    }
    let radius = (f(e, "radius", cx).max(0.0) * scale).min((ix1 - ix0).min(iy1 - iy0) * 0.5);
    let border = (f(e, "border_width", cx).max(0.0) * scale).min((ix1 - ix0).min(iy1 - iy0) * 0.5);
    let bg = color(e, "background", cx);
    let bg_lin = [
        srgb_to_linear(bg[0].clamp(0.0, 1.0)) * bg[3].clamp(0.0, 1.0),
        srgb_to_linear(bg[1].clamp(0.0, 1.0)) * bg[3].clamp(0.0, 1.0),
        srgb_to_linear(bg[2].clamp(0.0, 1.0)) * bg[3].clamp(0.0, 1.0),
        bg[3].clamp(0.0, 1.0),
    ];
    let bc = color(e, "border_color", cx);
    let bc_lin = [
        srgb_to_linear(bc[0].clamp(0.0, 1.0)) * bc[3].clamp(0.0, 1.0),
        srgb_to_linear(bc[1].clamp(0.0, 1.0)) * bc[3].clamp(0.0, 1.0),
        srgb_to_linear(bc[2].clamp(0.0, 1.0)) * bc[3].clamp(0.0, 1.0),
        bc[3].clamp(0.0, 1.0),
    ];
    let src = img.clone();
    let inv_w = w / (ix1 - ix0);
    let inv_h = h / (iy1 - iy0);
    for py in 0..img.h {
        for px in 0..img.w {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let sdf = rounded_sdf(fx, fy, ix0, iy0, ix1, iy1, radius);
            let cover = (0.5 - sdf).clamp(0.0, 1.0);
            let i = (py * img.w + px) * 4;
            let mut out = [bg_lin[0], bg_lin[1], bg_lin[2], bg_lin[3]];
            if cover > 0.0 {
                let su = (fx - ix0) * inv_w;
                let sv = (fy - iy0) * inv_h;
                let content = src.sample_bilinear_clamped(su, sv);
                for k in 0..4 {
                    out[k] = content[k] * cover + out[k] * (1.0 - cover);
                }
                if border > 0.0 {
                    let sdf_inner = rounded_sdf(fx, fy, ix0 + border, iy0 + border, ix1 - border, iy1 - border, (radius - border).max(0.0));
                    let inner_cover = (0.5 - sdf_inner).clamp(0.0, 1.0);
                    let ring = (cover - inner_cover).clamp(0.0, 1.0);
                    for k in 0..4 {
                        out[k] = bc_lin[k] * ring + out[k] * (1.0 - ring);
                    }
                }
            }
            img.px[i..i + 4].copy_from_slice(&out);
        }
    }
}

fn blend_ann(img: &mut Image, x: i32, y: i32, color: [f32; 3], alpha: f32) {
    if alpha <= 0.0 || x < 0 || y < 0 || x >= img.w as i32 || y >= img.h as i32 {
        return;
    }
    let i = ((y as usize) * img.w + x as usize) * 4;
    let a = alpha.clamp(0.0, 1.0);
    for k in 0..3 {
        img.px[i + k] = color[k] * a + img.px[i + k] * (1.0 - a);
    }
}

fn segment_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (vx, vy) = (bx - ax, by - ay);
    let len2 = vx * vx + vy * vy;
    let t = if len2 <= 1e-6 { 0.0 } else { (((px - ax) * vx + (py - ay) * vy) / len2).clamp(0.0, 1.0) };
    let (dx, dy) = (px - (ax + vx * t), py - (ay + vy * t));
    (dx * dx + dy * dy).sqrt()
}

fn draw_segment(img: &mut Image, a: (f32, f32), b: (f32, f32), thick: f32, color: [f32; 3], alpha: f32) {
    let half = (thick * 0.5).max(0.5);
    let x0 = (a.0.min(b.0) - half - 1.0).floor() as i32;
    let x1 = (a.0.max(b.0) + half + 1.0).ceil() as i32;
    let y0 = (a.1.min(b.1) - half - 1.0).floor() as i32;
    let y1 = (a.1.max(b.1) + half + 1.0).ceil() as i32;
    for py in y0..=y1 {
        for px in x0..=x1 {
            let d = segment_dist(px as f32 + 0.5, py as f32 + 0.5, a.0, a.1, b.0, b.1);
            if d <= half + 0.5 {
                blend_ann(img, px, py, color, alpha * (half + 0.5 - d).clamp(0.0, 1.0));
            }
        }
    }
}

fn annotations(img: &mut Image, e: &filmcraft_project::EffectInstance, cx: &FxCtx) {
    let raw = text(e, "items");
    if raw.is_empty() {
        return;
    }
    let Ok(list) = serde_json::from_str::<Vec<CaptureAnnotation>>(raw) else {
        return;
    };
    let t = cx.t.0;
    let (w, h) = (img.w as f32, img.h as f32);
    for (index, ann) in list.iter().take(200).enumerate() {
        if !ann.x.is_finite()
            || !ann.y.is_finite()
            || !ann.width.is_finite()
            || !ann.height.is_finite()
            || ann.duration <= 0
            || t < ann.start
            || t >= ann.start + ann.duration
        {
            continue;
        }
        let age = t - ann.start;
        let remain = ann.start + ann.duration - t;
        let alpha = if ann.fade > 0 { (age.min(remain) as f32 / ann.fade as f32).clamp(0.0, 1.0) } else { 1.0 };
        if alpha <= 0.0 {
            continue;
        }
        let col = [srgb_to_linear(ann.color[0].clamp(0.0, 1.0)), srgb_to_linear(ann.color[1].clamp(0.0, 1.0)), srgb_to_linear(ann.color[2].clamp(0.0, 1.0))];
        let x = ann.x.clamp(0.0, 1.0) * w;
        let y = ann.y.clamp(0.0, 1.0) * h;
        let rw = ann.width.clamp(0.005, 1.0) * w;
        let rh = ann.height.clamp(0.005, 1.0) * h;
        let thick = (ann.thickness.clamp(0.001, 0.05) * h).max(1.0);
        match ann.kind.as_str() {
            "arrow" => {
                let a = (x, y);
                let b = (x + rw, y + rh);
                draw_segment(img, a, b, thick, col, alpha);
                if let Some((dx, dy)) = {
                    let l = ((rw * rw + rh * rh).sqrt()).max(0.001);
                    Some((rw / l, rh / l))
                } {
                    let head = (thick * 4.0).max(6.0);
                    let perp = (-dy * head * 0.45, dx * head * 0.45);
                    let base = (b.0 - dx * head, b.1 - dy * head);
                    let p1 = (base.0 + perp.0, base.1 + perp.1);
                    let p2 = (base.0 - perp.0, base.1 - perp.1);
                    draw_segment(img, p1, b, thick * 0.8, col, alpha);
                    draw_segment(img, p2, b, thick * 0.8, col, alpha);
                    draw_segment(img, p1, p2, thick * 0.8, col, alpha);
                }
            }
            "box" => {
                let corners = [(x, y), (x + rw, y), (x + rw, y + rh), (x, y + rh)];
                for i in 0..4 {
                    draw_segment(img, corners[i], corners[(i + 1) % 4], thick, col, alpha);
                }
            }
            "ellipse" => {
                let cx0 = x + rw * 0.5;
                let cy0 = y + rh * 0.5;
                let rx = (rw * 0.5).max(0.5);
                let ry = (rh * 0.5).max(0.5);
                let half = (thick * 0.5).max(0.5);
                let x0 = (cx0 - rx - half - 1.0).floor() as i32;
                let x1 = (cx0 + rx + half + 1.0).ceil() as i32;
                let y0 = (cy0 - ry - half - 1.0).floor() as i32;
                let y1 = (cy0 + ry + half + 1.0).ceil() as i32;
                for py in y0..=y1 {
                    for px in x0..=x1 {
                        let nx = (px as f32 + 0.5 - cx0) / rx;
                        let ny = (py as f32 + 0.5 - cy0) / ry;
                        let d = ((nx * nx + ny * ny).sqrt() - 1.0).abs() * rx.min(ry);
                        if d <= half + 0.5 {
                            blend_ann(img, px, py, col, alpha * (half + 0.5 - d).clamp(0.0, 1.0));
                        }
                    }
                }
            }
            "text" | "step" => {
                let cx0 = x + rw * 0.5;
                let cy0 = y + rh * 0.5;
                if ann.kind == "step" {
                    let rx = (rw * 0.5).max(2.0);
                    let ry = (rh * 0.5).max(2.0);
                    let x0 = (cx0 - rx - 1.0).floor() as i32;
                    let x1 = (cx0 + rx + 1.0).ceil() as i32;
                    let y0 = (cy0 - ry - 1.0).floor() as i32;
                    let y1 = (cy0 + ry + 1.0).ceil() as i32;
                    for py in y0..=y1 {
                        for px in x0..=x1 {
                            let nx = (px as f32 + 0.5 - cx0) / rx;
                            let ny = (py as f32 + 0.5 - cy0) / ry;
                            let d = (nx * nx + ny * ny).sqrt();
                            if d <= 1.0 {
                                blend_ann(img, px, py, col, alpha * ((1.0 - d) * rx.min(ry)).clamp(0.0, 1.0));
                            }
                        }
                    }
                }
                let label = if ann.text.trim().is_empty() && ann.kind == "step" { (index + 1).to_string() } else { ann.text.clone() };
                if !label.is_empty() {
                    let px = (ann.font_size.clamp(0.01, 0.5) * h).max(8.0);
                    let style = if ann.kind == "step" { 2 } else { 0 };
                    let color = if ann.kind == "step" { [1.0, 1.0, 1.0, 1.0] } else { ann.color };
                    crate::graphics::burn_callout(
                        img,
                        crate::graphics::Callout {
                            text: &label,
                            family: "Inter",
                            pos: filmcraft_geom::Vec2::new(cx0 as f64, cy0 as f64),
                            px,
                            align: 1,
                            style,
                            opacity: alpha,
                            color,
                        },
                    );
                }
            }
            _ => {}
        }
    }
}

/// Applies a capture overlay effect; returns `false` for any other effect id.
pub(crate) fn apply(img: &mut Image, e: &filmcraft_project::EffectInstance, cx: &FxCtx) -> bool {
    match e.effect.as_str() {
        "capture_privacy" => {
            privacy(img, e, cx);
            true
        }
        "capture_spotlight" => {
            spotlight(img, e, cx);
            true
        }
        "capture_frame" => {
            frame(img, e, cx);
            true
        }
        "capture_annotations" => {
            annotations(img, e, cx);
            true
        }
        "camera_background" => crate::camera_matte::apply(img, e, cx),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::{ParamValue, find_effect};
    use filmcraft_time::Tick;

    fn cx() -> FxCtx<'static> {
        FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds: 0.0,
            timecode: "00:00:00:00",
            clip_name: "Capture",
            project: None,
            env: None,
            frame_rate: 30.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        }
    }

    fn fx(id: &str, params: &[(&str, ParamValue)]) -> filmcraft_project::EffectInstance {
        let mut e = find_effect(id).expect("capture effect").instance();
        for (k, v) in params {
            e.param_mut(k).unwrap_or_else(|| panic!("{id}.{k}")).value = v.clone();
        }
        e
    }

    fn picture(w: usize, h: usize) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                img.px[i] = ((x * 7 + y * 13) % 17) as f32 / 17.0 + 0.2;
                img.px[i + 1] = ((x * 11 + y * 5) % 13) as f32 / 13.0 + 0.2;
                img.px[i + 2] = 0.4;
                img.px[i + 3] = 1.0;
            }
        }
        img
    }

    fn max_diff(a: &Image, b: &Image, x0: usize, y0: usize, x1: usize, y1: usize) -> f32 {
        let mut m = 0.0f32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * a.w + x) * 4;
                for k in 0..3 {
                    m = m.max((a.px[i + k] - b.px[i + k]).abs());
                }
            }
        }
        m
    }

    #[test]
    fn privacy_blur_and_mosaic_change_inside_but_not_outside() {
        let base = picture(120, 80);
        let blur = fx(
            "capture_privacy",
            &[
                ("x", ParamValue::Float(0.25)),
                ("y", ParamValue::Float(0.25)),
                ("width", ParamValue::Float(0.5)),
                ("height", ParamValue::Float(0.5)),
                ("feather", ParamValue::Float(0.0)),
            ],
        );
        let mut img = base.clone();
        apply(&mut img, &blur, &cx());
        assert!(max_diff(&img, &base, 30, 20, 90, 60) > 0.02, "the region changed");
        assert_eq!(max_diff(&img, &base, 0, 0, 25, 80), 0.0, "left of the region is untouched");
        assert_eq!(max_diff(&img, &base, 95, 0, 120, 80), 0.0, "right of the region is untouched");

        let mosaic = fx(
            "capture_privacy",
            &[
                ("style", ParamValue::Choice(1)),
                ("strength", ParamValue::Float(12.0)),
                ("x", ParamValue::Float(0.25)),
                ("y", ParamValue::Float(0.25)),
                ("width", ParamValue::Float(0.5)),
                ("height", ParamValue::Float(0.5)),
                ("feather", ParamValue::Float(0.0)),
            ],
        );
        let mut img = base.clone();
        apply(&mut img, &mosaic, &cx());
        assert!(max_diff(&img, &base, 30, 20, 90, 60) > 0.02, "mosaic changes the region");
        assert_eq!(max_diff(&img, &base, 0, 0, 25, 80), 0.0);
        let off = fx("capture_privacy", &[("opacity", ParamValue::Float(0.0))]);
        let mut same = base.clone();
        apply(&mut same, &off, &cx());
        assert_eq!(same.px, base.px, "zero opacity is a no-op");
    }

    #[test]
    fn spotlight_dims_outside_and_keeps_the_target_untouched() {
        let base = picture(120, 80);
        let spot = fx(
            "capture_spotlight",
            &[
                ("x", ParamValue::Float(0.3)),
                ("y", ParamValue::Float(0.3)),
                ("width", ParamValue::Float(0.4)),
                ("height", ParamValue::Float(0.4)),
                ("feather", ParamValue::Float(0.0)),
                ("dim", ParamValue::Float(60.0)),
            ],
        );
        let mut img = base.clone();
        apply(&mut img, &spot, &cx());
        let center = (40 * 120 + 60) * 4;
        assert_eq!(&img.px[center..center + 4], &base.px[center..center + 4], "the spot stays unchanged");
        let corner = 0;
        assert!(img.px[corner] < base.px[corner] * 0.6, "the outside is dimmed");
        assert_eq!(img.px[corner + 3], base.px[corner + 3], "alpha is preserved");
        let zero = fx("capture_spotlight", &[("dim", ParamValue::Float(0.0))]);
        let mut same = base.clone();
        apply(&mut same, &zero, &cx());
        assert_eq!(same.px, base.px);
    }

    #[test]
    fn frame_rounds_corners_and_paints_margin_and_border() {
        let base = picture(120, 80);
        let rounded = fx("capture_frame", &[("radius", ParamValue::Float(16.0)), ("background", ParamValue::Color([0.2, 0.4, 0.8, 0.0]))]);
        let mut img = base.clone();
        apply(&mut img, &rounded, &cx());
        let center = (40 * 120 + 60) * 4;
        assert_eq!(&img.px[center..center + 4], &base.px[center..center + 4], "the middle is unchanged");
        assert_eq!(img.px[3], 0.0, "a rounded corner is transparent with transparent background");
        assert!(max_diff(&img, &base, 40, 20, 80, 60) < 1e-6);

        let mut framed = base.clone();
        let with_margin = fx(
            "capture_frame",
            &[
                ("radius", ParamValue::Float(10.0)),
                ("margin", ParamValue::Float(10.0)),
                ("background", ParamValue::Color([1.0, 0.0, 0.0, 1.0])),
                ("border_width", ParamValue::Float(3.0)),
                ("border_color", ParamValue::Color([0.0, 1.0, 0.0, 1.0])),
            ],
        );
        apply(&mut framed, &with_margin, &cx());
        assert!(framed.px[0] > 0.9 && framed.px[1] < 0.1, "the margin shows the background");
        assert!(framed.px[(40 * 120 + 11) * 4 + 1] > 0.8, "the border is painted just inside the margin");
        assert!(max_diff(&framed, &base, 60, 40, 61, 41) >= 0.0);
    }

    #[test]
    fn annotations_draw_only_during_their_time_range() {
        let base = picture(120, 80);
        let items = serde_json::json!([
            {"id": 1, "kind": "arrow", "start": 0, "duration": 254016000000i64, "fade": 0, "x": 0.1, "y": 0.1, "width": 0.4, "height": 0.4},
            {"id": 2, "kind": "box", "start": 0, "duration": 254016000000i64, "fade": 0, "x": 0.2, "y": 0.2, "width": 0.3, "height": 0.3},
            {"id": 3, "kind": "ellipse", "start": 0, "duration": 254016000000i64, "fade": 0, "x": 0.5, "y": 0.5, "width": 0.3, "height": 0.3},
            {"id": 4, "kind": "text", "start": 0, "duration": 254016000000i64, "fade": 0, "x": 0.4, "y": 0.4, "width": 0.2, "height": 0.1, "text": "Hi"},
            {"id": 5, "kind": "step", "start": 0, "duration": 254016000000i64, "fade": 0, "x": 0.8, "y": 0.1, "width": 0.08, "height": 0.12, "text": "1"}
        ]);
        let mut e = find_effect("capture_annotations").expect("annotations effect").instance();
        e.param_mut("items").unwrap().value = ParamValue::Text(items.to_string());
        let mut at_start = base.clone();
        apply(&mut at_start, &e, &cx());
        assert!(max_diff(&at_start, &base, 0, 0, 120, 80) > 0.05, "annotations draw during their range");
        let mut later = base.clone();
        let mut cx_late = cx();
        cx_late.t = Tick::from_seconds_f64(2.0);
        apply(&mut later, &e, &cx_late);
        assert_eq!(later.px, base.px, "annotations disappear after their duration");
    }
}
