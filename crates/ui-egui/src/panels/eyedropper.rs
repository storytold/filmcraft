//! The Program monitor's eyedropper: it samples the half-scale, effect-off frame.

use craft::color_ui::ui::{EyedropperOptions, EyedropperTool, SampleSize};
use craft::theme::Srgba;
use craft_ui::canvas::CanvasTool;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Rgba, Target};
use crate::state::Eyedropper;

const EYEDROPPER_SCALE: f32 = 0.5;

/// The armed eyedropper's state (`app.eyedropper`).
#[derive(Default)]
pub struct EyedropperSession {
    tool: Option<EyedropperTool<'static>>,
    frame: Arc<Mutex<Option<SamplingFrame>>>,
    missing: Arc<AtomicBool>,
    pub(crate) focus: bool,
}

struct SamplingFrame {
    image: Option<Arc<Rgba>>,
    width: f64,
    height: f64,
}

/// Arm the tool for a colour parameter.
pub fn arm(app: &mut FilmcraftApp, target: Eyedropper) {
    let mut session = EyedropperSession::default();
    let frame = Arc::clone(&session.frame);
    let missing = Arc::clone(&session.missing);
    let mut options = EyedropperOptions::default();
    options.size = SampleSize::Avg5;
    options.show_ring = true;
    session.tool = Some(
        EyedropperTool::new(options, move |point, _, _| {
            let slot = frame.lock().ok()?;
            let Some(frame) = slot.as_ref() else {
                missing.store(true, Ordering::Relaxed);
                return None;
            };
            if !point[0].is_finite() || !point[1].is_finite() || point[0] < 0.0 || point[1] < 0.0 || point[0] >= frame.width || point[1] >= frame.height {
                return None;
            }
            let Some(image) = frame.image.as_ref() else {
                missing.store(true, Ordering::Relaxed);
                return None;
            };
            let rgb = sample_rgb(image, ((point[0] / frame.width) as f32, (point[1] / frame.height) as f32))?;
            let [r, g, b, _] = eyedropper_value(rgb);
            Some(Srgba::rgb(r, g, b))
        })
        .crosshair()
        // Production's eyedropper ended on Escape.
        .escape_dismisses(),
    );
    session.focus = true;
    app.ui.eyedropper = Some(target);
    app.eyedropper = session;
}

/// Request the sampling frame while the eyedropper is armed.
pub fn prepare(app: &mut FilmcraftApp) {
    if let Ok(mut slot) = app.eyedropper.frame.lock() {
        *slot = None;
    }
    let Some(armed) = app.ui.eyedropper.as_ref() else { return };
    let Some(seq) = app.session.state.active_sequence else { return };
    let Some(sequence) = app.session.active_sequence() else { return };
    let rate = sequence.settings.frame_rate;
    // the canvas's document is in square pixels
    let width = f64::from(sequence.settings.width) * crate::panels::monitor_view::pixel_aspect(app, crate::panels::monitor::Which::Program);
    let height = f64::from(sequence.settings.height);
    let frame = rate.frame_at(app.session.playhead());
    let revision = app.session.revision ^ 0x5eed_d70b_0000_0000 ^ armed.clip.rotate_left(17) ^ armed.effect as u64;
    let key = FrameKey { target: Target::Sequence(seq), frame, size: (EYEDROPPER_SCALE * 1000.0) as u32, revision, draft: false };
    // the sampling project is copied once: later passes find the frame in the cache
    if app.frames.get(&key).is_none() {
        let mut project = (*app.session.project).clone();
        if let Some(effect) = project
            .sequence_mut(seq)
            .and_then(|q| q.find_item_mut(filmcraft_project::ClipId(armed.clip)))
            .and_then(|(_, item)| item.effects.get_mut(armed.effect))
        {
            effect.enabled = false;
        }
        app.frames.request(key, rate.tick_of(frame), EYEDROPPER_SCALE, &Arc::new(project), 0);
    }
    if let Ok(mut slot) = app.eyedropper.frame.lock() {
        *slot = Some(SamplingFrame { image: app.frames.get(&key), width, height });
    }
}

/// The framework eyedropper tool while armed.
pub fn tool(app: &mut FilmcraftApp) -> Option<&mut dyn CanvasTool> {
    app.eyedropper.tool.as_mut().map(|tool| tool as &mut dyn CanvasTool)
}

/// Disarm the tool: clear the armed parameter and the session.
pub fn disarm(app: &mut FilmcraftApp) {
    app.ui.eyedropper = None;
    app.eyedropper = EyedropperSession::default();
}

/// Clear the armed state and the slot after a pick or a dismissal.
pub fn finish(app: &mut FilmcraftApp) {
    let Some(tool) = app.eyedropper.tool.as_mut() else { return };
    let cancelled = tool.cancelled();
    let pick = tool.take();
    if cancelled {
        disarm(app);
    } else if let Some(pick) = pick {
        if let Some(armed) = app.ui.eyedropper.take() {
            let color = pick.color;
            let rgb = [color.r, color.g, color.b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
            let mut params = json!({"clip": armed.clip, "effect": armed.effect, "param": armed.param, "value": eyedropper_value(rgb)});
            if let Some(mask) = armed.mask {
                params["mask"] = json!(mask);
            }
            if let Err(error) = app.session.execute("effects.setParam", params) {
                app.ui.status = error.to_string();
            }
        }
        app.eyedropper = EyedropperSession::default();
    } else if app.eyedropper.missing.swap(false, Ordering::Relaxed) {
        app.ui.status = tl!("Eyedropper: no picture to sample").to_string();
    }
}

/// The encoded colour parameter value for a sampled pixel.
pub(crate) fn eyedropper_value(rgb: [u8; 3]) -> [f32; 4] {
    [f32::from(rgb[0]) / 255.0, f32::from(rgb[1]) / 255.0, f32::from(rgb[2]) / 255.0, 1.0]
}

/// Average the 5×5 pixels around a normalized point in a frame.
pub(crate) fn sample_rgb(img: &crate::frames::Rgba, uv: (f32, f32)) -> Option<[u8; 3]> {
    if img.w == 0 || img.h == 0 || img.px.len() < img.w.saturating_mul(img.h).saturating_mul(4) {
        return None;
    }
    let cx = ((uv.0 * img.w as f32) as usize).min(img.w - 1);
    let cy = ((uv.1 * img.h as f32) as usize).min(img.h - 1);
    let (mut sum, mut n) = ([0u32; 3], 0u32);
    for y in cy.saturating_sub(2)..=(cy + 2).min(img.h - 1) {
        for x in cx.saturating_sub(2)..=(cx + 2).min(img.w - 1) {
            let i = (y * img.w + x) * 4;
            for (c, s) in sum.iter_mut().enumerate() {
                *s += u32::from(*img.px.get(i + c)?);
            }
            n += 1;
        }
    }
    let avg = |c: usize| u8::try_from(sum[c].checked_div(n)?).ok();
    Some([avg(0)?, avg(1)?, avg(2)?])
}

#[cfg(test)]
mod tests {
    use super::{eyedropper_value, sample_rgb};
    use crate::frames::Rgba;

    fn flat(w: usize, h: usize, rgba: [u8; 4]) -> Rgba {
        Rgba { w, h, px: rgba.iter().copied().cycle().take(w * h * 4).collect() }
    }

    #[test]
    fn the_eyedropper_stores_the_colour_it_samples() {
        let v = eyedropper_value([0x1e, 0xb4, 0x3c]);
        assert_eq!(filmcraft_color::to_hex(v), "#1eb43c");
        assert_eq!(v[3], 1.0);
    }

    #[test]
    fn eyedropper_averages_the_pixels_around_the_point() {
        let mut img = flat(8, 8, [0, 200, 0, 255]);
        img.px[(4 * 8 + 5) * 4 + 1] = 0;
        assert_eq!(sample_rgb(&img, (0.5, 0.5)), Some([0, 192, 0]));
    }
}
