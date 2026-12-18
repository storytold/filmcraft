//! The selected clip's compact Properties inspector.

use craft::behavior::{EditEvent, GestureId, IconId};
use craft::theme::TypeRole;
use craft::timeline::ui::KeyframeNavigator;
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{Bind, InspectorLabelColumn, LabelScheme, Pad, Props as _, Scroll, Show as _, ShowContainer as _, Sizing, clicked};
use craft::ui::display::{Shade, Text};
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::patterns::panels::Inspector;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::with_env;
use craft::ui::sections::Section;
use craft::ui::text::{FieldLook, NumberField, NumberFit};
use filmcraft_engine::keyboard::{AudioParam, audio_from};
use filmcraft_project::{ClipId, ParamValue, TrackItem, TrackKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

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

/// One number of the inspector: parameter `param` of effect `effect`, shown as `label` with its field's range, scrub
/// step, decimals and unit.
#[derive(Clone, Copy)]
struct Prop<'a> {
    effect: &'a str,
    param: &'a str,
    label: &'a str,
    range: (f64, f64),
    step: f64,
    decimals: usize,
    unit: &'a str,
    group: Option<Group<'a>>,
}

/// The audio clips a Level or Pan field moves together (#3710).
#[derive(Clone, Copy)]
struct Group<'a> {
    clips: &'a [u64],
    /// The `clip.adjustAudio` parameter that takes the field's change.
    delta: &'a str,
    audio: AudioParam,
}

/// The range of a group's field. The change is a difference that `clip.adjustAudio` clamps clip by clip: the shown
/// clip's own range would stop the others when it reaches its bound.
const GROUP_RANGE: (f64, f64) = (-1000.0, 1000.0);

/// A running gesture of a group's field.
pub(crate) struct GroupShift {
    gesture: GestureId,
    clip: ClipId,
    param: String,
    /// The shown clip's value when the gesture began.
    from: f64,
    /// Every clip's values when the gesture began, which its updates add the whole change to.
    start: Value,
    /// The field's value, past the shown clip's range once that clip is at its bound.
    proposed: f64,
    /// The shown clip's value after the last change.
    written: f64,
}

/// The field of `prop` showing `value` of `clip`, whose change moves every clip of `group` by the same amount.
fn group_number(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, prop: Prop<'_>, group: Group<'_>, value: f64) {
    let Prop { effect, param, label, range, step, decimals, unit, .. } = prop;
    // While the gesture runs, the field keeps its own value: the shown clip's stops at its bound, which the field would
    // take for a change under the gesture and cancel. Any other value of the clip is such a change.
    let held = app
        .group_shift
        .as_ref()
        .filter(|s| s.clip == clip && s.param == param && s.written == value && app.edit_marks.contains_key(&s.gesture))
        .map(|s| s.proposed);
    let mut shown = Some(held.unwrap_or(value));
    let out = NumberField::new(label.to_string(), Bind::bound(&mut shown))
        .automation_key(format!("properties.{effect}.{param}.value"))
        .look(FieldLook::Inline)
        .fit(NumberFit::Value)
        .range(range.0..=range.1)
        .scrub_step(step)
        .fixed_decimals(decimals)
        .unit(unit.to_string())
        .show(ui);
    for event in &out.edit.events {
        let shift = app.group_shift.take();
        // An update sends the whole change since the gesture began, added to the values it began with: a clip that was
        // held at its bound keeps its distance to the others when the drag turns back, and edits made meanwhile stay.
        let running = match event {
            EditEvent::Begin { id, .. } => Some((*id, None)),
            EditEvent::Update { id, .. } => Some((*id, shift.filter(|s| s.gesture == *id))),
            _ => None,
        }
        .map(|(id, shift)| match shift {
            Some(s) => (id, s.from, s.start),
            None => (id, value, audio_from(&app.session, group.clips, group.audio)),
        });
        let from = running.as_ref().map_or(value, |(_, from, _)| *from);
        let v = event.value().copied().flatten().unwrap_or(from);
        let mut params = json!({"clips": group.clips, (group.delta): v - from});
        if let Some((_, _, start)) = &running {
            params["from"] = start.clone();
        }
        if let Err(error) = crate::value_edit::run(app, event, "clip.adjustAudio", params, &format!("adjustAudio:{effect}")) {
            app.ui.status = error;
        }
        if let Some((gesture, from, start)) = running {
            let now = app.session.active_sequence().and_then(|s| s.find_item(clip)).and_then(|(_, it)| {
                let mt = effect_time_now(it, app.session.playhead());
                it.effect(effect)?.param(param)?.value_at(mt).as_f64()
            });
            app.group_shift = Some(GroupShift { gesture, clip, param: param.to_owned(), from, start, proposed: v, written: now.unwrap_or(v) });
        }
    }
}

/// The field of `prop` showing `value`; `other` is the index and value of the other half of a two-number value.
fn number(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, prop: Prop<'_>, value: f64, other: Option<(usize, f64)>) {
    let Prop { effect, param, label, range, step, decimals, unit, .. } = prop;
    let mut shown = Some(value);
    let key = match other {
        Some((0, _)) => format!("properties.{effect}.{param}.value.x"),
        Some(_) => format!("properties.{effect}.{param}.value.y"),
        None => format!("properties.{effect}.{param}.value"),
    };
    let out = NumberField::new(label.to_string(), Bind::bound(&mut shown))
        .automation_key(key)
        .look(FieldLook::Inline)
        .fit(NumberFit::Value)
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
        let params = json!({"clip": clip.0, "effect": effect, "param": param, "value": value});
        let merge = format!("param:{}:{effect}:{param}", clip.0);
        if !applied && matches!(event, EditEvent::Begin { .. } | EditEvent::Set { .. }) {
            applied = apply_with(app, event, clip, effect, params, &merge);
            if !applied {
                return;
            }
            continue;
        }
        if let Err(error) = crate::value_edit::run(app, event, "effects.setParam", params, &merge) {
            app.ui.status = error;
        }
    }
}

/// Applies `effect` to the clip together with the first value of an edit (`event`, a Begin or a Set): one undo step
/// that a cancelled gesture takes back whole, so a cancelled first scrub leaves no new effect. A scrub's later values
/// fold into that step.
fn apply_with(app: &mut FilmcraftApp, event: &EditEvent<Option<f64>>, clip: ClipId, effect: &str, params: Value, merge: &str) -> bool {
    // The gesture's undo mark, taken before the effect is applied.
    crate::value_edit::track(app, event);
    let Value::Object(mut params) = params else { return false };
    let scrub = matches!(event, EditEvent::Begin { .. });
    if scrub {
        params.insert("merge".into(), Value::from(merge));
        params.insert("begin".into(), Value::from(true));
    }
    // `setParam`'s own label, so the scrub's next values fold into this step
    let result = app.session.edit_group("Change Effect Parameter", |session| {
        session.execute("effects.apply", json!({"clips": [clip.0], "effect": effect}))?;
        session.execute("effects.setParam", Value::Object(params))?;
        Ok(session.history.merge_key.clone())
    });
    match result {
        Ok(key) => {
            // the group ends a merge run; the scrub continues the one its first value began
            if scrub {
                app.session.history.merge_key = key;
            }
            true
        }
        Err(error) => {
            app.ui.status = error.to_string();
            false
        }
    }
}

/// The labelled row of `prop` at media time `mt`, with its keyframe navigator when `nav`.
fn row(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, mt: Tick, prop: Prop<'_>, nav: bool) {
    let Prop { effect, param, label, .. } = prop;
    let value = it.effect(effect).and_then(|e| e.param(param)).map(|p| p.value_at(mt)).unwrap_or(ParamValue::Float(0.0));
    // The body and the trailing navigator run one after the other, each borrowing the app in turn.
    let app = std::cell::RefCell::new(app);
    let mut field = Field::new(label.to_string());
    if nav {
        // The keyframe navigator at the row's end, so the navigators of a section stand in one column.
        field = field.trailing(|ui, _| properties_nav(&mut app.borrow_mut(), ui, clip, it, mt, effect, param));
    }
    field.show(ui, |ui, _| {
        Row::new().show(ui, |ui, _| {
            let mut guard = app.borrow_mut();
            let app: &mut FilmcraftApp = &mut guard;
            match &value {
                ParamValue::Float(v) => match prop.group {
                    Some(group) => group_number(app, ui, clip, prop, group, *v),
                    None => number(app, ui, clip, it, prop, *v, None),
                },
                ParamValue::Vec2(v) => {
                    let (x, y) = (format!("{label} X"), format!("{label} Y"));
                    number(app, ui, clip, it, Prop { label: &x, decimals: 0, unit: " X", ..prop }, v.x, Some((0, v.y)));
                    number(app, ui, clip, it, Prop { label: &y, decimals: 0, unit: " Y", ..prop }, v.y, Some((1, v.x)));
                }
                _ => {}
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
        .strength(craft::ui::sections::HeaderStrength::Strong)
        .open(Bind::bound(&mut open))
        .controls(|ui, _| {
            if index.is_some() {
                reset = clicked(&IconButton::new(IconId::new("reset")).label(tl!("Reset")).show(ui));
            }
        })
        // The rows stand under the title, past the disclosure, as production indented a section's content, and well
        // apart (production's 36 px pitch): the section gap between them.
        .show(ui, |ui, _| {
            Stack::new().indent(2).fill_width().gap(craft::ui::contract::Gap::Section).show(ui, |ui, _| body(app, ui));
        });
    if open {
        app.ui.collapsed_fx.retain(|k| k != &key);
    } else if !app.ui.collapsed_fx.contains(&key) {
        app.ui.collapsed_fx.push(key);
    }
    if reset && let Some(index) = index {
        command(app, "effects.reset", json!({"clip": clip.0, "index": index}));
    }
}

/// The least width of the Properties label column: production's values start about 165 px into the docked panel
/// whatever sections are open.
const LABEL_COLUMN: f32 = 132.0;

/// Shows the selected clip's Properties inspector.
pub fn properties_panel(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    let clips = selected_clips(app);
    let audio_group = filmcraft_engine::keyboard::audio_clips_of(&app.session, &app.session.state.selection);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("props-clip"));
    let Some((clip, it, kind)) = clips.first().cloned() else {
        crate::panels::empty_state(tl!("Select a clip to see its properties")).show(&mut child);
        return;
    };
    // The Audio section shows a clip that Level and Pan change: the shown audio clip, else the first selected one on an
    // unlocked track (a locked clip would keep its value while the others move, and a selected video without its own
    // audio would hide the section), else a lone locked one.
    let audio = clips.iter().find(|c| c.2 == TrackKind::Audio).map(|(c, it, _)| (*c, it.clone()));
    let shown_audio = audio
        .clone()
        .filter(|(c, _)| audio_group.is_empty() || audio_group.contains(c))
        .or_else(|| audio_group.first().and_then(|c| app.session.active_sequence()?.find_item(*c).map(|(_, it)| (*c, it.clone()))))
        .or(audio);
    let ids: Vec<u64> = audio_group.iter().map(|c| c.0).collect();
    let several = ids.len() > 1;
    let ph = app.session.playhead();
    let mt = effect_time_now(&it, ph);
    let rgb = app.session.prefs.labels.rgb(it.label);
    // The clip's label colour as a filled swatch before its name, as production paints it.
    let icon = IconSpec::swatch(craft::theme::Srgba::rgb(f32::from(rgb[0]) / 255.0, f32::from(rgb[1]) / 255.0, f32::from(rgb[2]) / 255.0));
    // An inspector leaves its inset to its host: the docked Properties pads it by the panel padding, as production
    // kept its header and rows in from the panel's edges.
    Stack::new().pad(Pad::Regular).sizing(Sizing::Fill).show(&mut child, |ui, _| {
        Inspector::new(tl!("Properties")).target(clip.0).header(it.name.clone()).icon(icon.clone()).show(ui, |ui, _| {
            Stack::new().scroll(Scroll::vertical()).show(ui, |ui, _| {
                // One label column for every section, so the values line up down the inspector; it keeps production's
                // width whatever sections are open, so a shut Transform leaves the values where they were.
                with_env(
                    ui,
                    |overrides| {
                        overrides.values.set(InspectorLabelColumn::at_least(LABEL_COLUMN));
                    },
                    |ui| {
                        FieldGroup::new(tl!("Properties")).labels(LabelScheme::Inspector).gap(craft::ui::contract::Gap::Section).show(ui, |ui, _| {
                            if kind == TrackKind::Video {
                                section(app, ui, "Transform", clip, &it, "motion", |app, ui| {
                                    for (label, param, unit, step, range, decimals) in [
                                        (tl!("Position"), "position", "", 1.0, (-100_000.0, 100_000.0), 0),
                                        (tl!("Anchor point"), "anchor", "", 1.0, (-100_000.0, 100_000.0), 0),
                                        (tl!("Scale"), "scale", " %", 0.5, (0.0, 10000.0), 0),
                                        (tl!("Rotation"), "rotation", " °", 0.5, (-36000.0, 36000.0), 1),
                                    ] {
                                        row(app, ui, clip, &it, mt, Prop { effect: "motion", param, label, range, step, decimals, unit, group: None }, true);
                                    }
                                    let opacity = Prop {
                                        effect: "opacity",
                                        param: "opacity",
                                        label: tl!("Opacity"),
                                        range: (0.0, 100.0),
                                        step: 0.5,
                                        decimals: 0,
                                        unit: " %",
                                        group: None,
                                    };
                                    row(app, ui, clip, &it, mt, opacity, true);
                                });
                                section(app, ui, "Crop", clip, &it, "crop", |app, ui| {
                                    for (label, param) in [(tl!("Left"), "left"), (tl!("Top"), "top"), (tl!("Right"), "right"), (tl!("Bottom"), "bottom")] {
                                        row(
                                            app,
                                            ui,
                                            clip,
                                            &it,
                                            mt,
                                            Prop { effect: "crop", param, label, range: (0.0, 100.0), step: 0.2, decimals: 1, unit: " %", group: None },
                                            true,
                                        );
                                    }
                                });
                            }
                            if let Some((ac, audio)) = &shown_audio {
                                let amt = effect_time_now(audio, ph);
                                section(app, ui, "Audio", *ac, audio, "volume", |app, ui| {
                                    if several {
                                        Text::new(tlf!("Level and Pan change all {n} selected audio clips", n = ids.len()))
                                            .role(TypeRole::Caption)
                                            .shade(Shade::Muted)
                                            .automation_key("properties.audioGroup")
                                            .show(ui);
                                    }
                                    let level = Prop {
                                        effect: "volume",
                                        param: "level",
                                        label: tl!("Level"),
                                        range: if several { GROUP_RANGE } else { (-96.0, 15.0) },
                                        step: 0.1,
                                        decimals: 1,
                                        unit: " dB",
                                        group: several.then_some(Group { clips: &ids, delta: "volumeDb", audio: AudioParam::Volume }),
                                    };
                                    row(app, ui, *ac, audio, amt, level, true);
                                    let pan = Prop {
                                        effect: "panner",
                                        param: "balance",
                                        label: tl!("Pan"),
                                        range: if several { GROUP_RANGE } else { (-100.0, 100.0) },
                                        step: 0.5,
                                        decimals: 0,
                                        unit: "",
                                        group: several.then_some(Group { clips: &ids, delta: "pan", audio: AudioParam::Pan }),
                                    };
                                    row(app, ui, *ac, audio, amt, pan, false);
                                });
                            }
                            if clicked(&Button::new(tlf!("Speed {n}%", n = format!("{:.0}", it.speed * 100.0))).automation_key("properties.speed").show(ui))
                                && let Err(error) = crate::menus::invoke(app, ui.ctx(), "clip.speedDuration", json!({}))
                            {
                                app.ui.status = error;
                            }
                        });
                    },
                );
            });
        });
    });
}
