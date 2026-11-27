//! The selected clip's compact Properties inspector.

use craft::behavior::IconId;
use craft::timeline::ui::KeyframeNavigator;
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{Bind, Props as _, Scroll, Show as _, ShowContainer as _, clicked};
use craft::ui::form::Field;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::patterns::panels::Inspector;
use craft::ui::primitives::IconSpec;
use craft::ui::sections::Section;
use craft::ui::style::DataColor;
use craft::ui::text::{FieldLook, NumberField};
use filmcraft_project::{ClipId, ParamValue, TrackItem, TrackKind};
use filmcraft_time::Tick;
use serde_json::json;

use super::{effect_time_now, selected_clips, timeline_time_of};
use crate::FilmcraftApp;

fn command(app: &mut FilmcraftApp, name: &str, params: serde_json::Value) -> bool {
    match app.session.execute(name, params) {
        Ok(_) => true,
        Err(error) => {
            app.ui.status = error.to_string();
            false
        }
    }
}

fn properties_nav(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, mt: Tick, effect: &str, param: &str) {
    let p = it.effect(effect).and_then(|e| e.param(param));
    let previous = p.and_then(|p| p.prev_keyframe(mt));
    let next = p.and_then(|p| p.next_keyframe(mt));
    let at_key = p.is_some_and(|p| p.keyframes.iter().any(|k| k.time == mt));
    let label = filmcraft_project::find_effect(effect).and_then(|definition| definition.param(param)).map_or(param, |definition| definition.label);
    let out = KeyframeNavigator::new(crate::i18n::t(label).to_owned(), previous.is_some(), next.is_some(), at_key)
        .automation_key(format!("properties.{effect}.{param}"))
        .animated(p.is_some_and(|p| p.is_animated()))
        .show(ui);
    if out.previous
        && let Some(key) = previous
    {
        command(app, "playhead.set", json!({"time": timeline_time_of(it, key).0}));
    }
    if out.next
        && let Some(key) = next
    {
        command(app, "playhead.set", json!({"time": timeline_time_of(it, key).0}));
    }
    if out.toggle {
        if it.effect(effect).is_none() && !command(app, "effects.apply", json!({"clips": [clip.0], "effect": effect})) {
            return;
        }
        command(app, "effects.addKeyframe", json!({"clip": clip.0, "effect": effect, "param": param}));
    }
}

fn number(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    clip: ClipId,
    it: &TrackItem,
    effect: &str,
    param: &str,
    label: &str,
    value: f64,
    other: Option<(usize, f64)>,
    range: (f64, f64),
    step: f64,
    decimals: usize,
    unit: &str,
) {
    let mut shown = Some(value);
    let key = match other {
        Some((0, _)) => format!("properties.{effect}.{param}.value.x"),
        Some(_) => format!("properties.{effect}.{param}.value.y"),
        None => format!("properties.{effect}.{param}.value"),
    };
    let out = NumberField::new(label.to_string(), Bind::bound(&mut shown))
        .automation_key(key)
        .look(FieldLook::Inline)
        .range(range.0..=range.1)
        .scrub_step(step)
        .fixed_decimals(decimals)
        .unit(unit.to_string())
        .show(ui);
    let mut applied = it.effect(effect).is_some();
    for event in &out.edit.events {
        let v = event.value().copied().flatten().unwrap_or(value);
        let value = match other {
            Some((0, y)) => json!([v, y]),
            Some((_, x)) => json!([x, v]),
            None => json!(v),
        };
        if !applied && matches!(event, craft::behavior::EditEvent::Begin { .. } | craft::behavior::EditEvent::Set { .. }) {
            applied = command(app, "effects.apply", json!({"clips": [clip.0], "effect": effect}));
            if !applied {
                return;
            }
        }
        let params = json!({"clip": clip.0, "effect": effect, "param": param, "value": value});
        if let Err(error) = crate::value_edit::run(app, event, "effects.setParam", params, &format!("param:{}:{effect}:{param}", clip.0)) {
            app.ui.status = error;
        }
    }
}

fn row(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    clip: ClipId,
    it: &TrackItem,
    mt: Tick,
    effect: &str,
    param: &str,
    label: &str,
    range: (f64, f64),
    step: f64,
    decimals: usize,
    unit: &str,
    nav: bool,
) {
    let value = it.effect(effect).and_then(|e| e.param(param)).map(|p| p.value_at(mt)).unwrap_or(ParamValue::Float(0.0));
    Field::new(label.to_string()).show(ui, |ui, _| {
        Row::new().show(ui, |ui, _| {
            match &value {
                ParamValue::Float(v) => number(app, ui, clip, it, effect, param, label, *v, None, range, step, decimals, unit),
                ParamValue::Vec2(v) => {
                    number(app, ui, clip, it, effect, param, &format!("{label} X"), v.x, Some((0, v.y)), range, step, 0, " X");
                    number(app, ui, clip, it, effect, param, &format!("{label} Y"), v.y, Some((1, v.x)), range, step, 0, " Y");
                }
                _ => {}
            }
            if nav {
                properties_nav(app, ui, clip, it, mt, effect, param);
            }
        });
    });
}

fn section(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    name: &str,
    clip: ClipId,
    it: &TrackItem,
    reset_effect: &str,
    mut body: impl FnMut(&mut FilmcraftApp, &mut egui::Ui),
) {
    let key = format!("props:{name}");
    let mut open = !app.ui.collapsed_fx.contains(&key);
    let index = it.effects.iter().position(|e| e.effect == reset_effect);
    let mut reset = false;
    Section::new(crate::i18n::t(name).to_owned())
        .automation_key(format!("properties.section.{name}"))
        .open(Bind::bound(&mut open))
        .controls(|ui, _| {
            if index.is_some() {
                reset = clicked(&IconButton::new(IconId::new("reset")).label(tl!("Reset")).show(ui));
            }
        })
        .show(ui, |ui, _| body(app, ui));
    if open {
        app.ui.collapsed_fx.retain(|k| k != &key);
    } else if !app.ui.collapsed_fx.contains(&key) {
        app.ui.collapsed_fx.push(key);
    }
    if reset && let Some(index) = index {
        command(app, "effects.reset", json!({"clip": clip.0, "index": index}));
    }
}

/// Shows the selected clip's Properties inspector.
pub fn properties_panel(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    let clips = selected_clips(app);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("props-clip"));
    let Some((clip, it, kind)) = clips.first().cloned() else {
        Inspector::new(tl!("Properties")).empty(tl!("Select a clip to see its properties")).show(&mut child, |_, _| {});
        return;
    };
    let ph = app.session.playhead();
    let mt = effect_time_now(&it, ph);
    let rgb = app.session.prefs.labels.rgb(it.label);
    let icon = IconSpec::svg(IconId::new("square")).data_color(DataColor::new(egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2])));
    Inspector::new(tl!("Properties")).target(clip.0).header(it.name.clone()).icon(icon).show(&mut child, |ui, _| {
        Stack::new().scroll(Scroll::vertical()).show(ui, |ui, _| {
            if kind == TrackKind::Video {
                section(app, ui, "Transform", clip, &it, "motion", |app, ui| {
                    for (label, param, unit, step, range, decimals) in [
                        (tl!("Position"), "position", "", 1.0, (-100_000.0, 100_000.0), 0),
                        (tl!("Anchor point"), "anchor", "", 1.0, (-100_000.0, 100_000.0), 0),
                        (tl!("Scale"), "scale", " %", 0.5, (0.0, 10000.0), 0),
                        (tl!("Rotation"), "rotation", " °", 0.5, (-36000.0, 36000.0), 1),
                    ] {
                        row(app, ui, clip, &it, mt, "motion", param, label, range, step, decimals, unit, true);
                    }
                    row(app, ui, clip, &it, mt, "opacity", "opacity", tl!("Opacity"), (0.0, 100.0), 0.5, 0, " %", true);
                });
                section(app, ui, "Crop", clip, &it, "crop", |app, ui| {
                    for (label, param) in [(tl!("Left"), "left"), (tl!("Top"), "top"), (tl!("Right"), "right"), (tl!("Bottom"), "bottom")] {
                        row(app, ui, clip, &it, mt, "crop", param, label, (0.0, 100.0), 0.2, 1, " %", true);
                    }
                });
            }
            if let Some((ac, audio, _)) = clips.iter().find(|c| c.2 == TrackKind::Audio) {
                let amt = effect_time_now(audio, ph);
                section(app, ui, "Audio", *ac, audio, "volume", |app, ui| {
                    row(app, ui, *ac, audio, amt, "volume", "level", tl!("Level"), (-96.0, 15.0), 0.1, 1, " dB", true);
                    row(app, ui, *ac, audio, amt, "panner", "balance", tl!("Pan"), (-100.0, 100.0), 0.5, 0, "", false);
                });
            }
            if clicked(&Button::new(tlf!("Speed {n}%", n = format!("{:.0}", it.speed * 100.0))).automation_key("properties.speed").show(ui))
                && let Err(error) = crate::menus::invoke(app, ui.ctx(), "clip.speedDuration", json!({}))
            {
                app.ui.status = error;
            }
        });
    });
}
