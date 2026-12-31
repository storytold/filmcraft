//! Graphic Styles and Linked Palette sections of Essential Graphics ▸ Edit, and their own
//! dockable Graphic Styles and Palettes panels.

use craft::color_ui::ui::{ColorPopover, PickedColor};
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::Row;
use craft::ui::pickers::Select;
use craft::ui::sections::Panel;
use craft::ui::text::TextField;
use filmcraft_project::{ClipId, EffectInstance, ParamKind};
use serde_json::json;

use crate::FilmcraftApp;

fn rgba_hex([r, g, b, a]: [f32; 4]) -> String {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    if a >= 0.999 { format!("#{:02x}{:02x}{:02x}", q(r), q(g), q(b)) } else { format!("#{:02x}{:02x}{:02x}{:02x}", q(r), q(g), q(b), q(a)) }
}

fn layer_kind(effect: &EffectInstance) -> &'static str {
    if effect.effect == filmcraft_project::graphic::TEXT_LAYER { "text" } else { "shape" }
}

fn color_params(effect: &EffectInstance) -> Vec<(&'static str, &'static str)> {
    filmcraft_project::find_effect(&effect.effect)
        .map(|def| def.params.iter().filter(|p| matches!(p.kind, ParamKind::Color)).map(|p| (p.id, p.label)).collect())
        .unwrap_or_default()
}

/// The selected graphic clip and its selected layers (or none when no layer is selected).
fn selected_layers(app: &FilmcraftApp) -> Option<(ClipId, Vec<(usize, EffectInstance)>)> {
    let (clip, item) = crate::panels::graphics::selected_graphic(app)?;
    let indices = filmcraft_project::graphic::layer_indices(&item.effects);
    let mut out: Vec<(usize, EffectInstance)> = Vec::new();
    for &layer in &app.session.state.graphic_layers {
        let Some(&ei) = indices.get(layer) else { continue };
        let Some(effect) = item.effects.get(ei) else { continue };
        if !out.iter().any(|(seen, _)| *seen == layer) {
            out.push((layer, effect.clone()));
        }
    }
    (!out.is_empty()).then_some((clip, out))
}

fn styles_body(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: Option<ClipId>, targets: &[(usize, EffectInstance)], prefix: &str) {
    let clip = clip.filter(|_| !targets.is_empty());
    let kind = targets.first().map(|(_, effect)| layer_kind(effect));
    let styles: Vec<(String, String)> = app
        .session
        .project
        .graphic_styles
        .iter()
        .filter(|style| style.kind.is_empty() || kind.is_none() || kind == Some(style.kind.as_str()))
        .map(|style| (style.id.clone(), style.name.clone()))
        .collect();
    let mut selected = app.ui.gfx_templates.style.clone();
    if !styles.iter().any(|(id, _)| *id == selected) {
        selected.clear();
    }
    let mut style_name = app.ui.gfx_templates.style_name.clone();
    let mut apply = None;
    let mut save = false;
    let mut remove = false;
    let mut picked = selected.clone();
    if clip.is_none() {
        Text::new(tl!("Select a graphic layer to apply or save a style")).shade(Shade::Muted).show(ui);
    }
    let mut entries = vec![Entry::new(String::new(), tl!("Choose a style").to_string()).key("none")];
    entries.extend(styles.iter().map(|(id, name)| Entry::new(id.clone(), name.clone()).key(id.clone())));
    let out = Field::new(tl!("Style").to_string())
        .show(ui, |ui, _| Select::new(tl!("Style").to_string(), Bind::bound(&mut picked), &entries).automation_key(format!("{prefix}.select")).show(ui));
    if let Some(out) = out.inner {
        for event in &out.events {
            let value = event.value().cloned().unwrap_or_else(|| picked.clone());
            if value != selected {
                selected = value.clone();
                if !value.is_empty() {
                    apply = Some(value);
                }
            }
        }
    }
    Row::new().show(ui, |ui, _| {
        let out = TextField::new(tl!("Style name").to_string(), Bind::bound(&mut style_name)).automation_key(format!("{prefix}.name")).show(ui);
        for event in &out.events {
            style_name = event.value().cloned().unwrap_or_else(|| style_name.clone());
        }
        save = Button::new(tl!("Save Style").to_string()).enabled(clip.is_some()).automation_key(format!("{prefix}.save")).show(ui).clicked();
        remove = Button::new(tl!("Remove").to_string()).enabled(!selected.is_empty()).automation_key(format!("{prefix}.remove")).show(ui).clicked();
    });
    if clip.is_none() && !selected.is_empty() && selected != app.ui.gfx_templates.style {
        app.ui.gfx_templates.style = selected.clone();
    }
    if let Some(clip) = clip {
        if let Some(id) = apply {
            let style_kind = app.session.project.graphic_styles.iter().find(|style| style.id == id).map(|style| style.kind.clone()).unwrap_or_default();
            let layers: Vec<usize> =
                targets.iter().filter(|(_, effect)| style_kind.is_empty() || layer_kind(effect) == style_kind).map(|(layer, _)| *layer).collect();
            let params = if layers.len() == 1 {
                json!({"clip": clip.0, "layer": layers[0], "style": id})
            } else {
                json!({"clip": clip.0, "layers": layers, "style": id})
            };
            match app.session.execute("graphics.styles.apply", params) {
                Ok(_) => {
                    app.ui.gfx_templates.style = id;
                }
                Err(error) => app.ui.status = error.to_string(),
            }
        }
        app.ui.gfx_templates.style_name = style_name.clone();
        if save {
            let (layer, _) = &targets[0];
            if style_name.trim().is_empty() {
                app.ui.status = tl!("Enter a style name").to_string();
            } else {
                match app.session.execute("graphics.styles.save", json!({"clip": clip.0, "layer": layer, "name": style_name.trim()})) {
                    Ok(value) => app.ui.gfx_templates.style = value["style"].as_str().unwrap_or_default().to_string(),
                    Err(error) => app.ui.status = error.to_string(),
                }
            }
        }
    } else {
        app.ui.gfx_templates.style_name = style_name.clone();
    }
    if remove && !selected.is_empty() {
        match app.session.execute("graphics.styles.remove", json!({"style": selected})) {
            Ok(_) => app.ui.gfx_templates.style.clear(),
            Err(error) => app.ui.status = error.to_string(),
        }
    }
}

/// The "Graphic Styles" section: apply a saved project style to the selected layer or save the
/// layer's style properties under a name.
pub(crate) fn styles_section(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, layer: usize, effect: &EffectInstance) {
    let key = "gfx:Graphic Styles".to_string();
    let mut open = super::section_open(app, &key);
    super::super::graphics::property_section(tl!("Graphic Styles").to_string())
        .automation_key("graphics.section.GraphicStyles")
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            super::super::graphics::section_rows(ui, |ui| styles_body(app, ui, Some(clip), &[(layer, effect.clone())], "graphics.styles"));
        });
    super::section_sync(app, key, open);
}

/// The Graphic Styles panel: the same styles and actions as the section, in its own dock panel.
pub(crate) fn styles_panel(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    let selected = selected_layers(app);
    let (clip, layers) = match &selected {
        Some((clip, layers)) => (Some(*clip), layers.as_slice()),
        None => (None, &[][..]),
    };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("graphic-styles-panel"));
    child.set_clip_rect(rect);
    Panel::new(tl!("Graphic Styles").to_string()).show(&mut child, |ui, _| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            super::super::graphics::section_rows(ui, |ui| styles_body(app, ui, clip, layers, "graphicStyles"));
        });
    });
}

fn palette_body(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: Option<ClipId>, targets: &[(usize, EffectInstance)], prefix: &str) {
    let clip = clip.filter(|_| !targets.is_empty());
    let colors = targets.first().map(|(_, effect)| color_params(effect)).unwrap_or_default();
    let palettes: Vec<(String, String)> = app.session.project.palettes.iter().map(|p| (p.id.clone(), p.name.clone())).collect();
    let mut selected = app.ui.gfx_templates.palette.clone();
    if !palettes.iter().any(|(id, _)| *id == selected) {
        selected.clear();
    }
    let mut palette_name = app.ui.gfx_templates.palette_name.clone();
    let palette = selected.clone();
    let palette_data = app.session.project.palettes.iter().find(|p| p.id == palette).cloned();
    let links = targets.first().and_then(|(_, effect)| effect.layer.as_ref().map(|layer| layer.palette_links.clone())).unwrap_or_default();
    let mut chosen: Option<String> = None;
    let mut set_link: Option<(String, Option<String>)> = None;
    let mut recolor: Option<(String, [f32; 4])> = None;
    let mut create = false;
    let mut remove_palette = false;
    let current_links: Vec<(String, String)> = colors
        .iter()
        .map(|(param, _)| {
            let slot = links.get(*param).filter(|link| link.palette == palette).map(|link| link.slot.clone()).unwrap_or_default();
            ((*param).to_string(), slot)
        })
        .collect();
    if clip.is_none() {
        Text::new(tl!("Select a graphic layer to link its colours or create a palette")).shade(Shade::Muted).show(ui);
    }
    let mut entries = vec![Entry::new(String::new(), tl!("None").to_string()).key("none")];
    entries.extend(palettes.iter().map(|(id, name)| Entry::new(id.clone(), name.clone()).key(id.clone())));
    let out = Field::new(tl!("Palette").to_string())
        .show(ui, |ui, _| Select::new(tl!("Palette").to_string(), Bind::bound(&mut selected), &entries).automation_key(format!("{prefix}.select")).show(ui));
    if let Some(out) = out.inner {
        for event in &out.events {
            let value = event.value().cloned().unwrap_or_else(|| selected.clone());
            if value != palette {
                chosen = Some(value);
            }
        }
    }
    if let Some(palette) = &palette_data {
        for slot in &palette.colors {
            let [r, g, b, _] = slot.color;
            let mut value = PickedColor::rgb(craft::theme::Srgba::rgb(r, g, b));
            let out = Field::new(slot.name.clone())
                .show(ui, |ui, _| ColorPopover::new(slot.name.clone(), Bind::bound(&mut value)).automation_key(format!("{prefix}.color.{}", slot.id)).show(ui));
            if let Some(out) = out.inner {
                for event in out.events {
                    let color = event.map(|color| color.color.to_rgba().0);
                    let rgba = color.value().copied().unwrap_or(value.color.to_rgba().0);
                    let f = [rgba[0] as f32 / 255.0, rgba[1] as f32 / 255.0, rgba[2] as f32 / 255.0, rgba[3] as f32 / 255.0];
                    let changed = (f[0] - slot.color[0]).abs() > 1e-4 || (f[1] - slot.color[1]).abs() > 1e-4 || (f[2] - slot.color[2]).abs() > 1e-4;
                    if changed {
                        recolor = Some((slot.id.clone(), f));
                    }
                }
            }
        }
        remove_palette = Button::new(tl!("Remove Palette").to_string()).automation_key(format!("{prefix}.remove")).show(ui).clicked();
        for ((param, label), (_, initial)) in colors.iter().zip(current_links.iter()) {
            let mut slot_entries = vec![Entry::new(String::new(), tl!("None").to_string()).key("none")];
            slot_entries.extend(palette.colors.iter().map(|slot| Entry::new(slot.id.clone(), slot.name.clone()).key(slot.id.clone())));
            let mut current = initial.clone();
            let mut picked = current.clone();
            let out = Field::new(crate::i18n::I18N.t(crate::i18n::lang(), label).to_string()).show(ui, |ui, _| {
                Select::new(label.to_string(), Bind::bound(&mut picked), &slot_entries).automation_key(format!("{prefix}.slot.{param}")).show(ui)
            });
            if let Some(out) = out.inner {
                for event in &out.events {
                    let value = event.value().cloned().unwrap_or_else(|| picked.clone());
                    if value != current {
                        current = value.clone();
                        picked = value.clone();
                        set_link = Some(((*param).to_string(), if value.is_empty() { None } else { Some(value) }));
                    }
                }
            }
        }
    }
    Row::new().show(ui, |ui, _| {
        let out = TextField::new(tl!("Palette name").to_string(), Bind::bound(&mut palette_name)).automation_key(format!("{prefix}.name")).show(ui);
        for event in &out.events {
            palette_name = event.value().cloned().unwrap_or_else(|| palette_name.clone());
        }
        create = Button::new(tl!("New Palette from Layer").to_string()).enabled(clip.is_some()).automation_key(format!("{prefix}.create")).show(ui).clicked();
    });
    app.ui.gfx_templates.palette_name = palette_name.clone();
    if let Some(value) = chosen {
        app.ui.gfx_templates.palette = value;
    }
    if let Some((slot, rgba)) = recolor
        && let Some(palette) = &palette_data
    {
        let colors: Vec<serde_json::Value> = palette
            .colors
            .iter()
            .map(|c| {
                let color = if c.id == slot { rgba } else { c.color };
                json!({"id": c.id, "name": c.name, "color": rgba_hex(color)})
            })
            .collect();
        if let Err(error) = app.session.execute("graphics.palettes.save", json!({"palette": palette.id, "colors": colors})) {
            app.ui.status = error.to_string();
        }
    }
    if let Some(clip) = clip {
        if let Some((param, slot)) = set_link {
            let link_layers: Vec<usize> =
                targets.iter().filter(|(_, effect)| color_params(effect).iter().any(|(id, _)| *id == param)).map(|(layer, _)| *layer).collect();
            let mut params = if link_layers.len() == 1 {
                json!({"clip": clip.0, "layer": link_layers[0], "param": param})
            } else {
                json!({"clip": clip.0, "layers": link_layers, "param": param})
            };
            if let (Some(palette), Some(slot)) = (palette_data.as_ref(), slot) {
                params["palette"] = json!(palette.id);
                params["slot"] = json!(slot);
            }
            if let Err(error) = app.session.execute("graphics.palettes.link", params) {
                app.ui.status = error.to_string();
            }
        }
        if create {
            let (layer, _) = &targets[0];
            if palette_name.trim().is_empty() {
                app.ui.status = tl!("Enter a palette name").to_string();
            } else {
                match app.session.execute("graphics.palettes.fromLayer", json!({"clip": clip.0, "layer": layer, "name": palette_name.trim()})) {
                    Ok(value) => app.ui.gfx_templates.palette = value["id"].as_str().unwrap_or_default().to_string(),
                    Err(error) => app.ui.status = error.to_string(),
                }
            }
        }
    }
    if remove_palette && !palette.is_empty() {
        match app.session.execute("graphics.palettes.remove", json!({"palette": palette})) {
            Ok(_) => app.ui.gfx_templates.palette.clear(),
            Err(error) => app.ui.status = error.to_string(),
        }
    }
}

/// The "Linked Palette" section: choose or create a project palette, edit its colours (linked
/// layers follow), and link or unlink the selected layer's colour properties to its slots.
pub(crate) fn palette_section(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, layer: usize, effect: &EffectInstance) {
    let key = "gfx:Linked Palette".to_string();
    let mut open = super::section_open(app, &key);
    super::super::graphics::property_section(tl!("Linked Palette").to_string())
        .automation_key("graphics.section.LinkedPalette")
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            super::super::graphics::section_rows(ui, |ui| palette_body(app, ui, Some(clip), &[(layer, effect.clone())], "graphics.palettes"));
        });
    super::section_sync(app, key, open);
}

/// The Palettes panel: palette editing and layer links in their own dock panel.
pub(crate) fn palettes_panel(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    let selected = selected_layers(app);
    let (clip, layers) = match &selected {
        Some((clip, layers)) => (Some(*clip), layers.as_slice()),
        None => (None, &[][..]),
    };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("graphic-palettes-panel"));
    child.set_clip_rect(rect);
    Panel::new(tl!("Palettes").to_string()).show(&mut child, |ui, _| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            super::super::graphics::section_rows(ui, |ui| palette_body(app, ui, clip, layers, "graphicPalettes"));
        });
    });
}
