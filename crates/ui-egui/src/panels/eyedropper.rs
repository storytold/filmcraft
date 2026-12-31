//! The Program monitor's eyedropper: it samples the half-scale, effect-off frame.

use craft::color_ui::ui::{EyedropperOptions, EyedropperTool, SampleSize};
use craft::theme::Srgba;
use craft_ui::canvas::CanvasTool;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Rgba, Target};
use crate::state::{Eyedropper, MatteEyedropper};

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
    /// A matte pick the user dismissed, for the owning form to take once.
    dismissed_matte: Option<MatteEyedropper>,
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

/// What an armed pick fills: an effect's colour parameter (`UiState::eyedropper`) or a Color Matte form
/// (`UiState::matte_eyedropper`).
#[derive(Clone, Debug, PartialEq)]
enum Destination {
    Effect(Eyedropper),
    Matte(MatteEyedropper),
}

/// The armed pick's destination, if any.
fn destination(app: &FilmcraftApp) -> Option<Destination> {
    match (&app.ui.eyedropper, &app.ui.matte_eyedropper) {
        (Some(effect), _) => Some(Destination::Effect(effect.clone())),
        (None, Some(matte)) => Some(Destination::Matte(matte.clone())),
        (None, None) => None,
    }
}

/// Whether a pick is armed, for an effect parameter or a Color Matte form.
pub fn is_armed(app: &FilmcraftApp) -> bool {
    app.ui.eyedropper.is_some() || app.ui.matte_eyedropper.is_some()
}

/// The effects of the clip an armed effect parameter belongs to; `None` for a Color Matte pick, which has no clip.
fn armed_effects(app: &FilmcraftApp, armed: &Destination) -> Option<Vec<String>> {
    match armed {
        Destination::Effect(effect) => effects_of(app, effect.clip),
        Destination::Matte(_) => None,
    }
}

/// What an armed Color Matte pick ended with, for the dialog it belongs to to take (`UiState::matte_outcome`).
#[derive(Clone, Debug, PartialEq)]
pub struct MatteOutcome {
    /// The dialog's command.
    pub command: String,
    /// The sampled color; `None` when the Program picture could not be sampled.
    pub color: Option<[u8; 3]>,
}

/// Arm the tool for a colour parameter.
pub fn arm(app: &mut FilmcraftApp, target: Eyedropper) {
    arm_destination(app, Destination::Effect(target));
}

/// Arm the tool for a Color Matte form's color.
pub fn arm_matte(app: &mut FilmcraftApp, target: MatteEyedropper) {
    arm_destination(app, Destination::Matte(target));
}

fn arm_destination(app: &mut FilmcraftApp, target: Destination) {
    let matte = matches!(target, Destination::Matte(_));
    let mut session = EyedropperSession { effects: armed_effects(app, &target), ..Default::default() };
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
    // a Color Matte pick leaves the keyboard focus in its dialog, which carries the Pick center color button
    session.focus = !matte;
    app.ui.matte_outcome = None;
    (app.ui.eyedropper, app.ui.matte_eyedropper) = match target {
        Destination::Effect(effect) => (Some(effect), None),
        Destination::Matte(matte) => (None, Some(matte)),
    };
    app.eyedropper = session;
}

/// The sampling frame's key: the Program frame of `seq` at `frame`, at a revision of its own for the session
/// revision and the armed effect (a hash, so no two of them share a key).
fn sampling_key(seq: filmcraft_project::ItemId, frame: i64, revision: u64, armed: &Destination) -> FrameKey {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match armed {
        Destination::Effect(effect) => ("eyedropper", revision, effect.clip, effect.effect).hash(&mut hasher),
        Destination::Matte(_) => ("eyedropper-matte", revision).hash(&mut hasher),
    }
    FrameKey { target: Target::Sequence(seq), frame, size: (EYEDROPPER_SCALE * 1000.0) as u32, revision: hasher.finish(), draft: false }
}

/// Request the sampling frame while the eyedropper is armed, and complete a click that waited for it.
pub fn prepare(app: &mut FilmcraftApp) {
    if let Ok(mut slot) = app.eyedropper.frame.lock() {
        *slot = None;
    }
    let Some(armed) = destination(app) else { return };
    // An armed tool whose clip's effects changed would write to whichever effect now holds the slot.
    if matches!(armed, Destination::Effect(_)) {
        let effects = armed_effects(app, &armed);
        match &app.eyedropper.effects {
            None => app.eyedropper.effects = effects,
            Some(known) if Some(known) != effects.as_ref() => {
                disarm(app);
                app.ui.status = tl!("Eyedropper: the clip's effects changed; arm it again").to_string();
                return;
            }
            Some(_) => {}
        }
    }
    let Some(seq) = app.session.state.active_sequence else { return };
    let Some(sequence) = app.session.active_sequence() else { return };
    let rate = sequence.settings.frame_rate;
    // the canvas's document is in square pixels
    let width = f64::from(sequence.settings.width) * crate::panels::monitor_view::pixel_aspect(app, crate::panels::monitor::Which::Program);
    let height = f64::from(sequence.settings.height);
    let frame = rate.frame_at(app.session.playhead());
    let key = sampling_key(seq, frame, app.session.revision, &armed);
    // A transient frame is a spatial fallback that will be replaced: do not sample it or finish a
    // waiting click with it.
    let image = match app.frames.get_with_presentation_settled(&key) {
        Some((image, _, true)) => Some(image),
        _ => None,
    };
    if image.is_none() {
        // the effect-off project is copied once per frame asked for: later passes ask again with the same copy, which
        // the frame server takes as the same request (and queues again if it failed)
        let project = match (&app.eyedropper.snapshot, &armed) {
            (Some((asked, project)), _) if *asked == key => Arc::clone(project),
            // a Color Matte pick samples the picture as the Program monitor shows it
            (_, Destination::Matte(_)) => Arc::clone(&app.session.project),
            (_, Destination::Effect(Eyedropper { clip, effect, .. })) => {
                let mut project = (*app.session.project).clone();
                if let Some(effect) = project
                    .sequence_mut(seq)
                    .and_then(|q| q.find_item_mut(filmcraft_project::ClipId(*clip)))
                    .and_then(|(_, item)| item.effects.get_mut(*effect))
                {
                    effect.enabled = false;
                }
                let project = Arc::new(project);
                app.eyedropper.snapshot = Some((key, Arc::clone(&project)));
                project
            }
        };
        app.frames.request_in_view(key, rate.tick_of(frame), EYEDROPPER_SCALE, &project, SAMPLING_VIEW);
    } else {
        app.eyedropper.snapshot = None;
    }
    // Pick center color: the middle of the picture, completed like a click that waits for its frame.
    if let Some(MatteEyedropper { center, .. }) = app.ui.matte_eyedropper.as_mut()
        && std::mem::take(center)
        && let Ok(mut waiting) = app.eyedropper.waiting.lock()
    {
        *waiting = Some(([0.5, 0.5], key));
    }
    // A click that came before the frame: completed from the frame it waited for once that is ready, dropped when the
    // picture moved on (another frame, an edit). A Color Matte pick whose click was dropped ends as unsampled, so its
    // dialog announces it; an effect pick stays armed.
    let mut moved_on = false;
    let waiting = app.eyedropper.waiting.lock().ok().and_then(|mut waiting| match *waiting {
        Some((_, asked)) if asked != key => {
            *waiting = None;
            moved_on = true;
            None
        }
        Some((point, _)) if image.is_some() => waiting.take().map(|_| point),
        _ => None,
    });
    if moved_on && end_unsampled_matte_pick(app, &armed) {
        return;
    }
    if let (Some([u, v]), Some(image)) = (waiting, image.as_ref()) {
        match sample_rgb(image, (u as f32, v as f32)) {
            Some(rgb) => {
                app.ui.eyedropper = None;
                app.ui.matte_eyedropper = None;
                apply(app, &armed, rgb);
                app.eyedropper = EyedropperSession::default();
                return;
            }
            None => {
                if end_unsampled_pick(app, &armed) {
                    return;
                }
            }
        }
    }
    if let Ok(mut slot) = app.eyedropper.frame.lock() {
        *slot = Some(SamplingFrame { key, image, width, height });
    }
}

/// A pick whose frame cannot be sampled: the status line says so. A Color Matte pick also ends with the failure, which
/// its dialog announces and answers by returning the focus to its Eyedropper button; returns whether the pick ended.
fn end_unsampled_pick(app: &mut FilmcraftApp, armed: &Destination) -> bool {
    app.ui.status = tl!("Eyedropper: no picture to sample").to_string();
    end_unsampled_matte_pick(app, armed)
}

/// A Color Matte pick that cannot be completed is handed to its dialog as a failed sample and ended; returns whether
/// the pick was a Color Matte pick.
fn end_unsampled_matte_pick(app: &mut FilmcraftApp, armed: &Destination) -> bool {
    let Destination::Matte(MatteEyedropper { command, .. }) = armed else { return false };
    app.ui.matte_outcome = Some(MatteOutcome { command: command.clone(), color: None });
    disarm(app);
    true
}

/// The framework eyedropper tool while armed.
pub fn tool(app: &mut FilmcraftApp) -> Option<&mut dyn CanvasTool> {
    app.eyedropper.tool.as_mut().map(|tool| tool as &mut dyn CanvasTool)
}

/// Disarm the tool: clear the armed parameter or Color Matte form and the session.
pub fn disarm(app: &mut FilmcraftApp) {
    app.ui.eyedropper = None;
    app.ui.matte_eyedropper = None;
    app.eyedropper = EyedropperSession::default();
}

/// Dismiss the armed pick and give its form the dismissal if it was a matte pick.
pub(crate) fn dismiss(app: &mut FilmcraftApp) {
    let matte = app.ui.matte_eyedropper.take();
    disarm(app);
    app.eyedropper.dismissed_matte = matte;
}

/// Whether this form's pick was dismissed, once.
pub(crate) fn take_matte_dismissal(app: &mut FilmcraftApp, command: &str) -> bool {
    let document_epoch = app.session.document_epoch;
    app.eyedropper.dismissed_matte.take_if(|matte| matte.command == command && matte.document_epoch == document_epoch).is_some()
}

/// Clear the armed state and the slot after a pick or a dismissal.
pub fn finish(app: &mut FilmcraftApp) {
    let Some(tool) = app.eyedropper.tool.as_mut() else { return };
    let cancelled = tool.cancelled();
    let pick = tool.take();
    if cancelled {
        dismiss(app);
    } else if let Some(pick) = pick {
        if let Some(armed) = destination(app) {
            app.ui.eyedropper = None;
            app.ui.matte_eyedropper = None;
            let color = pick.color;
            let rgb = [color.r, color.g, color.b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
            apply(app, &armed, rgb);
        }
        app.eyedropper = EyedropperSession::default();
    } else if app.eyedropper.missing.swap(false, Ordering::Relaxed) {
        app.ui.status = tl!("Eyedropper: no picture to sample").to_string();
    }
}

/// Write the picked color to the armed parameter, while the armed clip still has the effects it had when armed; a
/// Color Matte pick leaves it for its dialog to take.
fn apply(app: &mut FilmcraftApp, armed: &Destination, rgb: [u8; 3]) {
    let (clip, effect, param, mask) = match armed {
        Destination::Effect(Eyedropper { clip, effect, param, mask }) => (*clip, *effect, param, *mask),
        Destination::Matte(MatteEyedropper { command, .. }) => {
            app.ui.matte_outcome = Some(MatteOutcome { command: command.clone(), color: Some(rgb) });
            return;
        }
    };
    if app.eyedropper.effects.as_ref().is_some_and(|known| Some(known) != effects_of(app, clip).as_ref()) {
        app.ui.status = tl!("Eyedropper: the clip's effects changed; arm it again").to_string();
        return;
    }
    let mut params = json!({"clip": clip, "effect": effect, "param": param, "value": eyedropper_value(rgb)});
    if let Some(mask) = mask {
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
        let armed = |effect| super::Destination::Effect(crate::state::Eyedropper { clip: 7, effect, param: "color".into(), mask: None });
        let seq = filmcraft_project::ItemId(3);
        // an XOR of the revision and the effect index made these two the same key
        assert_ne!(sampling_key(seq, 10, 40, &armed(0)), sampling_key(seq, 10, 41, &armed(1)));
        assert_ne!(sampling_key(seq, 10, 40, &armed(0)), sampling_key(seq, 10, 40, &armed(1)));
        assert_eq!(sampling_key(seq, 10, 40, &armed(1)), sampling_key(seq, 10, 40, &armed(1)), "a repeated sample finds its frame");
    }

    /// A Color Matte pick whose frame cannot be sampled ends, and its dialog gets the failure to announce (the
    /// announcement and the focus return to the Eyedropper button are checked through the dialog in `menus_ui`).
    #[test]
    fn color_matte_pick_that_cannot_be_sampled_is_announced_and_returns_focus() {
        use super::Destination;
        use crate::state::{Eyedropper, MatteEyedropper};
        let mut app = demo_app();
        let command = "file.newColorMatte".to_owned();
        let matte = MatteEyedropper { command: command.clone(), document_epoch: app.session.document_epoch, center: false };
        let armed = Destination::Matte(matte.clone());
        super::arm_matte(&mut app, matte);
        assert!(super::end_unsampled_pick(&mut app, &armed));
        assert!(!super::is_armed(&app), "the failed pick ended");
        assert_eq!(app.ui.matte_outcome, Some(super::MatteOutcome { command, color: None }), "the dialog is told it failed");
        assert_eq!(app.ui.status, tl!("Eyedropper: no picture to sample"));

        let effect = Eyedropper { clip: 7, effect: 0, param: "color".into(), mask: None };
        super::arm(&mut app, effect.clone());
        assert!(!super::end_unsampled_pick(&mut app, &Destination::Effect(effect)), "an effect pick stays armed after a failed sample");
        assert!(app.ui.eyedropper.is_some());
    }

    fn demo_app() -> crate::FilmcraftApp {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        crate::FilmcraftApp::new(session, &egui::Context::default())
    }

    /// A click that waits for its frame while playback moves the playhead on: a Color Matte pick ends as unsampled
    /// (its dialog announces it), an effect pick stays armed.
    #[test]
    fn a_pending_click_dropped_when_the_frame_moves_on_ends_a_color_matte_pick_only() {
        use crate::frames::{FrameKey, Target};
        use crate::state::{Eyedropper, MatteEyedropper};
        let mut app = demo_app();
        let seq = app.session.state.active_sequence.expect("the demo project has an active sequence");
        // the frame the click waited for is not the one the playhead is on now
        let earlier = FrameKey { target: Target::Sequence(seq), frame: -1, size: 500, revision: 0, draft: false };
        let wait = |app: &mut crate::FilmcraftApp| *app.eyedropper.waiting.lock().unwrap() = Some(([0.5, 0.5], earlier));

        let command = "file.newColorMatte".to_owned();
        let document_epoch = app.session.document_epoch;
        super::arm_matte(&mut app, MatteEyedropper { command: command.clone(), document_epoch, center: false });
        wait(&mut app);
        super::prepare(&mut app);
        assert!(!super::is_armed(&app), "the pick that cannot be completed ended");
        assert_eq!(app.ui.matte_outcome, Some(super::MatteOutcome { command, color: None }), "the dialog is told it failed");

        super::arm(&mut app, Eyedropper { clip: 7, effect: 0, param: "color".into(), mask: None });
        wait(&mut app);
        super::prepare(&mut app);
        assert!(app.ui.eyedropper.is_some(), "an effect pick stays armed");
        assert!(app.eyedropper.waiting.lock().unwrap().is_none(), "the dropped click is forgotten");
    }

    #[test]
    fn a_color_matte_pick_samples_a_frame_of_its_own_per_revision() {
        let matte = super::Destination::Matte(crate::state::MatteEyedropper { command: "file.newColorMatte".into(), document_epoch: 1, center: false });
        let effect = super::Destination::Effect(crate::state::Eyedropper { clip: 7, effect: 0, param: "color".into(), mask: None });
        let seq = filmcraft_project::ItemId(3);
        assert_ne!(sampling_key(seq, 10, 40, &matte), sampling_key(seq, 10, 41, &matte));
        assert_ne!(sampling_key(seq, 10, 40, &matte), sampling_key(seq, 10, 40, &effect), "the matte's frame keeps every effect on");
        assert_eq!(sampling_key(seq, 10, 40, &matte), sampling_key(seq, 10, 40, &matte), "a repeated sample finds its frame");
    }

    #[test]
    fn the_sampling_request_keeps_the_program_frame_queued() {
        use crate::frames::{FrameKey, FrameServer, Target};
        use filmcraft_time::Tick;
        // a server with no workers keeps its queue
        let s = filmcraft_engine::Session::default();
        let frames = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), 0);
        let seq = filmcraft_project::ItemId(3);
        let armed = super::Destination::Effect(crate::state::Eyedropper { clip: 7, effect: 2, param: "color".into(), mask: None });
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

    #[test]
    fn eyedropper_clamps_to_the_picture_edges() {
        let img = flat(4, 3, [10, 20, 30, 255]);
        for uv in [(0.0, 0.0), (1.0, 1.0), (0.999, 0.0), (0.0, 0.999)] {
            assert_eq!(sample_rgb(&img, uv), Some([10, 20, 30]));
        }
    }

    #[test]
    fn eyedropper_rejects_empty_and_truncated_frames() {
        assert_eq!(sample_rgb(&Rgba { w: 0, h: 0, px: vec![] }, (0.5, 0.5)), None);
        assert_eq!(sample_rgb(&Rgba { w: 4, h: 4, px: vec![0; 10] }, (0.5, 0.5)), None);
    }
}
