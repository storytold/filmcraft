//! Camera background effect (`camera_background`): reads the per-frame person matte sidecar
//! `<camera movie>.matte` written beside a capture's camera film and either blurs or replaces the
//! background while keeping the subject (the matte's bright area) untouched.
//!
//! Sidecar format (little endian): magic `FCMT`, u8 version 1, u32 width, u32 height, u32 fps,
//! then one `width × height` byte per camera frame (255 subject, 0 background), in frame order.
//! A missing or damaged sidecar leaves the picture unchanged instead of failing the render.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use filmcraft_color::{linear_to_srgb, srgb_to_linear};

use crate::effects::{FxCtx, choice, color, f};
use crate::image::Image;

const MAGIC: &[u8; 4] = b"FCMT";
const HEADER_LEN: usize = 4 + 1 + 4 + 4 + 4;
const CACHE_MAX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone)]
struct MatteFile {
    width: usize,
    height: usize,
    fps: f64,
    frames: Vec<u8>,
}

static CACHE: LazyLock<Mutex<HashMap<String, (u64, usize, Option<std::sync::Arc<MatteFile>>)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn parse_sidecar(bytes: &[u8]) -> Option<MatteFile> {
    if bytes.len() < HEADER_LEN || &bytes[0..4] != MAGIC || bytes[4] != 1 {
        return None;
    }
    let u32_at = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
    let width = u32_at(5);
    let height = u32_at(9);
    let fps = u32_at(13).max(1);
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return None;
    }
    let frame_len = width.checked_mul(height)?;
    let body = &bytes[HEADER_LEN..];
    let frames = body.len() / frame_len;
    if frames == 0 {
        return None;
    }
    Some(MatteFile { width, height, fps: fps as f64, frames: body[..frames * frame_len].to_vec() })
}

fn load(path: &str) -> Option<std::sync::Arc<MatteFile>> {
    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len() as usize;
    let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(cache) = CACHE.lock()
        && let Some((m, l, parsed)) = cache.get(path)
        && *m == modified
        && *l == len
    {
        return parsed.clone();
    }
    let bytes = std::fs::read(path).ok()?;
    let parsed = parse_sidecar(&bytes).map(std::sync::Arc::new);
    if let Ok(mut cache) = CACHE.lock() {
        let total: usize = cache.values().filter_map(|(_, _, p)| p.as_ref().map(|p| p.frames.len())).sum();
        if total + parsed.as_ref().map_or(0, |p| p.frames.len()) > CACHE_MAX_BYTES {
            cache.clear();
        }
        cache.insert(path.to_string(), (modified, len, parsed.clone()));
    }
    parsed
}

fn blur(image: &Image, radius: f32) -> Image {
    let r = radius.round().clamp(0.0, 64.0) as usize;
    if r == 0 {
        return image.clone();
    }
    let w = image.w;
    let h = image.h;
    let mut tmp = vec![0.0f32; image.px.len()];
    let mut out = vec![0.0f32; image.px.len()];
    let window = (2 * r + 1) as f32;
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0.0f32; 4];
            let x0 = x.saturating_sub(r);
            let x1 = (x + r + 1).min(w);
            for sx in x0..x1 {
                let i = (y * w + sx) * 4;
                for k in 0..4 {
                    sum[k] += image.px[i + k];
                }
            }
            let i = (y * w + x) * 4;
            for k in 0..4 {
                tmp[i + k] = sum[k] / window;
            }
        }
    }
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0.0f32; 4];
            let y0 = y.saturating_sub(r);
            let y1 = (y + r + 1).min(h);
            for sy in y0..y1 {
                let i = (sy * w + x) * 4;
                for k in 0..4 {
                    sum[k] += tmp[i + k];
                }
            }
            let i = (y * w + x) * 4;
            for k in 0..4 {
                out[i + k] = sum[k] / window;
            }
        }
    }
    Image { w, h, px: out }
}

/// Applies `camera_background`; returns `false` for another effect or when no matte is available
/// (the layer stays as it is).
pub(crate) fn apply(img: &mut Image, e: &filmcraft_project::EffectInstance, cx: &FxCtx) -> bool {
    if e.effect != "camera_background" {
        return false;
    }
    let mode = choice(e, "mode");
    if mode == 2 {
        return true;
    }
    let Some(base) = cx.env.and_then(|env| env.media_path()) else {
        return true;
    };
    let Some(matte) = load(&format!("{base}.matte")) else {
        return true;
    };
    let frame_count = matte.frames.len() / (matte.width * matte.height).max(1);
    if frame_count == 0 {
        return true;
    }
    let index = ((cx.t.seconds() * matte.fps).round().max(0.0) as usize).min(frame_count - 1);
    let frame = &matte.frames[index * matte.width * matte.height..(index + 1) * matte.width * matte.height];
    let feather = (f(e, "edge_feather", cx) / 100.0).clamp(0.0, 0.5);
    let shrink = f(e, "shrink", cx) / 100.0;
    let w = img.w;
    let h = img.h;
    let background = match mode {
        0 => blur(img, f(e, "blur_strength", cx) * cx.px_scale),
        _ => {
            let c = color(e, "background_color", cx);
            let lin = [
                srgb_to_linear(c[0].clamp(0.0, 1.0)) * c[3].clamp(0.0, 1.0),
                srgb_to_linear(c[1].clamp(0.0, 1.0)) * c[3].clamp(0.0, 1.0),
                srgb_to_linear(c[2].clamp(0.0, 1.0)) * c[3].clamp(0.0, 1.0),
                c[3].clamp(0.0, 1.0),
            ];
            Image { w, h, px: lin.iter().copied().cycle().take(w * h * 4).collect() }
        }
    };
    let src = img.clone();
    let mw = matte.width as f32;
    let mh = matte.height as f32;
    let sample = |u: f32, v: f32| -> f32 {
        let x = (u.clamp(0.0, 1.0) * mw - 0.5).clamp(0.0, mw - 1.0);
        let y = (v.clamp(0.0, 1.0) * mh - 0.5).clamp(0.0, mh - 1.0);
        let x0 = x.floor() as usize;
        let y0 = y.floor() as usize;
        let x1 = (x0 + 1).min(matte.width - 1);
        let y1 = (y0 + 1).min(matte.height - 1);
        let tx = x - x0 as f32;
        let ty = y - y0 as f32;
        let at = |xx: usize, yy: usize| f32::from(frame[yy * matte.width + xx]) / 255.0;
        let top = at(x0, y0) * (1.0 - tx) + at(x1, y0) * tx;
        let bottom = at(x0, y1) * (1.0 - tx) + at(x1, y1) * tx;
        top * (1.0 - ty) + bottom * ty
    };
    let edge = |m: f32| -> f32 {
        let shifted = if shrink >= 0.0 { (m - shrink).clamp(0.0, 1.0) } else { (m + (-shrink) * (1.0 - m)).clamp(0.0, 1.0) };
        if feather <= 1e-4 { if shifted >= 0.5 { 1.0 } else { 0.0 } } else { ((shifted - 0.5) / feather + 0.5).clamp(0.0, 1.0) }
    };
    for py in 0..h {
        for px in 0..w {
            let m = edge(sample((px as f32 + 0.5) / w as f32, (py as f32 + 0.5) / h as f32));
            let i = (py * w + px) * 4;
            for k in 0..3 {
                img.px[i + k] = src.px[i + k] * m + background.px[i + k] * (1.0 - m);
            }
            img.px[i + 3] = src.px[i + 3] * m + background.px[i + 3] * (1.0 - m);
        }
    }
    let _ = linear_to_srgb(0.0);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::FxCtx;
    use crate::vfx::tests_support::TestEnv;
    use filmcraft_project::{ParamValue, find_effect};
    use filmcraft_time::Tick;

    fn header(width: u32, height: u32, fps: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN);
        out.extend_from_slice(MAGIC);
        out.push(1);
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.extend_from_slice(&fps.to_le_bytes());
        out
    }

    fn picture(w: usize, h: usize) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let bg = if x < w / 4 { 0.1 } else { 0.8 };
                img.px[i] = bg;
                img.px[i + 1] = 0.4;
                img.px[i + 2] = 0.2;
                img.px[i + 3] = 1.0;
            }
        }
        img
    }

    fn effect(mode: u32) -> filmcraft_project::EffectInstance {
        let mut e = find_effect("camera_background").expect("camera_background").instance();
        e.effect = "camera_background".into();
        e.param_mut("mode").unwrap().value = ParamValue::Choice(mode);
        e.param_mut("blur_strength").unwrap().value = ParamValue::Float(8.0);
        e.param_mut("edge_feather").unwrap().value = ParamValue::Float(10.0);
        e
    }

    #[test]
    fn matte_sidecar_replaces_or_blurs_the_background_and_keeps_the_subject() {
        let dir = std::env::temp_dir().join(format!("filmcraft-matte-render-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("Camera 1.mov");
        let matte_path = format!("{}.matte", base.to_string_lossy());
        let (w, h) = (64u32, 64u32);
        let mut bytes = header(w, h, 10);
        let mut frame = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let d = (((x as f32 - 31.5).powi(2) + (y as f32 - 31.5).powi(2)).sqrt()) / 20.0;
                frame[(y * w + x) as usize] = ((1.1 - d) * 255.0).clamp(0.0, 255.0) as u8;
            }
        }
        bytes.extend_from_slice(&frame);
        std::fs::write(&matte_path, &bytes).unwrap();

        let base_img = picture(64, 64);
        let env = TestEnv { path: base.to_string_lossy().into_owned() };
        let cx = FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds: 0.0,
            timecode: "",
            clip_name: "",
            project: None,
            env: Some(&env),
            frame_rate: 10.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        };
        let mut removed = base_img.clone();
        assert!(apply(&mut removed, &effect(1), &cx));
        // Far outside the matte becomes the background colour; centre stays near the source.
        let corner = (2 * 64 + 2) * 4;
        assert!(removed.px[corner] < 0.05, "corner replaced: {}", removed.px[corner]);
        let center = (32 * 64 + 32) * 4;
        assert!((removed.px[center] - base_img.px[center]).abs() < 0.05, "subject preserved");
        let mut blurred = base_img.clone();
        assert!(apply(&mut blurred, &effect(0), &cx));
        assert!((blurred.px[center] - base_img.px[center]).abs() < 0.05, "subject preserved while blurred");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_damaged_matte_leaves_the_picture_unchanged() {
        let base_img = picture(16, 16);
        let dir = std::env::temp_dir().join(format!("filmcraft-matte-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("Camera 9.mov");
        std::fs::write(format!("{}.matte", base.to_string_lossy()), b"not a matte").unwrap();
        let env = TestEnv { path: base.to_string_lossy().into_owned() };
        let cx = FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds: 0.0,
            timecode: "",
            clip_name: "",
            project: None,
            env: Some(&env),
            frame_rate: 10.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        };
        let mut img = base_img.clone();
        assert!(apply(&mut img, &effect(0), &cx));
        assert_eq!(img.px, base_img.px);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
