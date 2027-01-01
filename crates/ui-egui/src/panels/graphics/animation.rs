//! Text Animation section of the Properties / Essential Graphics canvas: built-in and user-saved
//! text animation presets, duration, delay, direction and easing, applied as editable keyframes.
//!
//! Automation ids: `graphics.section.TextAnimation`, `graphics.animation.preset`,
//! `graphics.animation.duration`, `graphics.animation.delay`, `graphics.animation.direction`,
//! `graphics.animation.easing`, `graphics.animation.apply`, `graphics.animation.clear`,
//! `graphics.animation.presetName`, `graphics.animation.savePreset`,
//! `graphics.animation.deletePreset`.

use craft::behavior::EditEvent;
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::Row;
use craft::ui::pickers::Select;
use craft::ui::style::TypeRole;
use craft::ui::text::{NumberField, TextField};
use filmcraft_engine::graphic_animations::{self, AnimationPresetEntry};
use filmcraft_project::graphic::TEXT_LAYER;
use filmcraft_project::{ClipId, EffectInstance};
use serde_json::json;

use crate::FilmcraftApp;

fn translated(name: &str) -> String {
    crate::i18n::t(name).to_string()
}

fn select_field(ui: &mut egui::Ui, label: &str, value: &mut String, entries: &[Entry<String>], key: &str) -> bool {
    let mut picked = value.clone();
    let out = Field::new(label.to_string()).show(ui, |ui, _| Select::new(label.to_string(), Bind::bound(&mut picked), entries).automation_key(key).show(ui));
    let mut changed = false;
    if let Some(out) = out.inner {
        for event in &out.events {
            let next = event.value().cloned().unwrap_or_else(|| picked.clone());
            if next != *value {
                *value = next;
                changed = true;
            }
        }
    }
    changed
}

fn number_field(ui: &mut egui::Ui, label: &str, value: &mut f64, range: std::ops::RangeInclusive<f64>, key: &str) {
    let out =
        NumberField::new(label.to_string(), Bind::given(Some(*value))).range(range).scrub_step(0.05).fixed_decimals(2).unit("s").automation_key(key).show(ui);
    for event in &out.events {
        if let EditEvent::Commit { after: Some(after), .. } | EditEvent::Set { after: Some(after), .. } = event
            && after.is_finite()
        {
            *value = *after;
        }
    }
}

fn entry_of<'a>(presets: &'a [AnimationPresetEntry], id: &str) -> Option<&'a AnimationPresetEntry> {
    presets.iter().find(|preset| preset.id == id)
}

pub(crate) fn animation_section(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, layer: usize, effect: &EffectInstance) {
    if effect.effect != TEXT_LAYER {
        return;
    }
    let key = "gfx:Text Animation".to_string();
    let mut open = crate::panels::graphics_templates::section_open(app, &key);
    let presets = graphic_animations::preset_entries(&app.session);
    let mut selected = app.ui.gfx_templates.animation_preset.clone();
    if !presets.iter().any(|preset| preset.id == selected) {
        selected = presets.first().map(|preset| preset.id.clone()).unwrap_or_default();
    }
    let mut duration = if app.ui.gfx_templates.animation_duration > 0.0 {
        app.ui.gfx_templates.animation_duration
    } else {
        entry_of(&presets, &selected).map_or(0.6, |preset| preset.default_duration)
    };
    let mut delay = app.ui.gfx_templates.animation_delay.max(0.0);
    let mut direction = app.ui.gfx_templates.animation_direction.clone();
    if direction.is_empty() {
        direction = entry_of(&presets, &selected).and_then(|preset| preset.default_direction.clone()).unwrap_or_else(|| "left".to_string());
    }
    let mut easing = if app.ui.gfx_templates.animation_easing.is_empty() { "easeInOut".to_string() } else { app.ui.gfx_templates.animation_easing.clone() };
    let mut preset_name = app.ui.gfx_templates.animation_preset_name.clone();
    let mut apply = false;
    let mut clear = false;
    let mut save = false;
    let mut delete = false;

    crate::panels::graphics::property_section(tl!("Text Animation").to_string())
        .automation_key("graphics.section.TextAnimation")
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            crate::panels::graphics::section_rows(ui, |ui| {
                let preset_entries: Vec<Entry<String>> = presets
                    .iter()
                    .map(|preset| {
                        let label = if preset.custom { format!("{} · {}", preset.name, tl!("Custom")) } else { translated(&preset.name) };
                        Entry::new(preset.id.clone(), label).key(preset.id.clone())
                    })
                    .collect();
                if select_field(ui, tl!("Animation"), &mut selected, &preset_entries, "graphics.animation.preset")
                    && let Some(preset) = entry_of(&presets, &selected)
                {
                    duration = preset.default_duration;
                    delay = preset.default_delay;
                    direction = preset.default_direction.clone().unwrap_or_else(|| "left".to_string());
                    easing = preset.default_easing.clone();
                }
                let Some(current) = entry_of(&presets, &selected) else { return };
                let description =
                    if current.custom { format!("{} · {}", tl!("Custom preset"), translated(&current.description)) } else { translated(&current.description) };
                Text::new(description).role(TypeRole::Body).shade(Shade::Muted).show(ui);
                number_field(ui, tl!("Duration"), &mut duration, 0.05..=60.0, "graphics.animation.duration");
                number_field(ui, tl!("Delay"), &mut delay, 0.0..=60.0, "graphics.animation.delay");
                if current.needs_direction {
                    let directions: Vec<Entry<String>> = ["left", "right", "top", "bottom"]
                        .into_iter()
                        .map(|value| {
                            let label = match value {
                                "left" => tl!("Left"),
                                "right" => tl!("Right"),
                                "top" => tl!("Top"),
                                _ => tl!("Bottom"),
                            };
                            Entry::new(value.to_string(), label.to_string()).key(value)
                        })
                        .collect();
                    select_field(ui, tl!("Direction"), &mut direction, &directions, "graphics.animation.direction");
                }
                let easings: Vec<Entry<String>> =
                    [("linear", tl!("Linear")), ("easeIn", tl!("Ease In")), ("easeOut", tl!("Ease Out")), ("easeInOut", tl!("Ease In-Out"))]
                        .into_iter()
                        .map(|(value, label)| Entry::new(value.to_string(), label.to_string()).key(value))
                        .collect();
                select_field(ui, tl!("Easing"), &mut easing, &easings, "graphics.animation.easing");
                Row::new().show(ui, |ui, _| {
                    apply = Button::new(tl!("Apply Animation").to_string())
                        .variant(craft::theme::Variant::PRIMARY)
                        .automation_key("graphics.animation.apply")
                        .show(ui)
                        .clicked();
                    clear = Button::new(tl!("Clear Animation").to_string()).automation_key("graphics.animation.clear").show(ui).clicked();
                });
                Row::new().show(ui, |ui, _| {
                    let out =
                        TextField::new(tl!("Preset name").to_string(), Bind::bound(&mut preset_name)).automation_key("graphics.animation.presetName").show(ui);
                    for event in &out.events {
                        preset_name = event.value().cloned().unwrap_or_else(|| preset_name.clone());
                    }
                    save = Button::new(tl!("Save Preset").to_string())
                        .enabled(!preset_name.trim().is_empty())
                        .automation_key("graphics.animation.savePreset")
                        .show(ui)
                        .clicked();
                    delete = Button::new(tl!("Delete Preset").to_string())
                        .enabled(current.custom)
                        .automation_key("graphics.animation.deletePreset")
                        .show(ui)
                        .clicked();
                });
            });
        });
    crate::panels::graphics_templates::section_sync(app, key, open);

    app.ui.gfx_templates.animation_preset = selected.clone();
    app.ui.gfx_templates.animation_duration = duration;
    app.ui.gfx_templates.animation_delay = delay;
    app.ui.gfx_templates.animation_direction = direction.clone();
    app.ui.gfx_templates.animation_easing = easing.clone();
    app.ui.gfx_templates.animation_preset_name = preset_name.clone();
    let needs_direction = entry_of(&presets, &selected).is_some_and(|preset| preset.needs_direction);
    if apply {
        let mut params = json!({
            "clip": clip.0, "layer": layer, "preset": selected,
            "duration": duration, "delay": delay, "easing": easing,
        });
        if needs_direction {
            params["direction"] = json!(direction);
        }
        match app.session.execute("graphics.animation.apply", params) {
            Ok(value) => {
                let name = value["name"].as_str().map(translated).unwrap_or_else(|| selected.clone());
                app.ui.status = tlf!("Applied animation {name}", name = name);
            }
            Err(error) => app.ui.status = error.to_string(),
        }
    }
    if clear {
        match app.session.execute("graphics.animation.clear", json!({"clip": clip.0, "layer": layer})) {
            Ok(_) => app.ui.status = tl!("Animation cleared").to_string(),
            Err(error) => app.ui.status = error.to_string(),
        }
    }
    if save {
        let base = entry_of(&presets, &selected).map(|preset| preset.base.clone().unwrap_or_else(|| preset.id.clone())).unwrap_or_else(|| selected.clone());
        let mut params = json!({
            "name": preset_name.trim(), "preset": base,
            "duration": duration, "delay": delay, "easing": easing,
        });
        if needs_direction {
            params["direction"] = json!(direction);
        }
        match app.session.execute("graphics.animation.savePreset", params) {
            Ok(value) => {
                if let Some(id) = value["preset"]["id"].as_str() {
                    app.ui.gfx_templates.animation_preset = id.to_string();
                }
                app.ui.gfx_templates.animation_preset_name.clear();
                app.ui.status = tl!("Animation preset saved").to_string();
            }
            Err(error) => app.ui.status = error.to_string(),
        }
    }
    if delete {
        match app.session.execute("graphics.animation.deletePreset", json!({"name": selected})) {
            Ok(_) => {
                app.ui.gfx_templates.animation_preset = presets.first().map(|preset| preset.id.clone()).unwrap_or_default();
                app.ui.status = tl!("Animation preset deleted").to_string();
            }
            Err(error) => app.ui.status = error.to_string(),
        }
    }
}
