//! Reusable graphic styles and linked colour palettes.
//!
//! A style captures a layer's appearance and typography and applies it to another layer of the
//! same kind. A palette holds named colours; a layer colour parameter linked to a palette slot
//! follows the palette when it is edited, across every sequence and source graphic in the project.

use std::collections::BTreeMap;

use filmcraft_project::graphic::layer_indices;
use filmcraft_project::graphic_style::{ColorPalette, GraphicStyle, PaletteColor, PaletteLink, is_style_param};
use filmcraft_project::{ClipId, EffectInstance, ItemKind, Param, ParamKind, ParamValue, Project, Sequence, gtemplate};
use serde_json::{Map, Value, json};

use crate::commands::{CommandSpec, always, bad, str_p};
use crate::graphics::{layer_effect_index, set_props, target_clip};
use crate::{EngineError, Result, Session};

type Run = fn(&mut Session, &Value) -> Result<Value>;
type Enabled = fn(&Session) -> std::result::Result<(), String>;

fn spec(id: &'static str, label: &'static str, params: &'static str, enabled: Enabled, run: Run) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled, run, journal: true, named: crate::commands::NamedKeys::NONE }
}
fn query(id: &'static str, label: &'static str, params: &'static str, run: Run) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: always, run, journal: false, named: crate::commands::NamedKeys::NONE }
}

fn has_graphic(s: &Session) -> std::result::Result<(), String> {
    crate::commands::has_seq(s)?;
    target_clip(s, &Value::Null).map(|_| ()).ok_or_else(|| "select a graphic clip".into())
}

fn layer_kind(e: &EffectInstance) -> &'static str {
    if e.effect == filmcraft_project::graphic::TEXT_LAYER { "text" } else { "shape" }
}

fn json_value(v: &ParamValue) -> Value {
    match v {
        ParamValue::Float(f) => json!(f),
        ParamValue::Vec2(p) => json!([p.x, p.y]),
        ParamValue::Color(c) => json!(filmcraft_color::to_hex(*c)),
        ParamValue::Bool(b) => json!(b),
        ParamValue::Choice(c) => json!(c),
        ParamValue::Text(t) => json!(t),
        ParamValue::Curve(c) => json!(c),
        ParamValue::Path(p) => crate::masks::path_to_json(p),
    }
}

fn style_json(style: &GraphicStyle) -> Value {
    json!({"id": style.id, "name": style.name, "kind": style.kind, "params": style.params})
}

fn find_style<'a>(p: &'a Project, key: &str) -> Option<&'a GraphicStyle> {
    p.graphic_styles.iter().find(|s| s.id == key).or_else(|| p.graphic_styles.iter().find(|s| s.name.eq_ignore_ascii_case(key)))
}

fn palette_json(palette: &ColorPalette) -> Value {
    json!({
        "id": palette.id, "name": palette.name,
        "colors": palette.colors.iter().map(|c| json!({
            "id": c.id, "name": c.name, "color": filmcraft_color::to_hex(c.color),
        })).collect::<Vec<_>>(),
    })
}

fn find_palette<'a>(p: &'a Project, key: &str) -> Option<&'a ColorPalette> {
    p.palettes.iter().find(|pal| pal.id == key).or_else(|| p.palettes.iter().find(|pal| pal.name.eq_ignore_ascii_case(key)))
}

fn find_slot<'a>(palette: &'a ColorPalette, key: &str) -> Option<&'a PaletteColor> {
    palette.colors.iter().find(|c| c.id == key).or_else(|| palette.colors.iter().find(|c| c.name.eq_ignore_ascii_case(key)))
}

fn unique_id(base: &str, used: impl Fn(&str) -> bool) -> String {
    let base = if base.is_empty() { "item" } else { base };
    if !used(base) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base}_{n}")).find(|candidate| !used(candidate)).unwrap_or_else(|| format!("{base}_2"))
}

/// Colour parameters of a layer definition, with their labels.
fn color_params(e: &EffectInstance) -> Vec<(&'static str, &'static str)> {
    filmcraft_project::find_effect(&e.effect)
        .map(|d| d.params.iter().filter(|p| matches!(p.kind, ParamKind::Color)).map(|p| (p.id, p.label)).collect())
        .unwrap_or_default()
}

fn is_color_param(e: &EffectInstance, param: &str) -> bool {
    color_params(e).iter().any(|(id, _)| *id == param)
}

fn apply_color_to_param(e: &mut EffectInstance, param: &str, color: [f32; 4]) {
    if let Some(prm) = e.params.get_mut(param) {
        prm.map_values(|v| match v {
            ParamValue::Color(_) => ParamValue::Color(color),
            other => other,
        });
    } else if filmcraft_project::find_effect(&e.effect).and_then(|d| d.param(param)).is_some_and(|d| matches!(d.kind, ParamKind::Color)) {
        e.params.insert(param.to_string(), Param::new(ParamValue::Color(color)));
    }
}

fn for_each_layer_mut(project: &mut Project, mut f: impl FnMut(&mut EffectInstance)) {
    for item in project.items.values_mut() {
        if let ItemKind::Sequence(seq) = &mut item.kind {
            let seq: &mut Sequence = std::sync::Arc::make_mut(seq);
            for track in seq.video_tracks.iter_mut().chain(seq.audio_tracks.iter_mut()) {
                for clip in &mut track.items {
                    for e in &mut clip.effects {
                        if filmcraft_project::graphic::is_layer(e) {
                            f(e);
                        }
                    }
                }
            }
        }
    }
    for source in project.source_graphics.values_mut() {
        for e in &mut source.layers {
            if filmcraft_project::graphic::is_layer(e) {
                f(e);
            }
        }
    }
}

/// Push a palette's current colours to every layer linked to one of its slots.
fn propagate_palette(project: &mut Project, palette: &ColorPalette) {
    let colors: BTreeMap<&str, [f32; 4]> = palette.colors.iter().map(|c| (c.id.as_str(), c.color)).collect();
    for_each_layer_mut(project, |e| {
        let Some(layer) = e.layer.as_mut() else { return };
        let links: Vec<(String, [f32; 4])> = layer
            .palette_links
            .iter()
            .filter(|(_, link)| link.palette == palette.id)
            .filter_map(|(param, link)| colors.get(link.slot.as_str()).map(|color| (param.clone(), *color)))
            .collect();
        for (param, color) in links {
            apply_color_to_param(e, &param, color);
        }
    });
}

/// Clear links to a removed palette (the layers keep their current colours).
fn unlink_palette(project: &mut Project, palette: &str) {
    for_each_layer_mut(project, |e| {
        if let Some(layer) = e.layer.as_mut() {
            layer.palette_links.retain(|_, link| link.palette != palette);
            if layer.is_empty() {
                e.layer = None;
            }
        }
    });
}

/// A layer of the active sequence's clip `clip` by its index in the layer list.
fn layer_for(project: &mut Project, seq: ItemId, clip: ClipId, layer: usize) -> Option<&mut EffectInstance> {
    let seq = match &mut project.items.get_mut(&seq)?.kind {
        ItemKind::Sequence(seq) => std::sync::Arc::make_mut(seq),
        _ => return None,
    };
    let (_, it) = seq.find_item_mut(clip)?;
    let idx = layer_indices(&it.effects);
    let &ei = idx.get(layer)?;
    it.effects.get_mut(ei)
}

type ItemId = filmcraft_project::ItemId;

fn active_seq(s: &Session) -> Result<ItemId> {
    s.state.active_sequence.ok_or(EngineError::NoSequence)
}

// ------------------------------------------------------------------------------------------------
// Styles
// ------------------------------------------------------------------------------------------------

fn list_styles(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(Value::Array(s.project.graphic_styles.iter().map(style_json).collect()))
}

fn resolve_layer(s: &Session, p: &Value, cmd: &str) -> Result<(ClipId, usize, usize)> {
    let clip = target_clip(s, p).ok_or_else(|| bad(cmd, "no graphic clip"))?;
    let (layer, eidx) = layer_effect_index(s, clip, p)?;
    Ok((clip, layer, eidx))
}

/// The selected layer (`layer`) or an explicit list (`layers`) for commands that edit several
/// layers of one graphic clip in one undo step.
fn target_layers(s: &Session, clip: ClipId, p: &Value, cmd: &str) -> Result<Vec<usize>> {
    if let Some(values) = p.get("layers").and_then(Value::as_array) {
        if values.is_empty() {
            return Err(bad(cmd, "`layers` is empty"));
        }
        let mut out = Vec::with_capacity(values.len());
        for value in values {
            let Some(index) = value.as_u64().and_then(|n| usize::try_from(n).ok()) else {
                return Err(bad(cmd, "`layers` must contain layer indices"));
            };
            if !out.contains(&index) {
                out.push(index);
            }
        }
        return Ok(out);
    }
    let (layer, _) = layer_effect_index(s, clip, p)?;
    Ok(vec![layer])
}

fn save_style(s: &mut Session, p: &Value) -> Result<Value> {
    let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("graphics.styles.save", "need a `name`"))?.to_string();
    let (clip, _layer, eidx) = resolve_layer(s, p, "graphics.styles.save")?;
    let existing = s.project.graphic_styles.iter().position(|style| style.name.eq_ignore_ascii_case(&name));
    // Validate explicit params before changing anything.
    let item = s.active_sequence().and_then(|q| q.find_item(clip)).map(|(_, it)| it).ok_or_else(|| bad("graphics.styles.save", "no such clip"))?;
    let effect = item.effects.get(eidx).ok_or_else(|| bad("graphics.styles.save", "no such layer"))?;
    let kind = layer_kind(effect).to_string();
    let mut params: BTreeMap<String, Value> = BTreeMap::new();
    if let Some(given) = p.get("params") {
        let Some(obj) = given.as_object() else { return Err(bad("graphics.styles.save", "`params` must be an object of parameter values")) };
        if obj.is_empty() {
            return Err(bad("graphics.styles.save", "`params` is empty"));
        }
        for (key, value) in obj {
            if !is_style_param(key) {
                return Err(bad("graphics.styles.save", format!("`{key}` is not a styleable property")));
            }
            let Some(prm) = effect.params.get(key) else {
                return Err(bad("graphics.styles.save", format!("the layer has no property `{key}`")));
            };
            if crate::graphics::to_param(&prm.value, key, value).is_none() {
                return Err(bad("graphics.styles.save", format!("`{key}`: value has the wrong type")));
            }
            params.insert(key.clone(), value.clone());
        }
    } else {
        for (id, prm) in &effect.params {
            if is_style_param(id) && filmcraft_project::find_effect(&effect.effect).and_then(|d| d.param(id)).is_some() {
                params.insert(id.clone(), json_value(&prm.value));
            }
        }
        if params.is_empty() {
            return Err(bad("graphics.styles.save", "the layer has no styleable properties"));
        }
    }
    let id = match existing {
        Some(index) => s.project.graphic_styles[index].id.clone(),
        None => unique_id(&gtemplate::slug(&name), |candidate| s.project.graphic_styles.iter().any(|style| style.id == candidate)),
    };
    let style = GraphicStyle { id: id.clone(), name: name.clone(), kind, params };
    s.edit("Save Graphic Style", |project, _| {
        match project.graphic_styles.iter().position(|style| style.id == id) {
            Some(index) => project.graphic_styles[index] = style.clone(),
            None => project.graphic_styles.push(style.clone()),
        }
        Ok(())
    })?;
    Ok(json!({"style": style.id, "name": style.name, "kind": style.kind, "params": style.params.len()}))
}

fn apply_style(s: &mut Session, p: &Value) -> Result<Value> {
    let key = str_p(p, "style").ok_or_else(|| bad("graphics.styles.apply", "need `style`"))?;
    let style = find_style(&s.project, key).cloned().ok_or_else(|| bad("graphics.styles.apply", format!("no graphic style `{key}`")))?;
    let clip = target_clip(s, p).ok_or_else(|| bad("graphics.styles.apply", "no graphic clip"))?;
    let layers = target_layers(s, clip, p, "graphics.styles.apply")?;
    let it = s.active_sequence().and_then(|q| q.find_item(clip)).map(|(_, it)| it).ok_or_else(|| bad("graphics.styles.apply", "no such clip"))?;
    let indices = layer_indices(&it.effects);
    let mut targets: Vec<(usize, usize, Map<String, Value>)> = Vec::with_capacity(layers.len());
    for &layer in &layers {
        let Some(&eidx) = indices.get(layer) else { return Err(bad("graphics.styles.apply", format!("no such layer `{layer}`"))) };
        let effect = it.effects.get(eidx).ok_or_else(|| bad("graphics.styles.apply", "no such layer"))?;
        let kind = layer_kind(effect);
        if !style.kind.is_empty() && style.kind != kind {
            return Err(bad("graphics.styles.apply", format!("style `{}` is for a {} layer, not a {} layer (layer {layer})", style.name, style.kind, kind)));
        }
        let mut props = Map::new();
        for (k, v) in &style.params {
            if effect.params.contains_key(k) && filmcraft_project::find_effect(&effect.effect).and_then(|d| d.param(k)).is_some() {
                props.insert(k.clone(), v.clone());
            }
        }
        if props.is_empty() {
            return Err(bad("graphics.styles.apply", format!("style `{}` has no property this layer has (layer {layer})", style.name)));
        }
        targets.push((layer, eidx, props));
    }
    let tl = s.playhead();
    // one undo step: apply the properties to every target, then unlink colour parameters the style sets
    let n = s.one_undo_step("Apply Graphic Style", |s| -> Result<usize> {
        let mut applied = 0;
        for (layer, eidx, props) in &targets {
            set_props(s, clip, *eidx, props, tl, "Apply Graphic Style", None)?;
            let seq = active_seq(s)?;
            let keys: Vec<String> = props.keys().cloned().collect();
            s.edit("Apply Graphic Style", |project, _| {
                if let Some(e) = layer_for(project, seq, clip, *layer)
                    && let Some(extra) = e.layer.as_mut()
                {
                    extra.palette_links.retain(|param, _| !keys.contains(param));
                    if extra.is_empty() {
                        e.layer = None;
                    }
                }
                Ok(())
            })?;
            applied += props.len();
        }
        Ok(applied)
    })?;
    let first = targets.first().map(|(layer, _, _)| *layer).unwrap_or(0);
    if targets.len() == 1 {
        Ok(json!({"clip": clip.0, "layer": first, "style": style.id, "applied": n}))
    } else {
        let applied_layers: Vec<usize> = targets.iter().map(|(layer, _, _)| *layer).collect();
        Ok(json!({"clip": clip.0, "layer": first, "layers": applied_layers, "style": style.id, "applied": n}))
    }
}

fn remove_style(s: &mut Session, p: &Value) -> Result<Value> {
    let key = str_p(p, "style").ok_or_else(|| bad("graphics.styles.remove", "need `style`"))?;
    let index = s
        .project
        .graphic_styles
        .iter()
        .position(|style| style.id == key)
        .or_else(|| s.project.graphic_styles.iter().position(|style| style.name.eq_ignore_ascii_case(key)))
        .ok_or_else(|| bad("graphics.styles.remove", format!("no graphic style `{key}`")))?;
    let id = s.project.graphic_styles[index].id.clone();
    s.edit("Remove Graphic Style", |project, _| {
        project.graphic_styles.retain(|style| style.id != id);
        Ok(())
    })?;
    Ok(json!({"removed": id}))
}

// ------------------------------------------------------------------------------------------------
// Palettes
// ------------------------------------------------------------------------------------------------

fn list_palettes(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(Value::Array(s.project.palettes.iter().map(palette_json).collect()))
}

fn parse_palette_colors(p: &Value) -> Result<Vec<PaletteColor>> {
    let arr = p.get("colors").and_then(Value::as_array).ok_or_else(|| bad("graphics.palettes.save", "need `colors`: [{id?, name, color}]"))?;
    let mut out = Vec::with_capacity(arr.len());
    for (index, item) in arr.iter().enumerate() {
        let Some(obj) = item.as_object() else { return Err(bad("graphics.palettes.save", "each colour must be an object {id?, name, color}")) };
        let color = obj
            .get("color")
            .and_then(Value::as_str)
            .and_then(filmcraft_color::parse_hex)
            .ok_or_else(|| bad("graphics.palettes.save", format!("colour {}: `color` must be #rrggbb or #rrggbbaa", index + 1)))?;
        let name = obj.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
        let id = obj.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let id = match (id, &name) {
            (Some(id), _) => id,
            (None, Some(name)) => unique_id(&gtemplate::slug(name).replace('-', "_"), |candidate| out.iter().any(|c: &PaletteColor| c.id == candidate)),
            (None, None) => return Err(bad("graphics.palettes.save", format!("colour {} needs an `id` or a `name`", index + 1))),
        };
        if out.iter().any(|c: &PaletteColor| c.id == id) {
            return Err(bad("graphics.palettes.save", format!("duplicate colour id `{id}`")));
        }
        let name = name.unwrap_or_else(|| id.clone());
        out.push(PaletteColor { id, name, color });
    }
    if out.is_empty() {
        return Err(bad("graphics.palettes.save", "a palette needs at least one colour"));
    }
    Ok(out)
}

fn save_palette(s: &mut Session, p: &Value) -> Result<Value> {
    let key = str_p(p, "id").or_else(|| str_p(p, "palette"));
    let existing = key.and_then(|key| {
        let index =
            s.project.palettes.iter().position(|pal| pal.id == key).or_else(|| s.project.palettes.iter().position(|pal| pal.name.eq_ignore_ascii_case(key)))?;
        Some(index)
    });
    let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
    let new_colors = if p.get("colors").is_some() { Some(parse_palette_colors(p)?) } else { None };
    let (id, name, colors) = match existing {
        Some(index) => {
            let current = &s.project.palettes[index];
            let name = name.unwrap_or_else(|| current.name.clone());
            let colors = new_colors.unwrap_or_else(|| current.colors.clone());
            (current.id.clone(), name, colors)
        }
        None => {
            let name = name.ok_or_else(|| bad("graphics.palettes.save", "need a `name` for a new palette"))?;
            let colors = new_colors.ok_or_else(|| bad("graphics.palettes.save", "need `colors` for a new palette"))?;
            let id = match str_p(p, "id").map(str::trim).filter(|s| !s.is_empty()) {
                Some(id) => id.to_string(),
                None => unique_id(&gtemplate::slug(&name).replace('-', "_"), |candidate| s.project.palettes.iter().any(|pal| pal.id == candidate)),
            };
            (id, name, colors)
        }
    };
    let palette = ColorPalette { id: id.clone(), name, colors };
    s.edit("Save Color Palette", |project, _| {
        match project.palettes.iter().position(|pal| pal.id == id) {
            Some(index) => project.palettes[index] = palette.clone(),
            None => project.palettes.push(palette.clone()),
        }
        propagate_palette(project, &palette);
        Ok(())
    })?;
    Ok(palette_json(&palette))
}

fn remove_palette(s: &mut Session, p: &Value) -> Result<Value> {
    let key = str_p(p, "palette").or_else(|| str_p(p, "id")).ok_or_else(|| bad("graphics.palettes.remove", "need `palette`"))?;
    let id = find_palette(&s.project, key).map(|pal| pal.id.clone()).ok_or_else(|| bad("graphics.palettes.remove", format!("no palette `{key}`")))?;
    s.edit("Remove Color Palette", |project, _| {
        project.palettes.retain(|pal| pal.id != id);
        unlink_palette(project, &id);
        Ok(())
    })?;
    Ok(json!({"removed": id}))
}

fn link_palette(s: &mut Session, p: &Value) -> Result<Value> {
    let clip = target_clip(s, p).ok_or_else(|| bad("graphics.palettes.link", "no graphic clip"))?;
    let layers = target_layers(s, clip, p, "graphics.palettes.link")?;
    let param = str_p(p, "param").ok_or_else(|| bad("graphics.palettes.link", "need `param`"))?.to_string();
    let seq = active_seq(s)?;
    // Validate the palette, slot and every target layer before changing anything.
    let target = match str_p(p, "palette").filter(|key| !key.is_empty()) {
        Some(key) => {
            let palette = find_palette(&s.project, key).cloned().ok_or_else(|| bad("graphics.palettes.link", format!("no palette `{key}`")))?;
            let slot_key = str_p(p, "slot").ok_or_else(|| bad("graphics.palettes.link", "need `slot`"))?;
            let slot = find_slot(&palette, slot_key)
                .cloned()
                .ok_or_else(|| bad("graphics.palettes.link", format!("palette `{}` has no colour `{slot_key}`", palette.name)))?;
            Some((palette, slot))
        }
        None => None,
    };
    {
        let (_, it) = s.active_sequence().and_then(|q| q.find_item(clip)).ok_or_else(|| bad("graphics.palettes.link", "no such clip"))?;
        let indices = layer_indices(&it.effects);
        for &layer in &layers {
            let Some(&eidx) = indices.get(layer) else { return Err(bad("graphics.palettes.link", format!("no such layer `{layer}`"))) };
            let e = it.effects.get(eidx).ok_or_else(|| bad("graphics.palettes.link", "no such layer"))?;
            if !is_color_param(e, &param) {
                return Err(bad("graphics.palettes.link", format!("`{param}` is not a colour property of layer {layer}")));
            }
        }
    }
    let mut applied = Value::Null;
    let mut linked_color = [0.0; 4];
    let (layer_index, palette_id, slot_id) = s.edit("Link Color Palette", |project, _| -> Result<(usize, String, String)> {
        let mut first = None;
        for &layer in &layers {
            let e = layer_for(project, seq, clip, layer).ok_or_else(|| bad("graphics.palettes.link", "no such layer"))?;
            if !is_color_param(e, &param) {
                return Err(bad("graphics.palettes.link", format!("`{param}` is not a colour property of layer {layer}")));
            }
            match &target {
                Some((palette, slot)) => {
                    apply_color_to_param(e, &param, slot.color);
                    let extra = e.layer.get_or_insert_with(Default::default);
                    extra.palette_links.insert(param.clone(), PaletteLink { palette: palette.id.clone(), slot: slot.id.clone() });
                    if first.is_none() {
                        first = Some((layer, palette.id.clone(), slot.id.clone(), slot.color));
                    }
                }
                None => {
                    if let Some(extra) = e.layer.as_mut() {
                        extra.palette_links.remove(&param);
                        if extra.is_empty() {
                            e.layer = None;
                        }
                    }
                    if first.is_none() {
                        first = Some((layer, String::new(), String::new(), [0.0; 4]));
                    }
                }
            }
        }
        let (layer, palette, slot, color) = first.unwrap_or((layers[0], String::new(), String::new(), [0.0; 4]));
        linked_color = color;
        Ok((layer, palette, slot))
    })?;
    if !palette_id.is_empty() {
        applied = json!(filmcraft_color::to_hex(linked_color));
    } else if let Some(e) = s.active_sequence().and_then(|q| q.find_item(clip)).map(|(_, it)| it).and_then(|it| {
        let idx = layer_indices(&it.effects);
        idx.get(layer_index).and_then(|&ei| it.effects.get(ei))
    }) {
        applied = e.params.get(&param).map(|prm| json_value(&prm.value)).unwrap_or(Value::Null);
    }
    let mut out = json!({
        "clip": clip.0, "layer": layer_index, "param": param,
        "palette": if palette_id.is_empty() { Value::Null } else { json!(palette_id) },
        "slot": if slot_id.is_empty() { Value::Null } else { json!(slot_id) },
        "color": applied,
    });
    if layers.len() > 1 {
        out["layers"] = json!(layers);
    }
    Ok(out)
}

fn palette_from_layer(s: &mut Session, p: &Value) -> Result<Value> {
    let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("graphics.palettes.fromLayer", "need a `name`"))?.to_string();
    let clip = target_clip(s, p).ok_or_else(|| bad("graphics.palettes.fromLayer", "no graphic clip"))?;
    let (layer, _) = layer_effect_index(s, clip, p)?;
    let seq = active_seq(s)?;
    let id = unique_id(&gtemplate::slug(&name).replace('-', "_"), |candidate| s.project.palettes.iter().any(|pal| pal.id == candidate));
    let palette = s.edit("Create Color Palette", |project, _| -> Result<ColorPalette> {
        let e = layer_for(project, seq, clip, layer).ok_or_else(|| bad("graphics.palettes.fromLayer", "no such layer"))?;
        let mut colors = Vec::new();
        for (param, label) in color_params(e) {
            let color = match e.params.get(param).map(|prm| &prm.value) {
                Some(ParamValue::Color(c)) => *c,
                _ => match filmcraft_project::find_effect(&e.effect).and_then(|d| d.param(param)).map(|d| &d.default) {
                    Some(ParamValue::Color(c)) => *c,
                    _ => continue,
                },
            };
            colors.push(PaletteColor { id: param.to_string(), name: label.to_string(), color });
        }
        if colors.is_empty() {
            return Err(bad("graphics.palettes.fromLayer", "the layer has no colour properties"));
        }
        let palette = ColorPalette { id: id.clone(), name: name.clone(), colors };
        let links: Vec<(String, [f32; 4])> = palette.colors.iter().map(|c| (c.id.clone(), c.color)).collect();
        project.palettes.push(palette.clone());
        if let Some(e) = layer_for(project, seq, clip, layer) {
            for (param, color) in links {
                apply_color_to_param(e, &param, color);
                let extra = e.layer.get_or_insert_with(Default::default);
                extra.palette_links.insert(param.clone(), PaletteLink { palette: palette.id.clone(), slot: param });
            }
        }
        Ok(palette)
    })?;
    Ok(palette_json(&palette))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        query("graphics.styles.list", "List Graphic Styles", "{}", list_styles),
        spec(
            "graphics.styles.save",
            "Save Graphic Style",
            r#"{"clip":id?,"layer":n|name?,"name":str,"params":{param: value}? (default: the layer's style properties)}"#,
            has_graphic,
            save_style,
        ),
        spec("graphics.styles.apply", "Apply Graphic Style", r#"{"clip":id?,"layer":n|name?,"style":id|name}"#, has_graphic, apply_style),
        spec("graphics.styles.remove", "Remove Graphic Style", r#"{"style":id|name}"#, always, remove_style),
        query("graphics.palettes.list", "List Color Palettes", "{}", list_palettes),
        spec(
            "graphics.palettes.save",
            "Save Color Palette",
            r##"{"palette":id|name? (to update one),"id":str?,"name":str?,"colors":[{id?,name?,color:"#rrggbb"}]?}"##,
            always,
            save_palette,
        ),
        spec("graphics.palettes.remove", "Remove Color Palette", r#"{"palette":id|name}"#, always, remove_palette),
        spec(
            "graphics.palettes.link",
            "Link Color to Palette",
            r#"{"clip":id?,"layer":n|name?,"param":"fill_color|stroke_color|…","palette":id|name,"slot":id|name} (omit palette to unlink)"#,
            has_graphic,
            link_palette,
        ),
        spec("graphics.palettes.fromLayer", "New Palette from Layer", r#"{"clip":id?,"layer":n|name?,"name":str}"#, has_graphic, palette_from_layer),
    ]
}

#[cfg(test)]
mod tests;
