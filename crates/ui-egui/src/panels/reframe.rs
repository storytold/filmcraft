//! The Reframe panel: a 360 clip's view in a Studio-shaped panel — the viewfinder's mode, the
//! view's presets, the angles and the lens calibration as numbers, the reorient with its reset,
//! the keyframe controls, the stabilization, the output size and the bake settings.
//!
//! Every control writes the engine's `clip.360*` commands, gated on a 360 clip being selected;
//! drags and scrubs run through [`crate::value_edit::run`] so one gesture is one undo step. The
//! shared pieces — the clip's selection ([`target`]), its 360-ness ([`is_360`]) and the read of
//! `clip.360Info` ([`View`]) — are `pub(crate)`: the monitor's 360 row
//! ([`super::insta360`](panels/insta360.rs), step 4) reads them too.

use std::ops::RangeInclusive;

use craft::timeline::ui::KeyframeNavigator;
use craft::ui::buttons::Button;
use craft::ui::choice::{Segmented, Switch};
use craft::ui::contract::{Bind, Entry, Gap, Pad, Props as _, Scroll, Show as _, ShowContainer as _, Sizing};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::pickers::Select;
use craft::ui::runtime::env::{Label, UnitKind};
use craft::ui::sections::{HeaderStrength, Section, TitleRow};
use craft::ui::text::{FieldLook, NumberField, NumberFit};
use filmcraft_engine::insta360::{ACCESSORY_TABLE, PRESET_TABLE};
use filmcraft_media::insta360::{MAX_ANGLE_DEG_MAX, MAX_ANGLE_DEG_MIN};
use filmcraft_project::insta360::{FOV_MAX, FOV_MIN, PITCH_LIMIT};
use filmcraft_project::{ClipId, MediaRef, TrackItem};
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// Run a command, reporting its error in the status bar; whether it ran. Shared with the
/// monitor's 360 row ([`super::insta360`]).
pub(crate) fn command(app: &mut FilmcraftApp, name: &str, params: Value) -> bool {
    match app.session.execute(name, params) {
        Ok(_) => true,
        Err(error) => {
            app.ui.status = error.to_string();
            false
        }
    }
}

/// The selected clip the panel acts on: the first selected 360 clip, or the first selected
/// clip (the engine's own targeting, [crate::insta360](filmcraft_engine::insta360)::clip_target) —
/// so the panel and the commands agree on which clip a click changes. `None` when nothing is
/// selected on the active sequence.
pub(crate) fn target(app: &FilmcraftApp) -> Option<ClipId> {
    let q = app.session.active_sequence()?;
    let mut fallback = None;
    for c in &app.session.state.selection {
        if let Some((_, it)) = q.find_item(*c) {
            if is_360(app, it) {
                return Some(*c);
            }
            fallback.get_or_insert(*c);
        }
    }
    fallback
}

/// The selected clip that is a 360 one — the monitor's 360 row's target: the row is the 360
/// controls, so a selection without a 360 clip shows no row. [`target`]'s 360-first pick,
/// without its fallback.
pub(crate) fn target_360(app: &FilmcraftApp) -> Option<ClipId> {
    let q = app.session.active_sequence()?;
    app.session.state.selection.iter().find(|c| q.find_item(**c).is_some_and(|(_, it)| is_360(app, it))).copied()
}

/// Whether `it` carries a 360 source — the engine's `is_360_item` on the media, not on the clip's
/// own interpretation: a clip without its own view is still a 360 clip (its media's view is the
/// fallback until the panel writes one).
pub(crate) fn is_360(app: &FilmcraftApp, it: &TrackItem) -> bool {
    app.session.project.resolve_media(it.item).is_some_and(|(_, media, _)| {
        media.interpret.insta360.is_some() || matches!(&media.media, MediaRef::File { path } if filmcraft_media::insta360::is_360(path))
    })
}

/// The clip's bake settings as `clip.360Info` reports them: what «Bake 360…» writes through the
/// SDK's stitcher — the stitch type, Studio's Color suite and its switches, the accessory.
pub(crate) struct BakeView {
    pub(crate) stitch_type: String,
    pub(crate) exposure: i32,
    pub(crate) highlights: i32,
    pub(crate) shadows: i32,
    pub(crate) contrast: i32,
    pub(crate) brightness: i32,
    pub(crate) blackpoint: i32,
    pub(crate) saturation: i32,
    pub(crate) vibrance: i32,
    pub(crate) warmth: i32,
    pub(crate) tint: i32,
    pub(crate) definition: i32,
    pub(crate) color_plus: bool,
    pub(crate) color_plus_strength: f64,
    pub(crate) deflicker: bool,
    pub(crate) defringe: bool,
    pub(crate) accessory: i32,
}

impl BakeView {
    fn of(info: &Value) -> Self {
        let bake = &info["bake"];
        let num = |key: &str| bake[key].as_i64().unwrap_or(0) as i32;
        let flag = |key: &str| bake[key].as_bool().unwrap_or(false);
        Self {
            stitch_type: bake["stitchType"].as_str().unwrap_or("optFlow").to_owned(),
            exposure: num("exposure"),
            highlights: num("highlights"),
            shadows: num("shadows"),
            contrast: num("contrast"),
            brightness: num("brightness"),
            blackpoint: num("blackpoint"),
            saturation: num("saturation"),
            vibrance: num("vibrance"),
            warmth: num("warmth"),
            tint: num("tint"),
            definition: num("definition"),
            color_plus: flag("colorPlus"),
            color_plus_strength: bake["colorPlusStrength"].as_f64().unwrap_or(1.0),
            deflicker: flag("deflicker"),
            defringe: flag("defringe"),
            accessory: bake["accessory"].as_i64().unwrap_or(-1) as i32,
        }
    }
}

/// The clip's view as `clip.360Info` reports it, at clip time `now`: everything the panel shows.
pub(crate) struct View {
    pub(crate) mode: String,
    pub(crate) yaw: f64,
    pub(crate) pitch: f64,
    pub(crate) roll: f64,
    pub(crate) fov: f64,
    pub(crate) reorient_yaw: f64,
    pub(crate) reorient_pitch: f64,
    pub(crate) reorient_roll: f64,
    pub(crate) horizon_lock: String,
    pub(crate) stab_mode: String,
    pub(crate) calib: f64,
    pub(crate) out_w: u32,
    pub(crate) out_h: u32,
    pub(crate) flowstate: bool,
    pub(crate) direction_lock: bool,
    pub(crate) animated: bool,
    pub(crate) now: i64,
    /// Whether a view keyframe sits on the copy clipboard — what gates the Paste button.
    pub(crate) keyframe_copied: bool,
    /// The four view parameters' keyframe times, in the order yaw, pitch, roll, fov.
    pub(crate) keyframe_times: [Vec<i64>; 4],
    pub(crate) bake: BakeView,
}

impl View {
    pub(crate) fn of(info: &Value) -> Self {
        let num = |key: &str| info[key].as_f64().unwrap_or(0.0);
        let text = |key: &str| info[key].as_str().unwrap_or_default().to_owned();
        let flag = |key: &str| info[key].as_bool().unwrap_or(false);
        let pixels = |key: &str| info["out"][key].as_u64().unwrap_or_default() as u32;
        let times = |key: &str| info["keyframeTimes"][key].as_array().map(|keys| keys.iter().filter_map(|k| k.as_i64()).collect()).unwrap_or_default();
        Self {
            mode: text("mode"),
            yaw: num("yaw"),
            pitch: num("pitch"),
            roll: num("roll"),
            fov: num("fov"),
            reorient_yaw: num("reorientYaw"),
            reorient_pitch: num("reorientPitch"),
            reorient_roll: num("reorientRoll"),
            horizon_lock: text("horizonLock"),
            stab_mode: text("stabMode"),
            calib: num("calibMaxAngleDeg"),
            out_w: pixels("width"),
            out_h: pixels("height"),
            flowstate: flag("flowstate"),
            direction_lock: flag("directionLock"),
            animated: flag("animated"),
            now: info["time"].as_i64().unwrap_or(0),
            keyframe_copied: flag("keyframeCopied"),
            keyframe_times: [times("yaw"), times("pitch"), times("roll"), times("fov")],
            bake: BakeView::of(info),
        }
    }

    /// Whether the view is one a drag turns and the keyframes animate — every mode but the
    /// equirect one, where the angles do not show (Studio's own hint) and the picture *is* the
    /// sphere, not the camera's aim.
    pub(crate) fn aims(&self) -> bool {
        self.mode != "equirect"
    }
}

/// A collapsible section, its state kept in `app.ui.collapsed_fx` like the Effect Controls'
/// sections (the key `reframe:{name}`), one block per Studio section.
fn section(app: &mut FilmcraftApp, ui: &mut egui::Ui, name: &str, mut body: impl FnMut(&mut FilmcraftApp, &mut egui::Ui)) {
    let key = format!("reframe:{name}");
    let mut open = !app.ui.collapsed_fx.contains(&key);
    // The section names translate under the "360" context: plain "View" is the media browser's
    // list view, and this panel's View section is the camera's view.
    Section::new(crate::i18n::tr_ctx("360", name).to_owned())
        .automation_key(format!("reframe.section.{name}"))
        .strength(HeaderStrength::Strong)
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            Stack::new().indent(2).fill_width().gap(Gap::Section).show(ui, |ui, _| {
                body(app, ui);
            });
        });
    if open {
        app.ui.collapsed_fx.retain(|k| k != &key);
    } else if !app.ui.collapsed_fx.contains(&key) {
        app.ui.collapsed_fx.push(key);
    }
}

/// The viewfinder: the four views a 360 recording takes — Flat's perspective view, the
/// unwrapped sphere, the tiny planet and the crystal ball — as Studio's Viewfinder toggle.
/// Writes the mode; the view's angles stay as they were. Shared with the monitor's 360 row
/// ([`super::insta360`]), which passes its own automation key and keeps the toggle content-
/// sized: the row stands in a wrapped line beside the badge and the chips, and a fill-width
/// toggle there would take a line of its own and squeeze the picture away.
pub(crate) fn viewfinder(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, view: &View, key: &str, sizing: Sizing) {
    let modes = [
        Entry::new("flat".to_string(), tl!("Flat")).key("flat"),
        Entry::new("equirect".to_string(), tl!("360")).key("360"),
        Entry::new("tinyPlanet".to_string(), tl!("Tiny Planet")).key("tinyPlanet"),
        Entry::new("crystalBall".to_string(), tl!("Crystal Ball")).key("crystalBall"),
    ];
    let mut shown = view.mode.clone();
    let out = Segmented::new(tl!("Viewfinder"), Bind::bound(&mut shown), &modes).sizing(sizing).automation_key(key).show(ui);
    if let Some(mode) = out.value().filter(|mode| **mode != view.mode) {
        command(app, "clip.360View", json!({"clip": clip.0, "mode": mode}));
    }
}

/// The view's presets as chips, one row, wrapping: each runs `clip.360Preset`.
fn presets(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId) {
    let mut chosen: Option<&'static str> = None;
    ui.horizontal_wrapped(|ui| {
        for preset in PRESET_TABLE {
            if Button::new(crate::i18n::tr_ctx("360 preset", preset.name))
                .tooltip(tlf!("Set the view to the {name} preset", name = preset.name))
                .automation_key(format!("reframe.preset.{}", preset.name))
                .show(ui)
                .clicked()
            {
                chosen = Some(preset.name);
            }
        }
    });
    if let Some(name) = chosen {
        command(app, "clip.360Preset", json!({"clip": clip.0, "preset": name}));
    }
}

/// A number field writing `command_name`'s `param` on the clip, one gesture per undo step: the
/// drag/scrub/typed-value loop of the Effect Controls' numbers, with the panel's own merge key.
#[allow(clippy::too_many_arguments)]
fn angle(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    clip: ClipId,
    label: impl Into<Label>,
    key: &str,
    param: &'static str,
    command_name: &'static str,
    current: f64,
    range: RangeInclusive<f64>,
    merge_key: &str,
) {
    let mut shown = Some(current);
    let out = NumberField::new(label, Bind::bound(&mut shown))
        .automation_key(key)
        .look(FieldLook::Inline)
        .fit(NumberFit::Value)
        .range(range)
        .step(0.1)
        .scrub_step(0.5)
        .unit_kind(UnitKind::Degrees)
        .show(ui);
    for event in &out.edit.events {
        let v = event.value().copied().flatten().unwrap_or(current);
        let params = json!({"clip": clip.0, param: v});
        if let Err(error) = crate::value_edit::run(app, event, command_name, params, merge_key) {
            app.ui.status = error;
        }
    }
}

/// The View section: the four view angles and the lens calibration, as Studio's FOV Control,
/// Pan Angle, Tilt, Roll and Distortion.
fn view_angles(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, view: &View) {
    let merge = format!("360View:{}", clip.0);
    angle(app, ui, clip, tl!("FOV Control"), "reframe.fov", "fov", "clip.360View", view.fov, f64::from(FOV_MIN)..=f64::from(FOV_MAX), &merge);
    angle(app, ui, clip, tl!("Pan Angle"), "reframe.pan", "yaw", "clip.360View", view.yaw, -360.0..=360.0, &merge);
    angle(app, ui, clip, tl!("Tilt"), "reframe.tilt", "pitch", "clip.360View", view.pitch, -f64::from(PITCH_LIMIT)..=f64::from(PITCH_LIMIT), &merge);
    // The camera's roll translates under the "360" context: plain "Roll" is the credits' roll mode.
    angle(app, ui, clip, crate::i18n::tr_ctx("360", "Roll"), "reframe.roll", "roll", "clip.360View", view.roll, -360.0..=360.0, &merge);
    angle(
        app,
        ui,
        clip,
        tl!("Distortion Control"),
        "reframe.distortion",
        "maxAngleDeg",
        "clip.360Distortion",
        view.calib,
        f64::from(MAX_ANGLE_DEG_MIN)..=f64::from(MAX_ANGLE_DEG_MAX),
        &format!("360Distortion:{}", clip.0),
    );
}

/// The keyframe controls: the view angles' add / remove / previous / next as Studio's stopwatch
/// row, and the phase-4 buttons — copy / paste at the playhead (C2), Clear all and Apply to
/// Whole Clip (C1, C5), Split View Data (C3's data half, the razor with the clip). Hidden in the
/// 360 (equirect) view, where the angles do not show — Studio's own hint. Shared with the
/// monitor's 360 row ([`super::insta360`]), which passes its own automation key so the two
/// navigators stay told apart.
pub(crate) fn keyframe_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, view: &View, key: &str) {
    if !view.aims() {
        Text::new(tl!("Keyframes are hidden in the 360 view")).shade(Shade::Muted).show(ui);
        return;
    }
    let times: Vec<i64> = view.keyframe_times.iter().flatten().copied().collect();
    let has_previous = times.iter().any(|t| *t < view.now);
    let has_next = times.iter().any(|t| *t > view.now);
    let at_key = times.contains(&view.now);
    let out = KeyframeNavigator::new(tl!("View angles"), has_previous, has_next, at_key).animated(view.animated).automation_key(key).show(ui);
    if out.previous {
        command(app, "clip.360KeyframePrev", json!({"clip": clip.0}));
    }
    if out.next {
        command(app, "clip.360KeyframeNext", json!({"clip": clip.0}));
    }
    if out.toggle {
        let name = if at_key { "clip.360KeyframeRemove" } else { "clip.360KeyframeAdd" };
        command(app, name, json!({"clip": clip.0}));
    }
    // The copy and the paste carry no time: each engine command pins the playhead to the clip
    // when the parameter is absent, the same time the navigator's add / remove wrote to.
    let mut copy = false;
    let mut paste = false;
    let mut clear = false;
    let mut apply = false;
    let mut split = false;
    ui.horizontal_wrapped(|ui| {
        copy = Button::new(tl!("Copy Keyframe"))
            .tooltip(tl!("Copy the view keyframes at the playhead"))
            .enabled(at_key)
            .automation_key(format!("{key}.copy"))
            .show(ui)
            .clicked();
        paste = Button::new(tl!("Paste Keyframe"))
            .tooltip(tl!("Put the copied keyframes at the playhead"))
            .enabled(view.keyframe_copied)
            .automation_key(format!("{key}.paste"))
            .show(ui)
            .clicked();
        clear = Button::new(tl!("Clear Keyframes"))
            .tooltip(tl!("Clear every view angle's keyframes; the clip goes back to its static view"))
            .enabled(view.animated)
            .automation_key(format!("{key}.clear"))
            .show(ui)
            .clicked();
        apply = Button::new(tl!("Apply to Whole Clip"))
            .tooltip(tl!("The view at the playhead becomes the clip's whole-clip view; the keys go"))
            .enabled(view.animated)
            .automation_key(format!("{key}.apply"))
            .show(ui)
            .clicked();
        // The razor with the clip splits it and carries the view data through the split.
        split = Button::new(tl!("Split View Data"))
            .tooltip(tl!("Split the clip and its view data at the playhead"))
            .automation_key(format!("{key}.split"))
            .show(ui)
            .clicked();
    });
    if copy {
        command(app, "clip.360KeyframeCopy", json!({"clip": clip.0}));
    }
    if paste {
        command(app, "clip.360KeyframePaste", json!({"clip": clip.0}));
    }
    if clear {
        command(app, "clip.360KeyframeClear", json!({"clip": clip.0}));
    }
    if apply {
        command(app, "clip.360ApplyWhole", json!({"clip": clip.0}));
    }
    if split {
        command(app, "timeline.razor", json!({"clip": clip.0, "time": app.session.playhead().0}));
    }
}

/// The Reorient section: the base rotation added to the keyed angles, and the reset that clears
/// the view and the reorient together (Studio's Reorient ▸ Reset).
fn reorient(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, view: &View) {
    let merge = format!("360Reorient:{}", clip.0);
    angle(app, ui, clip, tl!("Pan Angle"), "reframe.reorient.pan", "yaw", "clip.360Reorient", view.reorient_yaw, -360.0..=360.0, &merge);
    angle(app, ui, clip, tl!("Tilt"), "reframe.reorient.tilt", "pitch", "clip.360Reorient", view.reorient_pitch, -360.0..=360.0, &merge);
    angle(app, ui, clip, crate::i18n::tr_ctx("360", "Roll"), "reframe.reorient.roll", "roll", "clip.360Reorient", view.reorient_roll, -360.0..=360.0, &merge);
    if Button::new(tl!("Reset"))
        .tooltip(tl!("Reset the view and the reorient; the output size, the lens calibration and the stabilization stay"))
        .automation_key("reframe.reorient.reset")
        .show(ui)
        .clicked()
    {
        command(app, "clip.360Reset", json!({"clip": clip.0, "what": "all"}));
    }
}

/// The Stabilization section: FlowState, its type, Direction Lock and Horizon Lock, as Studio's
/// Stabilization panel. The effects themselves land with the stabilization phase; the settings
/// are stored and shown from here.
fn stabilization(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, view: &View) {
    let mut flowstate = view.flowstate;
    let out = Switch::new(Bind::bound(&mut flowstate)).label(tl!("FlowState Stabilization")).automation_key("reframe.flowstate").show(ui);
    if out.value().is_some_and(|on| *on != view.flowstate) {
        command(app, "clip.360Stabilization", json!({"clip": clip.0, "flowstate": flowstate}));
    }
    let mut direction = view.direction_lock;
    let out = Switch::new(Bind::bound(&mut direction)).label(tl!("Direction Lock")).enabled(view.flowstate).automation_key("reframe.directionLock").show(ui);
    if out.value().is_some_and(|on| *on != view.direction_lock) {
        command(app, "clip.360Stabilization", json!({"clip": clip.0, "directionLock": direction}));
    }
    // The stabilization's Advanced translates under the "360" context: plain "Advanced" is the
    // Text to Speech panel's section.
    let modes = [
        ("standard", tl!("Standard")),
        ("advanced", crate::i18n::tr_ctx("360", "Advanced")),
        ("fpv", tl!("FPV")),
        ("tiltRecovery", tl!("Tilt Recovery")),
        ("jitter", tl!("Jitter")),
    ];
    let mut shown = view.stab_mode.clone();
    let out = Select::new(tl!("Type"), Bind::bound(&mut shown), &modes.iter().map(|(id, label)| Entry::new(id.to_string(), *label)).collect::<Vec<_>>())
        .sizing(Sizing::FillWidth)
        .automation_key("reframe.stabMode")
        .show(ui);
    if let Some(mode) = out.value().filter(|mode| **mode != view.stab_mode) {
        command(app, "clip.360Stabilization", json!({"clip": clip.0, "mode": mode}));
    }
    let locks = [Entry::new("off".to_string(), tl!("Off")), Entry::new("lock360".to_string(), tl!("360°")), Entry::new("lock45".to_string(), tl!("45°"))];
    let mut shown = view.horizon_lock.clone();
    let out = Segmented::new(tl!("Horizon Lock"), Bind::bound(&mut shown), &locks).sizing(Sizing::FillWidth).automation_key("reframe.horizonLock").show(ui);
    if let Some(mode) = out.value().filter(|mode| **mode != view.horizon_lock) {
        command(app, "clip.360HorizonLock", json!({"clip": clip.0, "mode": mode}));
    }
}

/// One output size half (Width or Height): `clip.360Output` needs both, so each field writes
/// its half with the other's as it stands.
#[allow(clippy::too_many_arguments)]
fn pixels(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    clip: ClipId,
    label: impl Into<Label>,
    key: &str,
    is_width: bool,
    value: u32,
    other: u32,
    merge_key: &str,
) {
    let mut shown = Some(f64::from(value));
    let out = NumberField::new(label, Bind::bound(&mut shown))
        .automation_key(key)
        .look(FieldLook::Inline)
        .fit(NumberFit::Value)
        .range(0.0..=11000.0)
        .step(1.0)
        .scrub_step(1.0)
        .fixed_decimals(0)
        .show(ui);
    for event in &out.edit.events {
        let v = event.value().copied().flatten().unwrap_or(f64::from(value));
        let v = v.round().clamp(0.0, 11000.0) as u32;
        let (w, h) = if is_width { (v, other) } else { (other, v) };
        let params = json!({"clip": clip.0, "width": w, "height": h});
        if let Err(error) = crate::value_edit::run(app, event, "clip.360Output", params, merge_key) {
            app.ui.status = error;
        }
    }
}

/// The Output section: the Flat view's output size in pixels.
fn output(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, view: &View) {
    let merge = format!("360Output:{}", clip.0);
    Row::new().show(ui, |ui, _| {
        pixels(app, ui, clip, tl!("Width"), "reframe.output.width", true, view.out_w, view.out_h, &merge);
        Text::new("×").show(ui);
        pixels(app, ui, clip, tl!("Height"), "reframe.output.height", false, view.out_h, view.out_w, &merge);
    });
    Text::new(tl!("0 in either half follows the fused frame's size")).shade(Shade::Muted).show(ui);
}

/// One of the bake Color suite's sliders: an integer NumberField writing `clip.360BakeSettings`'s
/// `param` on the clip, one gesture per undo step, on the panel's bake merge key.
#[allow(clippy::too_many_arguments)]
fn color_slider(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    clip: ClipId,
    label: impl Into<Label>,
    key: &str,
    param: &'static str,
    current: i32,
    range: RangeInclusive<i32>,
) {
    let merge = format!("360Bake:{}", clip.0);
    let mut shown = Some(f64::from(current));
    let out = NumberField::new(label, Bind::bound(&mut shown))
        .automation_key(key)
        .look(FieldLook::Inline)
        .fit(NumberFit::Value)
        .range(f64::from(*range.start())..=f64::from(*range.end()))
        .step(1.0)
        .scrub_step(2.0)
        .fixed_decimals(0)
        .show(ui);
    for event in &out.edit.events {
        let v = event.value().copied().flatten().unwrap_or(f64::from(current));
        let params = json!({"clip": clip.0, param: v});
        if let Err(error) = crate::value_edit::run(app, event, "clip.360BakeSettings", params, &merge) {
            app.ui.status = error;
        }
    }
}

/// The Bake section: the stitch type «Bake 360…» stitches with, Studio's Color suite and its
/// switches, and the recording's camera accessory — Studio's export panel's settings, per clip.
fn bake(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, view: &View) {
    let b = &view.bake;
    // The stitch type: the four the SDK stitches with; the clip's own setting, which the bake
    // command defaults to when its press names none.
    let types = [("template", tl!("Template")), ("optFlow", tl!("Optical Flow")), ("dynamicStitch", tl!("Dynamic Stitch")), ("aiStitch", tl!("AI Stitch"))];
    let mut shown = b.stitch_type.clone();
    let out = Select::new(tl!("Stitch Type"), Bind::bound(&mut shown), &types.iter().map(|(id, label)| Entry::new(id.to_string(), *label)).collect::<Vec<_>>())
        .sizing(Sizing::FillWidth)
        .automation_key("reframe.bake.stitchType")
        .show(ui);
    if let Some(t) = out.value().filter(|t| **t != b.stitch_type) {
        command(app, "clip.360BakeSettings", json!({"clip": clip.0, "stitchType": t}));
    }
    // Studio's Color suite: its eleven sliders, ten in [-100, 100] and Definition in [0, 100].
    Text::new(tl!("Color")).shade(Shade::Muted).show(ui);
    color_slider(app, ui, clip, tl!("Exposure"), "reframe.bake.exposure", "exposure", b.exposure, -100..=100);
    color_slider(app, ui, clip, tl!("Highlights"), "reframe.bake.highlights", "highlights", b.highlights, -100..=100);
    color_slider(app, ui, clip, tl!("Shadows"), "reframe.bake.shadows", "shadows", b.shadows, -100..=100);
    color_slider(app, ui, clip, tl!("Contrast"), "reframe.bake.contrast", "contrast", b.contrast, -100..=100);
    color_slider(app, ui, clip, tl!("Brightness"), "reframe.bake.brightness", "brightness", b.brightness, -100..=100);
    color_slider(app, ui, clip, tl!("Black Point"), "reframe.bake.blackpoint", "blackpoint", b.blackpoint, -100..=100);
    color_slider(app, ui, clip, tl!("Saturation"), "reframe.bake.saturation", "saturation", b.saturation, -100..=100);
    color_slider(app, ui, clip, tl!("Vibrance"), "reframe.bake.vibrance", "vibrance", b.vibrance, -100..=100);
    color_slider(app, ui, clip, tl!("Warmth"), "reframe.bake.warmth", "warmth", b.warmth, -100..=100);
    color_slider(app, ui, clip, tl!("Tint"), "reframe.bake.tint", "tint", b.tint, -100..=100);
    color_slider(app, ui, clip, tl!("Definition"), "reframe.bake.definition", "definition", b.definition, 0..=100);
    // ColorPlus and its strength, then the three switches.
    let mut color_plus = b.color_plus;
    let out = Switch::new(Bind::bound(&mut color_plus)).label(tl!("ColorPlus")).automation_key("reframe.bake.colorPlus").show(ui);
    if out.value().is_some_and(|on| *on != b.color_plus) {
        command(app, "clip.360BakeSettings", json!({"clip": clip.0, "colorPlus": color_plus}));
    }
    let mut strength = Some(b.color_plus_strength);
    let out = NumberField::new(tl!("ColorPlus Strength"), Bind::bound(&mut strength))
        .automation_key("reframe.bake.colorPlusStrength")
        .look(FieldLook::Inline)
        .fit(NumberFit::Value)
        .range(0.0..=2.0)
        .step(0.05)
        .scrub_step(0.05)
        .fixed_decimals(2)
        .show(ui);
    for event in &out.edit.events {
        let v = event.value().copied().flatten().unwrap_or(b.color_plus_strength);
        let params = json!({"clip": clip.0, "colorPlusStrength": v});
        if let Err(error) = crate::value_edit::run(app, event, "clip.360BakeSettings", params, &format!("360Bake:{}", clip.0)) {
            app.ui.status = error;
        }
    }
    let mut deflicker = b.deflicker;
    let out = Switch::new(Bind::bound(&mut deflicker)).label(tl!("Deflicker")).automation_key("reframe.bake.deflicker").show(ui);
    if out.value().is_some_and(|on| *on != b.deflicker) {
        command(app, "clip.360BakeSettings", json!({"clip": clip.0, "deflicker": deflicker}));
    }
    let mut defringe = b.defringe;
    let out = Switch::new(Bind::bound(&mut defringe)).label(tl!("Defringe")).automation_key("reframe.bake.defringe").show(ui);
    if out.value().is_some_and(|on| *on != b.defringe) {
        command(app, "clip.360BakeSettings", json!({"clip": clip.0, "defringe": defringe}));
    }
    // The recording's accessory: the lens correction the stitcher applies for the housing it was
    // shot through. The picker's values are the SDK's raw accessory numbers.
    let entries = ACCESSORY_TABLE.iter().map(|a| Entry::new(a.raw.to_string(), crate::i18n::tr_ctx("360", a.name))).collect::<Vec<_>>();
    let current = b.accessory.to_string();
    let mut shown = current.clone();
    let out = Select::new(tl!("Accessory"), Bind::bound(&mut shown), &entries).sizing(Sizing::FillWidth).automation_key("reframe.bake.accessory").show(ui);
    if let Some(raw) = out.value().filter(|raw| **raw != current)
        && let Ok(raw) = raw.parse::<i32>()
    {
        command(app, "clip.360BakeSettings", json!({"clip": clip.0, "accessory": raw}));
    }
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, _rect: egui::Rect) {
    let Some(clip) = target(app) else {
        super::empty_state(tl!("Select a 360 clip in the timeline to reframe it")).show(ui);
        return;
    };
    let info = match app.session.execute("clip.360Info", json!({"clip": clip.0})) {
        Ok(info) => info,
        Err(error) => {
            app.ui.status = error.to_string();
            Value::Null
        }
    };
    let name = app.session.active_sequence().and_then(|q| q.find_item(clip)).map(|(_, it)| it.name.clone()).unwrap_or_default();
    let view = View::of(&info);
    Stack::new().fill().pad(Pad::Regular).scroll(Scroll::vertical()).show(ui, |ui, _| {
        TitleRow::new(name.clone()).strength(HeaderStrength::Strong).show(ui);
        viewfinder(app, ui, clip, &view, "reframe.viewfinder", Sizing::FillWidth);
        presets(app, ui, clip);
        section(app, ui, "View", |app, ui| view_angles(app, ui, clip, &view));
        section(app, ui, "Keyframes", |app, ui| keyframe_controls(app, ui, clip, &view, "reframe.keyframes"));
        section(app, ui, "Reorient", |app, ui| reorient(app, ui, clip, &view));
        section(app, ui, "Stabilization", |app, ui| stabilization(app, ui, clip, &view));
        section(app, ui, "Output", |app, ui| output(app, ui, clip, &view));
        section(app, ui, "Bake", |app, ui| bake(app, ui, clip, &view));
    });
}
