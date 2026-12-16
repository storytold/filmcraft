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
/// The frame server view of the sampling frame: a picture of its own, so its request and the Program monitor's frame
/// of the same target and size don't replace each other in the queue.
const SAMPLING_VIEW: u32 = 0x00ed_d70b;

/// The armed eyedropper's state (`app.eyedropper`).
#[derive(Default)]
pub struct EyedropperSession {
    tool: Option<EyedropperTool<'static>>,
    frame: Arc<Mutex<Option<SamplingFrame>>>,
    missing: Arc<AtomicBool>,
    /// A click that came before its frame was ready: the point and the frame it waits for.
    waiting: Arc<Mutex<Option<([f64; 2], FrameKey)>>>,
    /// The effect-off project of the sampling frame asked for, kept while that frame is not ready.
    snapshot: Option<(FrameKey, Arc<filmcraft_project::Project>)>,
    /// The armed clip's effects when the tool was armed: a pick writes only while they are the same, so an effect
    /// that moved into the armed slot is not the one that gets the colour.
    effects: Option<Vec<String>>,
    /// macOS native full-screen magnifier (`NSColorSampler`): works anywhere on any display with zero decode wait.
    #[cfg(target_os = "macos")]
    screen: Option<filmcraft_platform::screen_sampler::ScreenSampler>,
    pub(crate) focus: bool,
}

struct SamplingFrame {
    key: FrameKey,
    image: Option<Arc<Rgba>>,
    width: f64,
    height: f64,
}

/// The names of the effects on `clip` in the active sequence, in order.
fn effects_of(app: &FilmcraftApp, clip: u64) -> Option<Vec<String>> {
    let (_, item) = app.session.active_sequence()?.find_item(filmcraft_project::ClipId(clip))?;
    Some(item.effects.iter().map(|e| e.effect.clone()).collect())
}

/// Arm the tool for a colour parameter.
pub fn arm(app: &mut FilmcraftApp, target: Eyedropper) {
    let mut session = EyedropperSession { effects: effects_of(app, target.clip), ..Default::default() };
    let frame = Arc::clone(&session.frame);
    let missing = Arc::clone(&session.missing);
    let waiting = Arc::clone(&session.waiting);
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
                // the frame is still being made: the click waits for it (`prepare` completes it)
                if let Ok(mut waiting) = waiting.lock() {
                    *waiting = Some(([point[0] / frame.width, point[1] / frame.height], frame.key));
                }
                return None;
            };
            if let Ok(mut waiting) = waiting.lock() {
                *waiting = None;
            }
            let rgb = sample_rgb(image, ((point[0] / frame.width) as f32, (point[1] / frame.height) as f32))?;
            let [r, g, b, _] = eyedropper_value(rgb);
            Some(Srgba::rgb(r, g, b))
        })
        .crosshair()
        // Production's eyedropper ended on Escape.
        .escape_dismisses(),
    );
    session.focus = true;
    // On macOS, launch the native system colour magnifier (`NSColorSampler`) for interactive picks so the
    // user can sample anywhere on screen (Program, Source, reference images, browser) immediately with no
    // screen-recording permission or frame-decode delay. Skip during synthetic control passes so automated
    // `ui.click` tests continue to sample the Program canvas directly.
    #[cfg(target_os = "macos")]
    if !app.synthetic_pass {
        session.screen = filmcraft_platform::screen_sampler::start();
    }
    app.ui.eyedropper = Some(target);
    app.eyedropper = session;
}

/// Poll an active native screen colour sampler (`NSColorSampler`) each frame and apply the picked colour.
pub fn poll_screen_sampler(app: &mut FilmcraftApp, ctx: &egui::Context) {
    #[cfg(target_os = "macos")]
    {
        let Some(sampler) = app.eyedropper.screen.as_ref() else { return };
        match sampler.poll() {
            Some(Some(rgb)) => {
                if let Some(armed) = app.ui.eyedropper.take() {
                    apply(app, &armed, eyedropper_value(rgb));
                }
                app.eyedropper = EyedropperSession::default();
                ctx.request_repaint();
            }
            Some(None) => {
                disarm(app);
                ctx.request_repaint();
            }
            None => {
                ctx.request_repaint_after(std::time::Duration::from_millis(30));
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, ctx);
}

/// The sampling frame's key: the Program frame of `seq` at `frame`, at a revision of its own for the session
/// revision and the armed effect (a hash, so no two of them share a key).
fn sampling_key(seq: filmcraft_project::ItemId, frame: i64, revision: u64, armed: &Eyedropper) -> FrameKey {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    ("eyedropper", revision, armed.clip, armed.effect).hash(&mut hasher);
    FrameKey { target: Target::Sequence(seq), frame, size: (EYEDROPPER_SCALE * 1000.0) as u32, revision: hasher.finish(), draft: false }
}

/// Request the sampling frame while the eyedropper is armed, and complete a click that waited for it.
pub fn prepare(app: &mut FilmcraftApp) {
    if let Ok(mut slot) = app.eyedropper.frame.lock() {
        *slot = None;
    }
    let Some(armed) = app.ui.eyedropper.clone() else { return };
    // Non-effect targets (captions, graphic layers, templates) have no effect slot to guard or disable.
    let is_effect_param = armed.caption.is_none() && armed.graphic_layer.is_none() && armed.template_control.is_none();
    if !is_effect_param {
        app.eyedropper.effects = None;
    }
    // An armed tool whose clip's effects changed would write to whichever effect now holds the slot.
    let effects = is_effect_param.then(|| effects_of(app, armed.clip)).flatten();
    match &app.eyedropper.effects {
        None => app.eyedropper.effects = effects,
        Some(known) if Some(known) != effects.as_ref() => {
            disarm(app);
            app.ui.status = tl!("Eyedropper: the clip's effects changed; arm it again").to_string();
            return;
        }
        Some(_) => {}
    }
    let Some(seq) = app.session.state.active_sequence else { return };
    let Some(sequence) = app.session.active_sequence() else { return };
    let rate = sequence.settings.frame_rate;
    // the canvas's document is in square pixels
    let width = f64::from(sequence.settings.width) * crate::panels::monitor_view::pixel_aspect(app, crate::panels::monitor::Which::Program);
    let height = f64::from(sequence.settings.height);
    let frame = rate.frame_at(app.session.playhead());
    let key = sampling_key(seq, frame, app.session.revision, &armed);
    let image = app.frames.get(&key);
    if image.is_none() {
        // the effect-off project is copied once per frame asked for: later passes ask again with the same copy, which
        // the frame server takes as the same request (and queues again if it failed)
        let project = if is_effect_param {
            match &app.eyedropper.snapshot {
                Some((asked, project)) if *asked == key => Arc::clone(project),
                _ => {
                    let mut project = (*app.session.project).clone();
                    if let Some(effect) = project
                        .sequence_mut(seq)
                        .and_then(|q| q.find_item_mut(filmcraft_project::ClipId(armed.clip)))
                        .and_then(|(_, item)| item.effects.get_mut(armed.effect))
                    {
                        effect.enabled = false;
                    }
                    let project = Arc::new(project);
                    app.eyedropper.snapshot = Some((key, Arc::clone(&project)));
                    project
                }
            }
        } else {
            Arc::clone(&app.session.project)
        };
        app.frames.request_in_view(key, rate.tick_of(frame), EYEDROPPER_SCALE, &project, SAMPLING_VIEW);
    } else {
        app.eyedropper.snapshot = None;
    }
    // A click that came before the frame: completed from the frame it waited for once that is ready, dropped when the
    // picture moved on (another frame, an edit).
    let waiting = app.eyedropper.waiting.lock().ok().and_then(|mut waiting| match *waiting {
        Some((_, asked)) if asked != key => {
            *waiting = None;
            None
        }
        Some((point, _)) if image.is_some() => waiting.take().map(|_| point),
        _ => None,
    });
    if let (Some([u, v]), Some(image)) = (waiting, image.as_ref()) {
        match sample_rgb(image, (u as f32, v as f32)) {
            Some(rgb) => {
                app.ui.eyedropper = None;
                apply(app, &armed, eyedropper_value(rgb));
                app.eyedropper = EyedropperSession::default();
                return;
            }
            None => app.ui.status = tl!("Eyedropper: no picture to sample").to_string(),
        }
    }
    if let Ok(mut slot) = app.eyedropper.frame.lock() {
        *slot = Some(SamplingFrame { key, image, width, height });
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
            apply(app, &armed, eyedropper_value(rgb));
        }
        app.eyedropper = EyedropperSession::default();
    } else if app.eyedropper.missing.swap(false, Ordering::Relaxed) {
        app.ui.status = tl!("Eyedropper: no picture to sample").to_string();
    }
}

/// Write the picked `value` to the armed parameter, while the armed clip still has the effects it had when armed.
fn apply(app: &mut FilmcraftApp, armed: &Eyedropper, value: [f32; 4]) {
    if let Some(track) = armed.caption {
        let bytes: Vec<u8> = value.iter().map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
        let field = armed.caption_field.as_deref().unwrap_or("color");
        if let Err(error) = app.session.execute("captions.setStyle", json!({"track": track, field: bytes})) {
            app.ui.status = error.to_string();
        }
        return;
    }
    if let Some(control) = armed.template_control.as_deref() {
        let [r, g, b, _] = value.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
        let hex = format!("#{r:02x}{g:02x}{b:02x}");
        if let Err(error) = app.session.execute("graphics.template.set", json!({"clip": armed.clip, "control": control, "value": hex})) {
            app.ui.status = error.to_string();
        }
        return;
    }
    if let Some(layer) = armed.graphic_layer {
        let [r, g, b, _] = value.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
        let hex = format!("#{r:02x}{g:02x}{b:02x}");
        let res = if let (Some((start, end)), Some(key)) = (armed.graphic_range, armed.graphic_char_key.as_deref()) {
            app.session.execute("graphics.setCharStyle", json!({"clip": armed.clip, "layer": layer, "start": start, "end": end, "style": {key: hex}}))
        } else {
            app.session.execute("graphics.set", json!({"clip": armed.clip, "layer": layer, "props": {&armed.param: hex}}))
        };
        if let Err(error) = res {
            app.ui.status = error.to_string();
        }
        return;
    }
    if app.eyedropper.effects.as_ref().is_some_and(|known| Some(known) != effects_of(app, armed.clip).as_ref()) {
        app.ui.status = tl!("Eyedropper: the clip's effects changed; arm it again").to_string();
        return;
    }
    let mut params = json!({"clip": armed.clip, "effect": armed.effect, "param": armed.param, "value": value});
    if let Some(mask) = armed.mask {
        params["mask"] = json!(mask);
    }
    if let Err(error) = app.session.execute("effects.setParam", params) {
        app.ui.status = error.to_string();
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
    use super::{SAMPLING_VIEW, eyedropper_value, sample_rgb, sampling_key};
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
    fn sampling_keys_differ_for_every_revision_and_effect() {
        let armed = |effect| crate::state::Eyedropper {
            caption: None,
            caption_field: None,
            graphic_layer: None,
            graphic_char_key: None,
            graphic_range: None,
            template_control: None,
            clip: 7,
            effect,
            param: "color".into(),
            mask: None,
        };
        let seq = filmcraft_project::ItemId(3);
        // an XOR of the revision and the effect index made these two the same key
        assert_ne!(sampling_key(seq, 10, 40, &armed(0)), sampling_key(seq, 10, 41, &armed(1)));
        assert_ne!(sampling_key(seq, 10, 40, &armed(0)), sampling_key(seq, 10, 40, &armed(1)));
        assert_eq!(sampling_key(seq, 10, 40, &armed(1)), sampling_key(seq, 10, 40, &armed(1)), "a repeated sample finds its frame");
    }

    #[test]
    fn the_sampling_request_keeps_the_program_frame_queued() {
        use crate::frames::{FrameKey, FrameServer, Target};
        use filmcraft_time::Tick;
        // a server with no workers keeps its queue
        let s = filmcraft_engine::Session::default();
        let frames = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        let seq = filmcraft_project::ItemId(3);
        let armed = crate::state::Eyedropper {
            caption: None,
            caption_field: None,
            graphic_layer: None,
            graphic_char_key: None,
            graphic_range: None,
            template_control: None,
            clip: 7,
            effect: 2,
            param: "color".into(),
            mask: None,
        };
        let program = FrameKey { target: Target::Sequence(seq), frame: 10, size: 500, revision: 40, draft: false };
        frames.request(program, Tick::ZERO, 0.5, &s.project, 0);
        frames.request_in_view(sampling_key(seq, 10, 40, &armed), Tick::ZERO, 0.5, &s.project, SAMPLING_VIEW);
        assert_eq!(frames.queue_len(), 2, "the sampling frame's request replaced the Program monitor's");
    }

    #[test]
    fn eyedropper_averages_the_pixels_around_the_point() {
        let mut img = flat(8, 8, [0, 200, 0, 255]);
        img.px[(4 * 8 + 5) * 4 + 1] = 0;
        assert_eq!(sample_rgb(&img, (0.5, 0.5)), Some([0, 192, 0]));
    }
}
