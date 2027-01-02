//! The selected clip's compact Properties inspector.

use craft::behavior::{EditEvent, IconId};
use craft::timeline::ui::KeyframeNavigator;
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{Bind, InspectorLabelColumn, LabelScheme, Pad, Props as _, Scroll, Show as _, ShowContainer as _, Sizing, clicked};
use craft::ui::display::Text;
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::patterns::panels::Inspector;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::with_env;
use craft::ui::sections::Section;
use craft::ui::text::{FieldLook, NumberField, NumberFit};
use filmcraft_project::{ClipId, ParamValue, TrackItem, TrackKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use super::{effect_time_now, selected_targets, timeline_time_of};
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

enum TransformAction<'a> {
    Reset,
    Keyframe { param: &'a str, remove: bool },
}

/// Resolve each clip's own effect slot and key state before issuing the command. The diamond
/// toggles, so only clips that need the action shown on the primary should receive it.
fn edit_transform(app: &mut FilmcraftApp, clip: ClipId, with: &[u64], effect: &str, action: TransformAction<'_>) {
    let Some(def) = filmcraft_project::find_effect(effect) else { return };
    if !def.intrinsic || def.kind != filmcraft_project::EffectKind::Video {
        return;
    }
    if let TransformAction::Keyframe { param, .. } = action
        && !def.param(param).is_some_and(|p| p.animatable)
    {
        return;
    }
    let label = match action {
        TransformAction::Reset => "Reset Effect",
        TransformAction::Keyframe { remove: true, .. } => "Delete Keyframe",
        TransformAction::Keyframe { remove: false, .. } => "Add Keyframe",
    };
    let ph = app.session.playhead();
    let rate = app.session.sequence_rate();
    let result = app.session.edit_batch(label, |session| {
        for id in std::iter::once(clip).chain(with.iter().copied().map(ClipId)) {
            let Some(seq) = session.active_sequence() else { continue };
            let Some((track, item)) = seq.find_item(id) else { continue };
            if seq.track(track).is_none_or(|t| t.locked || t.kind != TrackKind::Video) {
                continue;
            }
            match action {
                TransformAction::Reset => {
                    if let Some(index) = item.effects.iter().position(|e| e.effect == effect) {
                        session.execute("effects.reset", json!({"clip": id.0, "index": index}))?;
                    }
                }
                TransformAction::Keyframe { param, remove } => {
                    if let Some(instance) = item.effect(effect) {
                        let Some(p) = instance.param(param) else { continue };
                        let time = effect_time_now(item, ph, rate);
                        if p.keyframes.iter().any(|k| k.time == time) != remove {
                            continue;
                        }
                    } else if remove {
                        continue;
                    } else {
                        // Like the single-clip diamond, Add restores a missing intrinsic. Resolve
                        // the slot by name on this clip after applying it, in the same undo step.
                        session.execute("effects.apply", json!({"clips": [id.0], "effect": effect}))?;
                    }
                    session.execute("effects.addKeyframe", json!({"clip": id.0, "effect": effect, "param": param}))?;
                }
            }
        }
        Ok(())
    });
    if let Err(error) = result {
        app.ui.status = error.to_string();
    }
}

fn properties_nav(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, mt: Tick, prop: Prop<'_>) {
    let Prop { effect, param, label, .. } = prop;
    let p = it.effect(effect).and_then(|e| e.param(param));
    let previous = p.and_then(|p| p.prev_keyframe(mt));
    let next = p.and_then(|p| p.next_keyframe(mt));
    let at_key = p.is_some_and(|p| p.keyframes.iter().any(|k| k.time == mt));
    let out = KeyframeNavigator::new(label.to_owned(), previous.is_some(), next.is_some(), at_key)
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
    if out.toggle && !prop.with.is_empty() {
        edit_transform(app, clip, prop.with, effect, TransformAction::Keyframe { param, remove: at_key });
    } else if out.toggle {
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
    /// the other selected video clips, which take the same change in the same step (#4603)
    with: &'a [u64],
}

/// The field of `prop` showing `value`; `other` is the index and value of the other half of a two-number value.
fn number(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, prop: Prop<'_>, value: f64, other: Option<(usize, f64)>) {
    let Prop { effect, param, label, range, step, decimals, unit, with } = prop;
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
        let params = json!({"clip": clip.0, "effect": effect, "param": param, "value": value, "with": with});
        let merge = format!("param:{}:{effect}:{param}", clip.0);
        if !applied && matches!(event, EditEvent::Begin { .. } | EditEvent::Set { .. }) {
            applied = apply_with(app, event, clip, effect, params, &merge);
            if !applied {
                return;
            }
            continue;
        }
        match crate::value_edit::run(app, event, "effects.setParam", params, &merge) {
            Ok(reply) => report_skipped(app, &reply),
            Err(error) => app.ui.status = error,
        }
    }
}

/// The primary edit can succeed even when a companion can't take the change.
fn report_skipped(app: &mut FilmcraftApp, reply: &Value) {
    let Some(skipped) = reply["skipped"].as_array().filter(|items| !items.is_empty()) else { return };
    // Keep the status bar readable even with a whole sequence selected.
    let mut entries: Vec<_> = skipped
        .iter()
        .take(3)
        .filter_map(|entry| {
            let clip = entry["clip"].as_u64()?;
            let reason = crate::i18n::t(entry["reason"].as_str()?);
            Some(tlf!("Clip {clip} ({reason})", clip, reason))
        })
        .collect();
    if skipped.len() > entries.len() {
        entries.push(tlf!("and {count} more", count = skipped.len() - entries.len()));
    }
    app.ui.status = tlf!("Skipped {clips}", clips = entries.join(", "));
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
        let reply = session.execute("effects.setParam", Value::Object(params))?;
        Ok((session.history.merge_key.clone(), reply))
    });
    match result {
        Ok((key, reply)) => {
            report_skipped(app, &reply);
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
        field = field.trailing(|ui, _| properties_nav(&mut app.borrow_mut(), ui, clip, it, mt, prop));
    }
    field.show(ui, |ui, _| {
        Row::new().show(ui, |ui, _| {
            let mut guard = app.borrow_mut();
            let app: &mut FilmcraftApp = &mut guard;
            match &value {
                ParamValue::Float(v) => number(app, ui, clip, it, prop, *v, None),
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
    (clip, it): (ClipId, &TrackItem),
    reset_effect: &str,
    with: &[u64],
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
                let button = IconButton::new(IconId::new("reset")).label(tl!("Reset")).automation_key(format!("properties.{reset_effect}.reset"));
                reset = clicked(&button.show(ui));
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
    if reset && !with.is_empty() {
        edit_transform(app, clip, with, reset_effect, TransformAction::Reset);
    } else if reset && let Some(index) = index {
        command(app, "effects.reset", json!({"clip": clip.0, "index": index}));
    }
}

/// The least width of the Properties label column: production's values start about 165 px into the docked panel
/// whatever sections are open.
const LABEL_COLUMN: f32 = 132.0;

/// Shows the selected clip's Properties inspector.
pub fn properties_panel(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    let (clips, with) = selected_targets(app, true);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("props-clip"));
    let Some((clip, it, kind)) = clips.first().cloned() else {
        crate::panels::empty_state(tl!("Select a clip to see its properties")).show(&mut child);
        return;
    };
    let ph = app.session.playhead();
    let rate = app.session.sequence_rate();
    let mt = effect_time_now(&it, ph, rate);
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
                                section(app, ui, "Transform", (clip, &it), "motion", &with, |app, ui| {
                                    if !with.is_empty() {
                                        Text::new(tl!(
                                            "Reset, value edits, and keyframe diamonds use the video selection. Previous and Next use the displayed clip."
                                        ))
                                        .show(ui);
                                    }
                                    for (label, param, unit, step, range, decimals) in [
                                        (tl!("Position"), "position", "", 1.0, (-100_000.0, 100_000.0), 0),
                                        (tl!("Anchor point"), "anchor", "", 1.0, (-100_000.0, 100_000.0), 0),
                                        (tl!("Scale"), "scale", " %", 0.5, (0.0, 10000.0), 0),
                                        (tl!("Rotation"), "rotation", " °", 0.5, (-36000.0, 36000.0), 1),
                                    ] {
                                        row(app, ui, clip, &it, mt, Prop { effect: "motion", param, label, range, step, decimals, unit, with: &with }, true);
                                    }
                                    let opacity = Prop {
                                        effect: "opacity",
                                        param: "opacity",
                                        label: tl!("Opacity"),
                                        range: (0.0, 100.0),
                                        step: 0.5,
                                        decimals: 0,
                                        unit: " %",
                                        with: &with,
                                    };
                                    row(app, ui, clip, &it, mt, opacity, true);
                                });
                                section(app, ui, "Crop", (clip, &it), "crop", &[], |app, ui| {
                                    for (label, param) in [(tl!("Left"), "left"), (tl!("Top"), "top"), (tl!("Right"), "right"), (tl!("Bottom"), "bottom")] {
                                        row(
                                            app,
                                            ui,
                                            clip,
                                            &it,
                                            mt,
                                            Prop { effect: "crop", param, label, range: (0.0, 100.0), step: 0.2, decimals: 1, unit: " %", with: &[] },
                                            true,
                                        );
                                    }
                                });
                            }
                            if let Some((ac, audio, _)) = clips.iter().find(|c| c.2 == TrackKind::Audio) {
                                let amt = effect_time_now(audio, ph, rate);
                                section(app, ui, "Audio", (*ac, audio), "volume", &[], |app, ui| {
                                    let level = Prop {
                                        effect: "volume",
                                        param: "level",
                                        label: crate::i18n::tr_ctx("audio.volume", "Level"),
                                        range: (-96.0, 15.0),
                                        step: 0.1,
                                        decimals: 1,
                                        unit: " dB",
                                        with: &[],
                                    };
                                    row(app, ui, *ac, audio, amt, level, true);
                                    let pan = Prop {
                                        effect: "panner",
                                        param: "balance",
                                        label: tl!("Pan"),
                                        range: (-100.0, 100.0),
                                        step: 0.5,
                                        decimals: 0,
                                        unit: "",
                                        with: &[],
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
