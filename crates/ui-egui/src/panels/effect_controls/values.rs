//! The value cells of an Effect Controls row.

use craft::behavior::{EditEvent, EditEvents, IconId};
use craft::color_ui::ui::{ColorPopover, PickedColor};
use craft::font_manager::{Catalog, picker::FontPicker};
use craft::theme::Srgba;
use craft::ui::buttons::ToggleButton;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, LabelKind, Props as _, Show as _, ShowContainer as _, SideLabel, Sizing};
use craft::ui::display::Text;
use craft::ui::form::Field;
use craft::ui::layout_components::Row;
use craft::ui::pickers::Select;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::UnitKind;
use craft::ui::text::{FieldLook, NumberField, NumberFit, TextField};
use filmcraft_project::{ClipId, ParamDef, ParamKind, ParamValue, TransitionId};
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// What a value cell edits: a parameter of an effect (or of one of its masks), or of a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParamTarget {
    /// A parameter of effect `idx` on `clip`, or of its mask `mask`.
    Effect {
        /// The clip.
        clip: ClipId,
        /// The effect's index on the clip.
        idx: usize,
        /// The mask the parameter belongs to, when it is a mask's.
        mask: Option<usize>,
    },
    /// A parameter of a transition.
    Transition {
        /// The transition.
        id: TransitionId,
        /// What its automation keys begin with.
        key: &'static str,
        /// Bound only newly edited axes of an iris centre to the picture.
        bound_center: bool,
    },
}

/// The DSP-sanitized choice index for direct audio mappings whose DSP clamps an out-of-range saved
/// index to its last option instead of falling back to the project parameter's default.
fn dsp_direct_choice(effect: &str, id: &str, value: u32) -> Option<u32> {
    let dsp = match (effect, id) {
        ("chorus_flanger", "mode") => "chorus_flanger",
        ("convolution_reverb", "impulse") => "convolution_reverb",
        ("parametric_eq", "hp_slope" | "lp_slope") => "parametric_eq_full",
        ("notch", "width") => "notch_filter",
        ("scientific_filter", "type" | "mode") => "scientific_filter",
        ("fft_filter", "interp") => "fft_filter",
        ("distortion", "curve") => "distortion",
        ("guitar_suite", "dist_type" | "amp" | "filter") => "guitar_suite",
        ("mastering", "exciter_mode") => "mastering",
        ("vocal_enhancer", "mode") => "vocal_enhancer",
        _ => return None,
    };
    let spec = filmcraft_audio_dsp::effect_info(dsp)?.params.iter().find(|p| p.id == id)?;
    Some(spec.sanitize(value as f32) as u32)
}

/// The choice index to show: `value` when in bounds, else the default when in bounds, else the
/// first choice. `default` is the parameter's default value. The radial wipe legacy renderer
/// treats an out-of-range direction as its Centre full-turn fallback, so show Centre there.
fn choice_selected(options: &[&str], value: u32, default: &ParamValue, effect: Option<&str>, id: &str) -> u32 {
    if (value as usize) < options.len() {
        value
    } else if effect == Some("radial_wipe_legacy") && id == "direction" && options.len() > 4 {
        4
    } else if effect == Some("radial_wipe") && id == "style" {
        // The renderer only treats Choice(1) as Iris; every other out-of-range value draws Corner Sweep.
        0
    } else if effect == Some("vr_color_gradients") && id == "point_count" && !options.is_empty() {
        // The renderer clamps the saved index to the last gradient point.
        options.len() as u32 - 1
    } else if id == "antialias" && options.len() == 4 {
        // Wipe and iris transitions clamp the saved index to High.
        3
    } else if let Some(effective) = match (effect, id) {
        // Renderer clamp/fallback rules for out-of-range saved choices.
        // Move and Spin's renderer treats an out-of-range easing as Linear.
        (Some("move"), "easing") | (Some("spin"), "easing") => Some(0),
        // Analog Delay's DSP clamps the mode to Analog.
        (Some("analog_delay"), "mode") => Some(2),
        (Some("auto_reframe"), "preset") => Some(2),
        (Some("auto_reframe"), "aspect") => Some(4),
        (Some("auto_align"), "horizontal") | (Some("auto_align"), "vertical") => Some(0),
        (Some("video_limiter"), "compression") => Some(4),
        (Some("video_limiter"), "axis") => Some(2),
        (Some("bokeh_blur"), "shape") => Some(5),
        (Some("turbulent_displace"), "pinning") | (Some("warp_stabilizer"), "framing") => Some(0),
        (Some("turbulent_displace"), "displacement") => Some(8),
        (Some("speech_enhance"), "tone") => Some(1),
        (Some("metadata_burnin"), "time_format") => Some(3),
        (Some("metadata_burnin"), "source") => Some(5),
        (Some("metadata_burnin"), "alignment") => Some(6),
        (Some("logo_cutout"), "background") => Some(2),
        (Some("cell_pattern"), "pattern") => Some(7),
        (Some("glint"), "rays") => Some(3),
        (Some("simple_text"), "font") => Some(1),
        // The renderer only treats Choice(1) as Roll / Perspective; anything else draws Cube / Stepped.
        (Some("roll_3d"), "style") | (Some("plateau_wipe"), "style") => Some(0),
        (Some("stroke"), "position") => Some(2),
        (Some("paint_bucket"), "selector") => Some(3),
        (Some("checkerboard"), "mode") => Some(5),
        (Some("split"), "orientation") | (Some("louver"), "orientation") => Some(1),
        (Some("barn_doors"), "orientation") => Some(0),
        (Some("cineon_converter"), "conversion") => Some(2),
        _ => None,
    } {
        effective.min(options.len().saturating_sub(1) as u32)
    } else if let Some(effective) = effect.and_then(|effect| dsp_direct_choice(effect, id, value)) {
        // Direct audio effects hand the choice index to the DSP, which clamps it to its own last
        // option; show that effective option without changing the saved value.
        effective.min(options.len().saturating_sub(1) as u32)
    } else {
        match default {
            ParamValue::Choice(d) if (*d as usize) < options.len() => *d,
            _ => 0,
        }
    }
}

/// The label of an out-of-range saved choice that rendering does not map to a valid option, if
/// this parameter shows one; `None` when the renderer's effective option is shown instead.
fn invalid_choice_label(effect: Option<&str>, id: &str, value: u32) -> Option<String> {
    match (effect, id) {
        (Some("video_limiter"), "clip_level") => Some(format!("{} IRE (invalid)", 100u64 + u64::from(value))),
        (Some("invert"), "channel") | (Some("lightning"), "mode") | (Some("lens_flare"), "lens_type") => Some(format!("{value} (invalid)")),
        _ => None,
    }
}

/// The value cell for `pd` showing `value`.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, target: &ParamTarget, pd: &ParamDef, value: &ParamValue) {
    let effect = match target {
        ParamTarget::Effect { clip, idx, .. } => {
            app.session.active_sequence().and_then(|s| s.find_item(*clip)).and_then(|(_, it)| it.effects.get(*idx)).map(|e| {
                (
                    e.effect.clone(),
                    e.param("font").and_then(|p| match &p.value {
                        ParamValue::Text(s) => Some(s.clone()),
                        _ => None,
                    }),
                )
            })
        }
        ParamTarget::Transition { .. } => None,
    };
    let effect_name = match target {
        ParamTarget::Effect { .. } => effect.as_ref().map(|(name, _)| name.clone()),
        ParamTarget::Transition { id, .. } => app.session.active_sequence().and_then(|seq| {
            seq.all_tracks()
                .flat_map(|track| track.transitions.iter())
                .find(|transition| transition.id == *id)
                .map(|transition| transition.effect.effect.clone())
        }),
    };
    let pkey = match target {
        ParamTarget::Effect { mask: Some(mask), .. } => format!("mask{mask}.{}", pd.id),
        _ => pd.id.to_owned(),
    };
    let key = match (&effect, target) {
        (Some((effect, _)), _) => format!("effectControls.{effect}.{pkey}"),
        (None, ParamTarget::Transition { key, .. }) => format!("{key}.param.{}", pd.id),
        _ => format!("effectControls.{pkey}"),
    };
    let label = super::rows::param_label(pd);
    let text_key = match target {
        ParamTarget::Effect { idx, .. } if effect.as_ref().is_some_and(|(name, _)| name == filmcraft_project::graphic::TEXT_LAYER) => {
            format!("effectControls.text.{idx}.{}", pd.id)
        }
        _ => key.clone(),
    };
    match (&pd.kind, value) {
        (ParamKind::Float { min, max, soft_min, soft_max, unit, decimals }, ParamValue::Float(v)) => {
            // Older transitions can store a fractional seed. Show the integer the renderer
            // samples (including its f32 conversion) without rewriting the saved edit.
            let shown = if matches!(target, ParamTarget::Transition { .. }) && pd.id == "seed" { f64::from((*v as f32).max(0.0).trunc()) } else { *v };
            let events = NumberField::new(label, Bind::given(Some(shown)))
                .range(*min..=*max)
                .step(10_f64.powi(-i32::from(*decimals)))
                .scrub_step(((soft_max - soft_min) / 400.0).max(0.01))
                .unit(*unit)
                .look(FieldLook::Inline)
                .fit(NumberFit::Value)
                .automation_key(key)
                .show(ui)
                .edit
                .events;
            apply(app, target, pd.id, events.filter_map(|v| v.map(|v| json!(v))), json!(v));
        }
        (ParamKind::Angle, ParamValue::Float(v)) => {
            let events = NumberField::new(label, Bind::given(Some(*v)))
                .range(-36000.0..=36000.0)
                .step(0.1)
                .scrub_step(0.5)
                .unit_kind(UnitKind::Degrees)
                .look(FieldLook::Inline)
                .fit(NumberFit::Value)
                .automation_key(key)
                .show(ui)
                .edit
                .events;
            apply(app, target, pd.id, events.filter_map(|v| v.map(|v| json!(v))), json!(v));
        }
        (ParamKind::Point, ParamValue::Vec2(p)) => {
            // A transition's unset center follows the frame. Editing one axis must send
            // the other axis as a coordinate too, since JSON cannot carry the NaN default.
            let mut p = *p;
            let mut limits = None;
            if matches!(target, ParamTarget::Transition { .. })
                && pd.id == "center"
                && let Some(seq) = app.session.active_sequence()
            {
                if matches!(target, ParamTarget::Transition { bound_center: true, .. }) {
                    limits = Some([f64::from(seq.settings.width), f64::from(seq.settings.height)]);
                }
                if !p.x.is_finite() {
                    p.x = f64::from(seq.settings.width) / 2.0;
                }
                if !p.y.is_finite() {
                    p.y = f64::from(seq.settings.height) / 2.0;
                }
            }
            Row::new().show(ui, |ui, _| {
                for (axis, current, other) in [("x", p.x, p.y), ("y", p.y, p.x)] {
                    let range = limits.map_or(-100_000.0..=100_000.0, |[w, h]| 0.0..=if axis == "x" { w } else { h });
                    let events = NumberField::new(format!("{label} {axis}"), Bind::given(Some(current)))
                        .range(range)
                        .step(0.1)
                        .scrub_step(1.0)
                        .look(FieldLook::Inline)
                        .fit(NumberFit::Value)
                        .automation_key(format!("{key}.{axis}"))
                        .show(ui)
                        .edit
                        .events;
                    let pair = |v| if axis == "x" { json!([v, other]) } else { json!([other, v]) };
                    apply(app, target, pd.id, events.filter_map(|v| v.map(pair)), json!([p.x, p.y]));
                }
            });
        }
        // Color Grading's Shadows / Midtones / Highlights wheels: the puck's offset as X and Y in
        // −1..1, kept inside the unit disc the Color Grading panel's wheel writes (they showed
        // `Vec2(..)`, #4623)
        (ParamKind::Wheel, ParamValue::Vec2(p)) => {
            let p = *p;
            Row::new().show(ui, |ui, _| {
                for (axis, name, current, other) in [("x", "X", p.x, p.y), ("y", "Y", p.y, p.x)] {
                    let events = NumberField::new(format!("{label} {name}"), Bind::given(Some(current)))
                        .range(-1.0..=1.0)
                        .step(0.01)
                        .scrub_step(0.005)
                        .look(FieldLook::Inline)
                        .fit(NumberFit::Value)
                        .automation_key(format!("{key}.{axis}"))
                        .show(ui)
                        .edit
                        .events;
                    let pair = |v| if axis == "x" { wheel_offset(v, other) } else { wheel_offset(other, v) };
                    // a step on an axis that already reads its limit (X shows 1.00 while 0.996 is stored) would only
                    // rescale the stored pair below what is shown: it applies nothing
                    let shown = |[x, y]: [f64; 2]| format!("{x:.2}, {y:.2}");
                    let pinned = |e: &EditEvent<f64>| {
                        matches!(e, EditEvent::Set { .. }) && e.value().is_some_and(|v| v.abs() >= 1.0 && shown(pair(*v)) == shown([p.x, p.y]))
                    };
                    let events: EditEvents<f64> = events.filter_map(|v| v).iter().filter(|e| !pinned(e)).cloned().collect();
                    apply(app, target, pd.id, events.map(|v| json!(pair(v))), json!([p.x, p.y]));
                }
            });
        }
        (ParamKind::Bool, ParamValue::Bool(v)) => {
            // The row's name is the check box's visible label: the box names itself without showing it again.
            let shown = Field::new(label)
                .side(SideLabel::new().kind(LabelKind::Hidden))
                .sizing(Sizing::Content)
                .show(ui, |ui, _| Checkbox::new(Bind::given(*v)).automation_key(key.clone()).show(ui).events);
            if let Some(events) = shown.inner {
                apply(app, target, pd.id, events.map(|v| json!(v)), json!(v));
            }
        }
        (ParamKind::Choice(options), ParamValue::Choice(v)) => {
            let invalid = (*v as usize) >= options.len() && invalid_choice_label(effect_name.as_deref(), pd.id, *v).is_some();
            let selected = if invalid { *v } else { choice_selected(options, *v, &pd.default, effect_name.as_deref(), pd.id) };
            let entries: Vec<_> = options
                .iter()
                .enumerate()
                .map(|(i, name)| Entry::new(i as u32, crate::i18n::t(name).to_owned()).key(format!("option.{i}")))
                .chain(invalid.then(|| {
                    Entry::new(*v, invalid_choice_label(effect_name.as_deref(), pd.id, *v).unwrap_or_else(|| format!("{v} (invalid)")))
                        .key(format!("option.{}", *v))
                }))
                .collect();
            let events = Select::new(label, Bind::given(selected), &entries)
                .look(craft::ui::pickers::SelectLook::Fitted)
                .sizing(Sizing::Content)
                // A small box, as production's, that stands inside the property row.
                .size(craft::theme::ControlSize::Sm)
                .automation_key(key)
                .show(ui)
                .events;
            apply(app, target, pd.id, events.map(|v| json!(v)), json!(v));
        }
        (ParamKind::Color, ParamValue::Color(c)) => {
            let color = PickedColor::rgb(Srgba::rgb(c[0], c[1], c[2]));
            let picker_key = key.clone();
            Row::new().show(ui, |ui, _| {
                let picker_key = picker_key.clone();
                let events = ColorPopover::new(label.clone(), Bind::given(color))
                    .automation_key(format!("{key}.swatch"))
                    .picker(move |p| p.automation_key(picker_key.clone()))
                    .show(ui)
                    .events;
                apply(app, target, pd.id, events.map(|v| json!([v.color.r, v.color.g, v.color.b, c[3]])), json!(c));
                if let ParamTarget::Effect { clip, idx, mask } = target {
                    let drop_target = crate::state::Eyedropper { clip: clip.0, effect: *idx, param: pd.id.to_owned(), mask: *mask };
                    let armed = app.ui.eyedropper.as_ref() == Some(&drop_target);
                    let toggle = ToggleButton::new(tl!("Eyedropper (pick a color from the Program monitor)"), Bind::given(armed))
                        .icon(IconSpec::svg(IconId::new("eyedropper")))
                        .icon_only()
                        .automation_key(format!("{key}.eyedropper"))
                        .show(ui);
                    if let Some(on) = toggle.value().copied() {
                        if on {
                            crate::panels::eyedropper::arm(app, drop_target);
                        } else {
                            crate::panels::eyedropper::disarm(app);
                        }
                    }
                }
                // The colour's hex digits after the swatch and the eyedropper, as production's colour row.
                let hex = TextField::hex(label.clone(), Bind::given(Srgba::rgb(c[0], c[1], c[2]).to_rgba()))
                    .sizing(Sizing::Content)
                    .automation_key(format!("{key}.hex"))
                    .show(ui)
                    .events;
                apply(
                    app,
                    target,
                    pd.id,
                    hex.map(|v| {
                        let s = Srgba::from(v);
                        json!([s.r, s.g, s.b, c[3]])
                    }),
                    json!(c),
                );
            });
        }
        (ParamKind::Path, _) => {
            if let ParamTarget::Effect { clip, idx, mask } = target {
                // The track buttons and the tracking-method button stand in one line.
                Row::new().show(ui, |ui, _| crate::panels::masks::path_value(app, ui, *clip, *idx, *mask));
            }
        }
        (ParamKind::Text, ParamValue::Text(current))
            if effect.as_ref().is_some_and(|(name, _)| name == filmcraft_project::graphic::TEXT_LAYER) && pd.id == "font" =>
        {
            let mut shown = current.clone();
            let output = FontPicker::new(label, Bind::bound(&mut shown), Catalog::global()).automation_key(text_key).show(ui);
            apply(app, target, pd.id, output.edit.events.map(|v| json!(v)), json!(current));
        }
        (ParamKind::Text, ParamValue::Text(current))
            if effect.as_ref().is_some_and(|(name, _)| name == filmcraft_project::graphic::TEXT_LAYER) && pd.id == "font_style" =>
        {
            let family = effect.as_ref().and_then(|(_, family)| family.as_deref()).unwrap_or("");
            let mut styles: Vec<String> = filmcraft_text::families().into_iter().find(|(name, _)| name == family).map(|(_, styles)| styles).unwrap_or_default();
            for extra in ["Bold", "Italic", "Bold Italic"] {
                if !styles.iter().any(|s| s == extra) {
                    styles.push(extra.to_owned());
                }
            }
            let entries: Vec<_> = styles.into_iter().map(|style| Entry::new(style.clone(), style.clone()).key(format!("option.{style}"))).collect();
            let events = Select::new(label, Bind::given(current.clone()), &entries)
                .look(craft::ui::pickers::SelectLook::Fitted)
                .sizing(Sizing::Content)
                // A small box, as production's, that stands inside the property row.
                .size(craft::theme::ControlSize::Sm)
                .automation_key(text_key)
                .show(ui)
                .events;
            apply(app, target, pd.id, events.map(|v| json!(v)), json!(current));
        }
        (ParamKind::Text, ParamValue::Text(current)) if pd.id.ends_with("_lut") => {
            let entries = crate::panels::lumetri::lut_entries(app, pd.id == "input_lut");
            let selected = crate::panels::lumetri::LutPick::Lut(current.clone());
            // Fitted to the choice it shows, as the other menus of the rows, so the row keeps its name beside it.
            let events = Select::new(label, Bind::given(selected), &entries)
                .look(craft::ui::pickers::SelectLook::Fitted)
                .sizing(Sizing::Content)
                // A small box, as production's, that stands inside the property row.
                .size(craft::theme::ControlSize::Sm)
                .automation_key(key)
                .show(ui)
                .events;
            for event in events {
                match event.value() {
                    Some(crate::panels::lumetri::LutPick::Browse) => browse_lut(app, target, pd),
                    Some(crate::panels::lumetri::LutPick::Lut(_)) | None => {
                        if let Some(event) = event.filter_map(|pick: crate::panels::lumetri::LutPick| match pick {
                            crate::panels::lumetri::LutPick::Lut(r) => Some(json!(r)),
                            _ => None,
                        }) {
                            apply(app, target, pd.id, event.into(), json!(current));
                        }
                    }
                }
            }
        }
        (ParamKind::Text, ParamValue::Text(current)) => {
            let events = TextField::new(label, Bind::given(current.clone())).select_on_focus().submits().automation_key(text_key).show(ui).events;
            for event in events {
                // a commit that changed nothing (the field lost focus) makes no undo step
                if matches!(event, EditEvent::Commit { .. } | EditEvent::Set { .. }) && event.value() != Some(current) {
                    apply(app, target, pd.id, event.map(|v| json!(v)).into(), json!(current));
                }
            }
        }
        _ => {
            Text::new(super::param_text(&app.session.project, pd.id, value)).show(ui);
        }
    }
}

fn apply(app: &mut FilmcraftApp, target: &ParamTarget, param: &str, events: EditEvents<Value>, before: Value) {
    let (command, key) = match target {
        ParamTarget::Effect { clip, idx, .. } => ("effects.setParam", format!("param:{}:{idx}:{param}", clip.0)),
        ParamTarget::Transition { id, .. } => ("sequence.setTransition", format!("transition:{}", id.0)),
    };
    for event in events {
        let value = event.value().cloned().unwrap_or_else(|| before.clone());
        let params = match target {
            ParamTarget::Effect { clip, idx, mask } => {
                let mut p = json!({"clip": clip.0, "effect": idx, "param": param, "value": value});
                if let Some(mask) = mask {
                    p["mask"] = json!(mask);
                }
                p
            }
            ParamTarget::Transition { id, .. } => json!({"transition": id.0, "params": {(param): value}}),
        };
        if let Err(err) = crate::value_edit::run(app, &event, command, params, &key) {
            app.ui.status = err;
        }
    }
}

/// A colour wheel offset scaled back onto the unit disc when it is longer than 1, as the Color
/// Grading panel's wheel limits it (and the renderer ignores anything past it).
fn wheel_offset(x: f64, y: f64) -> [f64; 2] {
    let len = x.hypot(y);
    if len > 1.0 { [x / len, y / len] } else { [x, y] }
}

fn browse_lut(app: &mut FilmcraftApp, target: &ParamTarget, pd: &ParamDef) {
    let ParamTarget::Effect { clip, idx, mask } = *target else { return };
    let (param, label) = (pd.id.to_owned(), pd.label);
    // The picker answers on a later pass: the LUT goes to slot `idx` only while the clip still has the effects it had
    // when the picker opened, so an effect that moved into the slot meanwhile is not the one that gets it.
    let effects_of = move |app: &FilmcraftApp| {
        app.session.active_sequence().and_then(|q| q.find_item(clip)).map(|(_, it)| it.effects.iter().map(|e| e.effect.clone()).collect::<Vec<_>>())
    };
    let opened = effects_of(app);
    app.pick_ui(craft::host::PickRequest::open("lut").filter(tl!("LUT"), &["cube", "3dl"]), move |app, picked| {
        let Some(path) = picked.first_path() else { return };
        if opened.is_none() || effects_of(app) != opened {
            app.ui.status = tl!("The clip's effects changed while the LUT was chosen; the LUT was not set.").to_string();
            return;
        }
        let result = app.session.edit_group(label, |session| {
            let reference = session.execute("lut.import", json!({"path": path}))?["ref"].clone();
            let mut params = json!({"clip": clip.0, "effect": idx, "param": param, "value": reference});
            if let Some(mask) = mask {
                params["mask"] = json!(mask);
            }
            session.execute("effects.setParam", params)
        });
        if let Err(err) = result {
            app.ui.status = err.to_string();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_range_transition_styles_show_the_rendered_option() {
        for (effect, options) in [("roll_3d", ["Cube", "Roll"]), ("plateau_wipe", ["Stepped", "Perspective"])] {
            for (saved, shown) in [(0, 0), (1, 1), (2, 0), (u32::MAX, 0)] {
                assert_eq!(choice_selected(&options, saved, &ParamValue::Choice(1), Some(effect), "style"), shown, "{effect} {saved}");
            }
        }
    }
}

#[cfg(test)]
mod wheel_offset_tests {
    use super::wheel_offset;
    use filmcraft_project::ParamValue;

    #[test]
    fn wheel_offsets_stay_inside_the_unit_disc() {
        assert_eq!(wheel_offset(0.4, -0.25), [0.4, -0.25]);
        assert_eq!(wheel_offset(1.0, 0.0), [1.0, 0.0]);
        // a corner: each axis at its limit is a vector of length √2
        let [x, y] = wheel_offset(1.0, 1.0);
        assert!((x - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-12 && (y - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-12, "{x}, {y}");
        let [x, y] = wheel_offset(-0.9, 0.9);
        assert!((x.hypot(y) - 1.0).abs() < 1e-12 && x < 0.0 && (x + y).abs() < 1e-12, "{x}, {y}");
    }

    #[test]
    fn a_point_reads_as_x_and_y() {
        // #4623: a point read as `Vec2(Vec2 { x: 0.0, y: 0.0 })`
        let p = filmcraft_project::Project::default();
        assert_eq!(super::super::param_text(&p, "wheel_shadows", &ParamValue::Vec2(filmcraft_geom::Vec2::new(0.0, -0.25))), "0.00, -0.25");
    }
}
