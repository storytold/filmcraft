//! Layer compositing commands: attach a layered composition to a timeline clip, or create and
//! edit a standalone Composition item (a sequence item with its own EffectCraft document, own
//! timeline, background and duration) that can be placed into other sequences any number of
//! times. Both use the same commands, properties and keyframes; rendering is hooked in
//! `filmcraft-render` (`compositing_layer` for clips and `seq_canvas` for composition sequences).

use std::sync::{Arc, Mutex};

use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::{
    BinId, ClipId, FileStamp, ItemId, ItemKind, Label, LinkedEffectCraftFile, MediaClip, MediaRef, ParamValue, Project, ProjectExpressionPreset,
    SequenceComposition,
};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always};
use crate::{EngineError, Result, Session, commands::bad};

pub use filmcraft_compositing::{EXPRESSION_PRESETS, ExpressionCompletion, ExpressionPreset, complete_expression, preset_expression};

fn err(msg: impl Into<String>) -> EngineError {
    EngineError::Other(msg.into())
}

/// Largest EffectCraft project file a linked composition will read.
const LINKED_PROJECT_MAX_BYTES: u64 = 128 << 20;

fn ensure_linked_unchanged(services: &dyn crate::Services, comp: &SequenceComposition) -> Result<()> {
    let Some(link) = &comp.linked else { return Ok(()) };
    if let Some(expected) = &link.stamp {
        match services.file_stamp(&link.path) {
            Ok(Some(actual)) if &actual != expected => {
                return Err(err(format!("the linked EffectCraft project `{}` changed on disk; it will be reloaded before the next edit", link.path)));
            }
            Ok(_) => {}
            Err(e) => return Err(err(format!("{}: {e}", link.path))),
        }
    }
    Ok(())
}

fn write_linked_document(services: &dyn crate::Services, comp: &mut SequenceComposition, recheck: bool) -> Result<()> {
    let Some(link) = comp.linked.clone() else { return Ok(()) };
    let _lease = crate::link::acquire_lease(services, &link.path).map_err(err)?;
    if recheck {
        ensure_linked_unchanged(services, comp)?;
    }
    let text = filmcraft_compositing::export_effectcraft_project(&comp.document, &link.paths, link.active_comp, &link.open_comps).map_err(err)?;
    services.write_file(&link.path, text.as_bytes()).map_err(|e| err(format!("could not write linked EffectCraft project {}: {e}", link.path)))?;
    if let Some(link) = &mut comp.linked {
        link.stamp = services.file_stamp(&link.path).ok().flatten();
        link.revision = Some(filmcraft_link::revision_of(text.as_bytes()));
    }
    Ok(())
}

/// Keep a composition document's dimensions in sync with its sequence. A linked composition checks
/// its `.ecproj` first and writes the resized document back, so external edits are never
/// overwritten.
pub(crate) fn sync_composition_and_link(services: &dyn crate::Services, comp: &mut SequenceComposition, width: u32, height: u32) -> Result<bool> {
    ensure_linked_unchanged(services, comp)?;
    let changed = filmcraft_compositing::sync_dimensions(&mut comp.document, width, height).map_err(err)?;
    if changed && comp.linked.is_some() {
        write_linked_document(services, comp, true)?;
    }
    Ok(changed)
}

fn read_linked_project(s: &Session, path: &str, cmd: &str) -> Result<String> {
    let bytes = s.services.read_file_bounded(path, LINKED_PROJECT_MAX_BYTES).map_err(|e| bad(cmd, format!("{path}: {e}")))?;
    String::from_utf8(bytes).map_err(|_| bad(cmd, format!("{path}: the EffectCraft project is not UTF-8 text")))
}

fn spec(
    id: &'static str,
    label: &'static str,
    params: &'static str,
    enabled: fn(&Session) -> std::result::Result<(), String>,
    run: fn(&mut Session, &Value) -> Result<Value>,
    journal: bool,
) -> CommandSpec {
    spec_in(&[], id, label, params, enabled, run, journal)
}

fn spec_in(
    menu: &'static [&'static str],
    id: &'static str,
    label: &'static str,
    params: &'static str,
    enabled: fn(&Session) -> std::result::Result<(), String>,
    run: fn(&mut Session, &Value) -> Result<Value>,
    journal: bool,
) -> CommandSpec {
    CommandSpec { id, label, menu, shortcut: None, params, enabled, run, journal, named: NamedKeys::NONE }
}

/// What a compositing command edits: a clip's document in `Project::compositing`, or a standalone
/// composition item's document on its sequence.
#[derive(Clone, Copy, Debug)]
enum CompTarget {
    Clip { seq: ItemId, clip: ClipId },
    Sequence(ItemId),
}

fn target(s: &Session, p: &Value) -> Result<CompTarget> {
    if let Some(id) = p.get("composition").or_else(|| p.get("item")).and_then(Value::as_u64) {
        let id = ItemId(id);
        let ok = s.project.sequence(id).is_some_and(|q| q.composition.is_some());
        if !ok {
            return Err(bad("compositing", format!("item {} is not a composition", id.0)));
        }
        return Ok(CompTarget::Sequence(id));
    }
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let named = p.get("clip").and_then(Value::as_u64).map(ClipId);
    let clip = if let Some(c) = named {
        Some(c)
    } else if let Some(&c) = s.state.selection.first().filter(|c| seq.find_item(**c).is_some()) {
        Some(c)
    } else if seq.composition.is_some() {
        return Ok(CompTarget::Sequence(seq_id));
    } else {
        None
    };
    let clip = clip.ok_or_else(|| bad("compositing", "no clip selected or named (`clip`) and the active sequence is not a composition"))?;
    if seq.find_item(clip).is_none() {
        return Err(bad("compositing", format!("clip {} is not in the active sequence", clip.0)));
    }
    Ok(CompTarget::Clip { seq: seq_id, clip })
}

fn doc_ref(project: &Project, target: CompTarget) -> Result<&Value> {
    match target {
        CompTarget::Clip { clip, .. } => {
            project.compositing.get(&clip).ok_or_else(|| err(format!("clip {} has no compositing document yet (run compositing.ensure first)", clip.0)))
        }
        CompTarget::Sequence(item) => project
            .sequence(item)
            .and_then(|q| q.composition.as_deref())
            .map(|c| &c.document)
            .ok_or_else(|| err(format!("composition {} has no document", item.0))),
    }
}

fn ensure_doc(project: &mut Project, seq_id: ItemId, clip: ClipId) -> Result<()> {
    if project.compositing.contains_key(&clip) {
        return Ok(());
    }
    let (width, height, rate, duration) = {
        let seq = project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
        let (_, item) = seq.find_item(clip).ok_or_else(|| err(format!("clip {} is not in the active sequence", clip.0)))?;
        (seq.settings.width, seq.settings.height, seq.settings.frame_rate, item.duration)
    };
    let doc = filmcraft_compositing::default_document(width, height, rate, duration).map_err(err)?;
    project.compositing.insert(clip, doc);
    Ok(())
}

fn status_value(project: &Project, target: CompTarget) -> Result<Value> {
    match target {
        CompTarget::Clip { clip, .. } => {
            let attached = project.compositing.get(&clip);
            let (width, height) = project
                .sequences()
                .find_map(|item| item.as_sequence().and_then(|seq| seq.find_item(clip).map(|_| (seq.settings.width, seq.settings.height))))
                .unwrap_or((0, 0));
            let mut out = json!({
                "clip": clip.0,
                "attached": attached.is_some(),
                "width": width,
                "height": height,
            });
            if let Some(doc) = attached {
                out["layers"] = json!(filmcraft_compositing::layers(doc).map_err(err)?);
                if let Ok(settings) = filmcraft_compositing::comp_settings(doc) {
                    out["workAreaStartSeconds"] = settings["workAreaStartSeconds"].clone();
                    out["workAreaEndSeconds"] = settings["workAreaEndSeconds"].clone();
                }
            }
            Ok(out)
        }
        CompTarget::Sequence(item) => {
            let seq = project.sequence(item).ok_or(EngineError::NoSequence)?;
            let comp = seq.composition.as_ref().ok_or_else(|| err(format!("composition {} has no document", item.0)))?;
            let settings = filmcraft_compositing::comp_settings(&comp.document).map_err(err)?;
            Ok(json!({
                "composition": item.0,
                "sequence": item.0,
                "item": item.0,
                "attached": true,
                "width": seq.settings.width,
                "height": seq.settings.height,
                "duration": comp.duration.0,
                "seconds": comp.duration.seconds(),
                "background": comp.background,
                "workAreaStartSeconds": settings["workAreaStartSeconds"],
                "workAreaEndSeconds": settings["workAreaEndSeconds"],
                "linked": comp.linked.as_ref().map(|l| json!({
                    "path": l.path,
                    "stamp": l.stamp,
                    "revision": l.revision,
                    "activeComp": l.active_comp,
                    "openComps": l.open_comps,
                    "comps": l.comps,
                })).unwrap_or(Value::Null),
                "layers": filmcraft_compositing::layers(&comp.document).map_err(err)?,
            }))
        }
    }
}

/// Run an edit on the target's compositing document, creating a clip document first.
fn edit_doc<R>(s: &mut Session, label: &str, p: &Value, f: impl FnOnce(&mut Value) -> std::result::Result<R, String>) -> Result<R> {
    let target = target(s, p)?;
    let services = s.services.clone();
    s.edit(label, |proj, _| match target {
        CompTarget::Clip { seq, clip } => {
            ensure_doc(proj, seq, clip)?;
            let (width, height) = proj.sequence(seq).map(|q| (q.settings.width, q.settings.height)).ok_or(EngineError::NoSequence)?;
            let doc = proj.compositing.get_mut(&clip).ok_or_else(|| err("compositing document vanished"))?;
            filmcraft_compositing::sync_dimensions(doc, width, height).map_err(err)?;
            f(doc).map_err(err)
        }
        CompTarget::Sequence(item) => {
            let (width, height) = proj.sequence(item).map(|q| (q.settings.width, q.settings.height)).ok_or(EngineError::NoSequence)?;
            let comp = proj.sequence_mut(item).and_then(|q| q.composition.as_mut()).ok_or_else(|| err("composition document vanished"))?;
            ensure_linked_unchanged(&*services, comp)?;
            filmcraft_compositing::sync_dimensions(&mut comp.document, width, height).map_err(err)?;
            let result = f(&mut comp.document).map_err(err)?;
            write_linked_document(&*services, comp, true)?;
            Ok(result)
        }
    })
}

fn layer_id(p: &Value) -> Result<u64> {
    p.get("layer").and_then(Value::as_u64).ok_or_else(|| bad("compositing", "missing `layer` (a layer id)"))
}

fn status_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let target = target(s, p)?;
    status_value(&s.project, target)
}

fn ensure_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let target = target(s, p)?;
    match target {
        CompTarget::Clip { seq, clip } => {
            if !s.project.compositing.contains_key(&clip) {
                s.edit("Enable Layer Compositing", |proj, _| {
                    ensure_doc(proj, seq, clip)?;
                    Ok(())
                })?;
            } else {
                let (width, height) = s.project.sequence(seq).map(|q| (q.settings.width, q.settings.height)).ok_or(EngineError::NoSequence)?;
                let stale =
                    s.project.compositing.get(&clip).and_then(|doc| filmcraft_compositing::comp_size(doc).ok()).is_some_and(|size| size != (width, height));
                if stale {
                    s.edit("Sync Compositing Size", |proj, _| {
                        let doc = proj.compositing.get_mut(&clip).ok_or_else(|| err("compositing document vanished"))?;
                        filmcraft_compositing::sync_dimensions(doc, width, height).map_err(err)?;
                        Ok(())
                    })?;
                }
            }
        }
        CompTarget::Sequence(item) => {
            let (width, height) = s.project.sequence(item).map(|q| (q.settings.width, q.settings.height)).ok_or(EngineError::NoSequence)?;
            let stale = s
                .project
                .sequence(item)
                .and_then(|q| q.composition.as_ref())
                .and_then(|c| filmcraft_compositing::comp_size(&c.document).ok())
                .is_some_and(|size| size != (width, height));
            if stale {
                let services = s.services.clone();
                s.edit("Sync Compositing Size", |proj, _| {
                    let comp = proj.sequence_mut(item).and_then(|q| q.composition.as_mut()).ok_or_else(|| err("composition document vanished"))?;
                    sync_composition_and_link(&*services, comp, width, height)?;
                    Ok(())
                })?;
            }
        }
    }
    status_value(&s.project, target)
}

fn remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let target = target(s, p)?;
    match target {
        CompTarget::Clip { clip, .. } => {
            if !s.project.compositing.contains_key(&clip) {
                return Err(bad("compositing.remove", format!("clip {} has no compositing document", clip.0)));
            }
            s.edit("Remove Layer Compositing", |proj, _| {
                proj.compositing.remove(&clip);
                Ok(())
            })?;
        }
        CompTarget::Sequence(item) => {
            if s.project.sequence(item).and_then(|q| q.composition.as_ref()).is_none() {
                return Err(bad("compositing.remove", format!("composition {} has no document", item.0)));
            }
            s.edit("Remove Composition Document", |proj, _| {
                if let Some(q) = proj.sequence_mut(item) {
                    q.composition = None;
                }
                Ok(())
            })?;
        }
    }
    Ok(json!({"attached": false, "clip": p.get("clip").cloned(), "composition": p.get("composition").cloned()}))
}

fn project_item_size(project: &Project, id: ItemId) -> Option<(u32, u32)> {
    match &project.item(id)?.kind {
        filmcraft_project::ItemKind::Sequence(seq) => Some((seq.settings.width, seq.settings.height)),
        filmcraft_project::ItemKind::Media(media) => media.info.video.as_ref().map(|v| (v.width, v.height)),
        filmcraft_project::ItemKind::Subclip { parent, .. } => project_item_size(project, *parent),
        filmcraft_project::ItemKind::Graphic { width, height, .. } => Some((*width, *height)),
        _ => None,
    }
}

fn composition_references(project: &Project, from: ItemId, target: ItemId, depth: usize) -> bool {
    if depth > 16 || from == target {
        return true;
    }
    let Some(comp) = project.sequence(from).and_then(|q| q.composition.as_ref()) else { return false };
    filmcraft_compositing::external_items(&comp.document)
        .unwrap_or_default()
        .into_iter()
        .any(|id| composition_references(project, ItemId(id), target, depth + 1))
}

fn external_layer_add_cmd(s: &mut Session, p: &Value, requested: &str) -> Result<Value> {
    const CMD: &str = "compositing.layer.add";
    let item_id = p
        .get("sourceItem")
        .or_else(|| p.get("projectItem"))
        .and_then(Value::as_u64)
        .map(ItemId)
        .ok_or_else(|| bad(CMD, "missing `sourceItem` (a project item id)"))?;
    let item = s.project.item(item_id).ok_or_else(|| bad(CMD, format!("no project item {}", item_id.0)))?;
    let actual = match &item.kind {
        filmcraft_project::ItemKind::Sequence(_) => "composition",
        filmcraft_project::ItemKind::Media(_) | filmcraft_project::ItemKind::Subclip { .. } => "media",
        _ => return Err(bad(CMD, "this project item has no picture to use as a compositing layer")),
    };
    if requested != "item" && requested != actual {
        return Err(bad(CMD, format!("item {} is a {actual}, not a {requested}", item_id.0)));
    }
    if actual == "composition" {
        let owner = match target(s, p)? {
            CompTarget::Sequence(id) => Some(id),
            CompTarget::Clip { seq, .. } => s.project.sequence(seq).filter(|q| q.composition.is_some()).map(|_| seq),
        };
        if let Some(owner) = owner
            && composition_references(&s.project, item_id, owner, 0)
        {
            return Err(bad(CMD, format!("adding composition {} here would create a cycle", item_id.0)));
        }
    }
    let (width, height) = project_item_size(&s.project, item_id).ok_or_else(|| bad(CMD, "this project item has no video dimensions"))?;
    let name = item.name.clone();
    let duration = item.duration();
    let fps = item.frame_rate().as_f64();
    let mut params = p.clone();
    params["sourceItem"] = json!(item_id.0);
    params["kind"] = json!(actual);
    params["width"] = json!(width);
    params["height"] = json!(height);
    params["fps"] = json!(fps);
    params["durationSeconds"] = json!(duration.seconds().max(0.1));
    if params.get("name").and_then(Value::as_str).is_none_or(|n| n.trim().is_empty()) {
        params["name"] = json!(name);
    }
    edit_doc(s, if actual == "composition" { "Add Nested Composition Layer" } else { "Add Media Layer" }, p, |doc| {
        filmcraft_compositing::add_external_layer(doc, &params)
    })
}

fn layer_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let kind = p
        .get("kind")
        .or_else(|| p.get("layerType"))
        .and_then(Value::as_str)
        .ok_or_else(|| bad("compositing.layer.add", "missing `kind` (solid, adjustment, text, shape, camera, light, null, composition or media)"))?
        .to_string();
    if matches!(kind.as_str(), "composition" | "media" | "item") {
        return external_layer_add_cmd(s, p, &kind);
    }
    edit_doc(s, "Add Compositing Layer", p, |doc| filmcraft_compositing::add_layer(doc, &kind, p))
}

fn layer_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Remove Compositing Layer", p, |doc| filmcraft_compositing::remove_layer(doc, layer).map(|_| json!({"removed": layer})))
}

fn layer_update_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Edit Compositing Layer", p, |doc| filmcraft_compositing::update_layer(doc, layer, p))
}

fn layer_move_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    let to =
        p.get("to").or_else(|| p.get("index")).and_then(Value::as_u64).ok_or_else(|| bad("compositing.layer.move", "missing `to` (0 = top of the stack)"))?
            as usize;
    edit_doc(s, "Move Compositing Layer", p, |doc| filmcraft_compositing::move_layer(doc, layer, to).map(|_| json!({"layer": layer, "to": to})))
}

fn layer_duplicate_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Duplicate Compositing Layer", p, |doc| filmcraft_compositing::duplicate_layer(doc, layer))
}

fn effect_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    let effect = p.get("effect").and_then(Value::as_str).ok_or_else(|| bad("compositing.effect.add", "missing `effect` (an effect id or name)"))?.to_string();
    edit_doc(s, "Add Compositing Effect", p, |doc| filmcraft_compositing::add_effect(doc, layer, &effect))
}

fn effect_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    let uid = p
        .get("uid")
        .or_else(|| p.get("effectUid"))
        .and_then(Value::as_u64)
        .ok_or_else(|| bad("compositing.effect.remove", "missing `uid` (the effect instance uid)"))?;
    edit_doc(s, "Remove Compositing Effect", p, |doc| filmcraft_compositing::remove_effect(doc, layer, uid).map(|_| json!({"removed": uid})))
}

fn effect_set_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    let uid = effect_uid(p)?;
    edit_doc(s, "Edit Compositing Effect", p, |doc| filmcraft_compositing::update_effect(doc, layer, uid, p))
}

fn effect_reset_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    let uid = effect_uid(p)?;
    edit_doc(s, "Reset Compositing Effect", p, |doc| filmcraft_compositing::reset_effect(doc, layer, uid))
}

fn effect_move_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    let uid = effect_uid(p)?;
    let to = p.get("to").or_else(|| p.get("index")).and_then(Value::as_u64).ok_or_else(|| bad("compositing.effect.move", "missing `to` (0 = first effect)"))?
        as usize;
    edit_doc(s, "Move Compositing Effect", p, |doc| filmcraft_compositing::move_effect(doc, layer, uid, to))
}

fn effect_uid(p: &Value) -> Result<u64> {
    p.get("uid").or_else(|| p.get("effectUid")).and_then(Value::as_u64).ok_or_else(|| bad("compositing.effect", "missing `uid` (the effect instance uid)"))
}

fn effect_catalog_cmd(_: &mut Session, _: &Value) -> Result<Value> {
    Ok(filmcraft_compositing::effects_catalog())
}

fn properties_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let target = target(s, p)?;
    let layer = layer_id(p)?;
    let doc = doc_ref(&s.project, target)?;
    Ok(json!({"layer": layer, "properties": filmcraft_compositing::properties(doc, layer).map_err(err)?}))
}

fn expression_presets_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(json!({
        "presets": EXPRESSION_PRESETS
            .iter()
            .map(|preset| json!({"id": preset.id, "label": preset.label, "expression": preset.expression, "colorOnly": preset.color_only}))
            .collect::<Vec<_>>(),
        "custom": s
            .project
            .expression_presets
            .iter()
            .map(|preset| json!({"name": preset.name, "expression": preset.expression, "colorOnly": preset.color_only}))
            .collect::<Vec<_>>(),
    }))
}

fn expression_time(p: &Value) -> Result<Tick> {
    if let Some(seconds) = p.get("time").and_then(Value::as_f64) {
        if !seconds.is_finite() {
            return Err(bad("compositing.expression", "`time` must be finite"));
        }
        return Ok(Tick::from_seconds_f64(seconds));
    }
    if let Some(ticks) = p.get("timeTicks").and_then(Value::as_i64) {
        return Ok(Tick(ticks));
    }
    Ok(Tick::ZERO)
}

fn expression_validate_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "compositing.expression.validate";
    let target = target(s, p)?;
    let layer = layer_id(p)?;
    let doc = doc_ref(&s.project, target)?;
    let text = match p.get("expression") {
        None | Some(Value::Null) => "",
        Some(Value::String(text)) => text.as_str(),
        Some(_) => return Err(bad(CMD, "`expression` must be a string or null")),
    };
    if text.trim().is_empty() {
        return Ok(json!({"valid": true, "value": Value::Null, "error": Value::Null}));
    }
    let at = expression_time(p)?;
    match filmcraft_compositing::evaluate_expression_text(doc, layer, p, at, text) {
        Ok(value) => {
            let duration = match target {
                CompTarget::Clip { seq, clip } => {
                    s.project.sequence(seq).and_then(|sequence| sequence.find_item(clip)).map(|(_, item)| item.duration).unwrap_or(at)
                }
                CompTarget::Sequence(item) => {
                    s.project.sequence(item).map(|sequence| sequence.duration().max(sequence.settings.frame_rate.frame_duration())).unwrap_or(at)
                }
            };
            let mut samples = Vec::new();
            for step in 0..5 {
                let time = duration.seconds() * step as f64 / 4.0;
                let tick = Tick::from_seconds_f64(time);
                if let Ok(value) = filmcraft_compositing::evaluate_expression_text(doc, layer, p, tick, text) {
                    samples.push(json!({"time": time, "value": value}));
                }
            }
            Ok(json!({
                "valid": true,
                "value": value,
                "error": Value::Null,
                "time": at.seconds(),
                "durationSeconds": duration.seconds(),
                "samples": samples,
            }))
        }
        Err(error) => Ok(json!({"valid": false, "value": Value::Null, "error": error, "samples": []})),
    }
}

fn expression_preset_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "compositing.expressionPreset.add";
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty()).ok_or_else(|| bad(CMD, "need `name`"))?;
    if name.chars().count() > 64 {
        return Err(bad(CMD, "`name` is longer than 64 characters"));
    }
    let expression = p.get("expression").and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).ok_or_else(|| bad(CMD, "need `expression`"))?;
    let target = target(s, p)?;
    let layer = layer_id(p)?;
    let doc = doc_ref(&s.project, target)?;
    let at = expression_time(p)?;
    let evaluated =
        filmcraft_compositing::evaluate_expression_text(doc, layer, p, at, expression).map_err(|error| bad(CMD, format!("invalid expression: {error}")))?;
    let color_only = p.get("colorOnly").and_then(Value::as_bool).unwrap_or(false);
    let (name, expression) = (name.to_string(), expression.to_string());
    if !s.project.expression_presets.iter().any(|preset| preset.name == name) && s.project.expression_presets.len() >= 64 {
        return Err(bad(CMD, "the project already has 64 saved expression presets"));
    }
    let key = name.clone();
    let updated = s.edit("Save Expression Preset", move |project, _| -> Result<bool> {
        if let Some(existing) = project.expression_presets.iter_mut().find(|preset| preset.name == key) {
            existing.expression = expression;
            existing.color_only = color_only;
            Ok(true)
        } else {
            project.expression_presets.push(ProjectExpressionPreset { name: key, expression, color_only });
            Ok(false)
        }
    })?;
    Ok(json!({"name": name, "updated": updated, "expression": p["expression"], "value": evaluated}))
}

fn expression_preset_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "compositing.expressionPreset.remove";
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty()).ok_or_else(|| bad(CMD, "need `name`"))?.to_string();
    if !s.project.expression_presets.iter().any(|preset| preset.name == name) {
        return Err(bad(CMD, format!("no saved expression preset named `{name}`")));
    }
    let key = name.clone();
    s.edit("Remove Expression Preset", move |project, _| -> Result<()> {
        project.expression_presets.retain(|preset| preset.name != key);
        Ok(())
    })?;
    Ok(json!({"removed": name}))
}

fn expression_preset_rename_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "compositing.expressionPreset.rename";
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty()).ok_or_else(|| bad(CMD, "need `name`"))?.to_string();
    let new_name =
        p.get("newName").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty()).ok_or_else(|| bad(CMD, "need `newName`"))?.to_string();
    if new_name.chars().count() > 64 {
        return Err(bad(CMD, "`newName` is longer than 64 characters"));
    }
    if !s.project.expression_presets.iter().any(|preset| preset.name == name) {
        return Err(bad(CMD, format!("no saved expression preset named `{name}`")));
    }
    if new_name != name && s.project.expression_presets.iter().any(|preset| preset.name == new_name) {
        return Err(bad(CMD, format!("a saved expression preset named `{new_name}` already exists")));
    }
    let (old, new) = (name.clone(), new_name.clone());
    s.edit("Rename Expression Preset", move |project, _| -> Result<()> {
        if let Some(preset) = project.expression_presets.iter_mut().find(|preset| preset.name == old) {
            preset.name = new;
        }
        Ok(())
    })?;
    Ok(json!({"renamed": name, "name": new_name}))
}

fn expression_preset_move_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "compositing.expressionPreset.move";
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty()).ok_or_else(|| bad(CMD, "need `name`"))?.to_string();
    let to = p.get("to").and_then(Value::as_u64).ok_or_else(|| bad(CMD, "need `to` (0-based index)"))? as usize;
    let from = s
        .project
        .expression_presets
        .iter()
        .position(|preset| preset.name == name)
        .ok_or_else(|| bad(CMD, format!("no saved expression preset named `{name}`")))?;
    let key = name.clone();
    let moved = s.edit("Move Expression Preset", move |project, _| -> Result<usize> {
        let Some(from) = project.expression_presets.iter().position(|preset| preset.name == key) else { return Ok(0) };
        let preset = project.expression_presets.remove(from);
        let to = to.min(project.expression_presets.len());
        project.expression_presets.insert(to, preset);
        Ok(to)
    })?;
    Ok(json!({"name": name, "from": from, "to": moved}))
}

fn expression_preset_export_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let names: Option<Vec<&str>> = p.get("names").and_then(Value::as_array).map(|values| values.iter().filter_map(Value::as_str).collect());
    let presets: Vec<Value> = s
        .project
        .expression_presets
        .iter()
        .filter(|preset| names.as_ref().is_none_or(|names| names.contains(&preset.name.as_str())))
        .map(|preset| json!({"name": preset.name, "expression": preset.expression, "colorOnly": preset.color_only}))
        .collect();
    Ok(json!({"presets": presets}))
}

fn expression_preset_import_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "compositing.expressionPreset.import";
    let incoming = p.get("presets").and_then(Value::as_array).ok_or_else(|| bad(CMD, "need `presets` array"))?;
    let replace = p.get("replace").and_then(Value::as_bool).unwrap_or(true);
    let mut cleaned: Vec<ProjectExpressionPreset> = Vec::new();
    for (index, entry) in incoming.iter().enumerate() {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| bad(CMD, format!("preset {index}: need `name`")))?;
        if name.chars().count() > 64 {
            return Err(bad(CMD, format!("preset {index}: `name` is longer than 64 characters")));
        }
        let expression = entry
            .get("expression")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| bad(CMD, format!("preset {index}: need `expression`")))?;
        filmcraft_compositing::validate_expression_syntax(expression).map_err(|error| bad(CMD, format!("preset {index} (`{name}`): {error}")))?;
        cleaned.push(ProjectExpressionPreset {
            name: name.to_string(),
            expression: expression.to_string(),
            color_only: entry.get("colorOnly").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    let report = s.edit("Import Expression Presets", move |project, _| -> Result<Value> {
        let (mut imported, mut updated, mut skipped) = (0usize, 0usize, 0usize);
        for preset in cleaned {
            if let Some(existing) = project.expression_presets.iter_mut().find(|item| item.name == preset.name) {
                if replace {
                    existing.expression = preset.expression;
                    existing.color_only = preset.color_only;
                    updated += 1;
                } else {
                    skipped += 1;
                }
            } else if project.expression_presets.len() >= 64 {
                skipped += 1;
            } else {
                project.expression_presets.push(preset);
                imported += 1;
            }
        }
        Ok(json!({
            "imported": imported,
            "updated": updated,
            "skipped": skipped,
            "custom": project.expression_presets.iter().map(|preset| json!({"name": preset.name, "expression": preset.expression, "colorOnly": preset.color_only})).collect::<Vec<_>>(),
        }))
    })?;
    Ok(report)
}

fn prop_set_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Set Compositing Property", p, |doc| filmcraft_compositing::set_property(doc, layer, p))
}

fn key_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Add Compositing Keyframe", p, |doc| filmcraft_compositing::add_key(doc, layer, p))
}

fn key_paste_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Paste Compositing Keyframes", p, |doc| filmcraft_compositing::paste_keys(doc, layer, p))
}

fn key_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Remove Compositing Keyframe", p, |doc| filmcraft_compositing::remove_key(doc, layer, p).map(|_| Value::Null))
}

fn layer_transform_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Transform Compositing Layer", p, |doc| filmcraft_compositing::set_transform(doc, layer, p))
}

fn key_move_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Move Compositing Keyframe", p, |doc| filmcraft_compositing::move_key(doc, layer, p))
}

fn layer_box_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let target = target(s, p)?;
    let layer = layer_id(p)?;
    let doc = doc_ref(&s.project, target)?;
    let time = p.get("time").and_then(Value::as_f64).map(Tick::from_seconds_f64).unwrap_or_default();
    filmcraft_compositing::layer_box(doc, layer, time).map_err(err)
}

fn mask_list_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let target = target(s, p)?;
    let layer = layer_id(p)?;
    let doc = doc_ref(&s.project, target)?;
    Ok(json!({"layer": layer, "masks": filmcraft_compositing::masks(doc, layer).map_err(err)?}))
}

fn mask_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Add Compositing Mask", p, |doc| filmcraft_compositing::add_mask(doc, layer, p))
}

fn mask_set_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    let uid = p.get("uid").or_else(|| p.get("maskUid")).and_then(Value::as_u64).ok_or_else(|| bad("compositing.mask.set", "missing `uid` (mask uid)"))?;
    edit_doc(s, "Edit Compositing Mask", p, |doc| filmcraft_compositing::update_mask(doc, layer, uid, p))
}

fn mask_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    let uid = p.get("uid").or_else(|| p.get("maskUid")).and_then(Value::as_u64).ok_or_else(|| bad("compositing.mask.remove", "missing `uid` (mask uid)"))?;
    edit_doc(s, "Remove Compositing Mask", p, |doc| filmcraft_compositing::remove_mask(doc, layer, uid).map(|_| json!({"removed": uid})))
}

fn key_move_many_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Move Compositing Keyframes", p, |doc| filmcraft_compositing::move_keys(doc, layer, p))
}

fn key_remove_many_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Remove Compositing Keyframes", p, |doc| filmcraft_compositing::remove_keys(doc, layer, p))
}

fn key_spatial_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Set Compositing Spatial Tangent", p, |doc| filmcraft_compositing::set_key_spatial(doc, layer, p))
}

fn time_remap_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Edit Compositing Time Remap", p, |doc| filmcraft_compositing::set_time_remap(doc, layer, p))
}

fn marker_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = if p.get("layer").is_some() { Some(layer_id(p)?) } else { None };
    edit_doc(s, "Add Compositing Marker", p, |doc| match layer {
        Some(layer) => filmcraft_compositing::add_marker(doc, layer, p),
        None => filmcraft_compositing::add_comp_marker(doc, p),
    })
}

fn marker_set_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = if p.get("layer").is_some() { Some(layer_id(p)?) } else { None };
    edit_doc(s, "Edit Compositing Marker", p, |doc| match layer {
        Some(layer) => filmcraft_compositing::set_marker(doc, layer, p),
        None => filmcraft_compositing::set_comp_marker(doc, p),
    })
}

fn marker_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = if p.get("layer").is_some() { Some(layer_id(p)?) } else { None };
    edit_doc(s, "Remove Compositing Marker", p, |doc| match layer {
        Some(layer) => filmcraft_compositing::remove_marker(doc, layer, p),
        None => filmcraft_compositing::remove_comp_marker(doc, p),
    })
}

fn key_options_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Edit Compositing Keyframe Options", p, |doc| filmcraft_compositing::set_key_options(doc, layer, p))
}

fn work_area_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let has_start = p.get("startSeconds").and_then(Value::as_f64).is_some();
    let has_end = p.get("endSeconds").and_then(Value::as_f64).is_some();
    if !has_start && !has_end {
        let target = target(s, p)?;
        let doc = doc_ref(&s.project, target)?;
        let settings = filmcraft_compositing::comp_settings(doc).map_err(err)?;
        return Ok(json!({
            "startSeconds": settings["workAreaStartSeconds"],
            "endSeconds": settings["workAreaEndSeconds"],
        }));
    }
    let mut params = json!({});
    if let Some(start) = p.get("startSeconds").and_then(Value::as_f64) {
        if !start.is_finite() {
            return Err(bad("compositing.workArea", "`startSeconds` must be finite"));
        }
        params["workAreaStartSeconds"] = json!(start);
    }
    if let Some(end) = p.get("endSeconds").and_then(Value::as_f64) {
        if !end.is_finite() {
            return Err(bad("compositing.workArea", "`endSeconds` must be finite"));
        }
        params["workAreaEndSeconds"] = json!(end);
    }
    edit_doc(s, "Set Compositing Work Area", p, |doc| filmcraft_compositing::update_comp_settings(doc, &params))
}

fn key_interp_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Set Compositing Keyframe Interpolation", p, |doc| filmcraft_compositing::set_key_interpolation(doc, layer, p))
}

fn key_ease_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Edit Compositing Keyframe Easing", p, |doc| filmcraft_compositing::set_key_ease(doc, layer, p))
}

fn exposed_list_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let target = target(s, p)?;
    let doc = doc_ref(&s.project, target)?;
    Ok(json!({"controls": filmcraft_compositing::exposed_controls(doc).map_err(err)?}))
}

fn exposed_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    edit_doc(s, "Expose Compositing Property", p, |doc| filmcraft_compositing::add_exposed_control(doc, p))
}

fn exposed_set_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    edit_doc(s, "Edit Exposed Control", p, |doc| filmcraft_compositing::update_exposed_control(doc, p))
}

fn exposed_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let id = p.get("id").and_then(Value::as_u64).ok_or_else(|| bad("compositing.exposed.remove", "missing `id` (exposed control id)"))?;
    edit_doc(s, "Remove Exposed Control", p, |doc| filmcraft_compositing::remove_exposed_control(doc, id))
}

fn tracker_list_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let target = target(s, p)?;
    let layer = layer_id(p)?;
    let doc = doc_ref(&s.project, target)?;
    Ok(json!({"layer": layer, "trackers": filmcraft_compositing::trackers(doc, layer).map_err(err)?}))
}

fn tracker_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Add Motion Tracker", p, |doc| filmcraft_compositing::add_tracker(doc, layer, p))
}

fn tracker_uid(p: &Value) -> Result<u64> {
    p.get("uid").or_else(|| p.get("tracker")).and_then(Value::as_u64).ok_or_else(|| bad("compositing.tracker", "missing `uid` (tracker uid)"))
}

fn tracker_track_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "compositing.tracker.track";
    let target = target(s, p)?;
    let layer = layer_id(p)?;
    let uid = tracker_uid(p)?;
    let duration = match target {
        CompTarget::Clip { seq, clip } => {
            let seq = s.project.sequence(seq).ok_or_else(|| bad(CMD, "clip sequence vanished"))?;
            let (_, item) = seq.find_item(clip).ok_or_else(|| bad(CMD, "clip vanished"))?;
            item.duration
        }
        CompTarget::Sequence(item) => {
            s.project.sequence(item).and_then(|q| q.composition.as_ref()).map(|c| c.duration).ok_or_else(|| bad(CMD, "composition vanished"))?
        }
    };
    let samples = p.get("frames").and_then(Value::as_u64).unwrap_or(12).clamp(2, 60) as usize;
    let last = duration.0.saturating_sub(1).max(0);
    let mut times = Vec::with_capacity(samples);
    for i in 0..samples {
        let t = if samples > 1 { (last * i as i64 / (samples as i64 - 1)).clamp(0, last) } else { 0 };
        times.push(Tick(t));
    }
    let mut frames = Vec::with_capacity(samples);
    for time in &times {
        let (w, h, rgba) = match target {
            CompTarget::Clip { clip, .. } => preview_rgba8(s, clip, *time, 320, 180).map_err(|e| bad(CMD, e.to_string()))?,
            CompTarget::Sequence(item) => preview_composition_rgba8(s, item, *time, 320, 180).map_err(|e| bad(CMD, e.to_string()))?,
        };
        frames.push(filmcraft_compositing::TrackerFrame { width: w, height: h, rgba });
    }
    edit_doc(s, "Track Motion", p, |doc| filmcraft_compositing::track_layer_frames(doc, layer, uid, &frames, &times))
}

fn tracker_apply_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    let uid = tracker_uid(p)?;
    let target_layer = p.get("target").and_then(Value::as_u64).unwrap_or(layer);
    edit_doc(s, "Apply Motion Tracker", p, |doc| filmcraft_compositing::apply_tracker(doc, layer, uid, target_layer))
}

fn tracker_stabilize_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let layer = layer_id(p)?;
    edit_doc(s, "Add Stabilization Effect", p, |doc| filmcraft_compositing::add_effect(doc, layer, "ec.distort.warpstabilizer"))
}

// ---------------------------------------------------------------------------------------------
// Standalone composition items

fn parse_background(v: Option<&Value>, cmd: &str) -> Result<[u8; 4]> {
    let default = [16u8, 18, 24, 255];
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(default) };
    if let Some(text) = v.as_str() {
        let hex = text.trim().trim_start_matches('#');
        let parse = |i: usize| u8::from_str_radix(hex.get(i..i + 2).unwrap_or(""), 16).ok();
        if !hex.is_ascii() || !(hex.len() == 6 || hex.len() == 8) {
            return Err(bad(cmd, "`background` must be #RRGGBB, #RRGGBBAA or [r,g,b,a] in 0..255"));
        }
        let a = if hex.len() == 8 { parse(6).ok_or_else(|| bad(cmd, "bad background alpha"))? } else { 255 };
        return Ok([
            parse(0).ok_or_else(|| bad(cmd, "bad background"))?,
            parse(2).ok_or_else(|| bad(cmd, "bad background"))?,
            parse(4).ok_or_else(|| bad(cmd, "bad background"))?,
            a,
        ]);
    }
    let arr = v.as_array().filter(|a| a.len() == 3 || a.len() == 4).ok_or_else(|| bad(cmd, "`background` must be #RRGGBB[A] or [r,g,b,a]"))?;
    let mut out = [255u8; 4];
    for (i, x) in arr.iter().enumerate() {
        let n = x.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad(cmd, "`background` components must be finite numbers"))?;
        if !(0.0..=255.0).contains(&n) {
            return Err(bad(cmd, "`background` components must be 0..255"));
        }
        out[i] = n.round() as u8;
    }
    Ok(out)
}

fn composition_create_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.create";
    let bin = crate::commands::bin_p(s, p, CMD)?;
    let active = s.active_sequence();
    let width = p.get("width").and_then(Value::as_u64).map(|n| n.clamp(16, 3840) as u32).or_else(|| active.map(|q| q.settings.width)).unwrap_or(1920);
    let height = p.get("height").and_then(Value::as_u64).map(|n| n.clamp(16, 2160) as u32).or_else(|| active.map(|q| q.settings.height)).unwrap_or(1080);
    filmcraft_project::validate_frame_size(width, height).map_err(|e| bad(CMD, e))?;
    let duration_secs = p.get("durationSeconds").and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(5.0);
    if !(0.1..=3600.0).contains(&duration_secs) {
        return Err(bad(CMD, "`durationSeconds` must be between 0.1 and 3600"));
    }
    let duration = Tick::from_seconds_f64(duration_secs);
    let rate = match p.get("fps").and_then(Value::as_u64) {
        Some(fps) => FrameRate::new(fps.clamp(1, 120) as i64, 1),
        None => active.map(|q| q.settings.frame_rate).unwrap_or(FrameRate::new(30, 1)),
    };
    let background = parse_background(p.get("background"), CMD)?;
    let audio = p.get("audio").and_then(Value::as_bool).unwrap_or(false);
    let mut name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).unwrap_or("Composition").to_string();
    if name.len() > 120 || name.chars().any(|c| c.is_control()) {
        return Err(bad(CMD, "`name` must be at most 120 printable characters"));
    }
    {
        let names: std::collections::HashSet<&str> = s.project.items.values().map(|i| i.name.as_str()).collect();
        if names.contains(name.as_str()) {
            let base = name.clone();
            let mut k = 2;
            while names.contains(format!("{base} {k}").as_str()) {
                k += 1;
            }
            name = format!("{base} {k}");
        }
    }
    let mut doc = filmcraft_compositing::default_document(width, height, rate, duration).map_err(err)?;
    // The default document's source layer shows the canvas background for a standalone composition.
    if let Ok(layers) = filmcraft_compositing::layers(&doc)
        && let Some(src) = layers.iter().find(|l| l["kind"] == json!("source")).and_then(|l| l["id"].as_u64())
    {
        let _ = filmcraft_compositing::update_layer(&mut doc, src, &json!({"name": "Background"}));
    }
    let mut settings = filmcraft_project::SequenceSettings { width, height, frame_rate: rate, ..Default::default() };
    settings.preset = format!("{width}x{height} {}", rate.label());
    settings.validate().map_err(|e| bad(CMD, e))?;
    let background_copy = background;
    let id = s.edit("Create Composition", |pr, st| {
        let id = pr.new_sequence(&name, settings, 1, usize::from(audio), bin);
        if let Some(q) = pr.sequence_mut(id) {
            if let Some(t) = q.video_tracks.first_mut() {
                t.name = "Composition".into();
            }
            if let Some(t) = q.audio_tracks.first_mut() {
                t.name = "Composition Audio".into();
            }
            q.composition = Some(Box::new(SequenceComposition { document: doc, background: background_copy, duration, linked: None }));
        }
        st.active_sequence = Some(id);
        if !st.open_sequences.contains(&id) {
            st.open_sequences.push(id);
        }
        st.selection.clear();
        st.project_selection = vec![id];
        Ok(id)
    })?;
    s.events.push(crate::Event::OpenSequence(id));
    let status = status_value(&s.project, CompTarget::Sequence(id))?;
    let mut out = status;
    out["created"] = json!(true);
    Ok(out)
}

fn composition_set_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.set";
    let item = p.get("item").or_else(|| p.get("composition")).and_then(Value::as_u64).map(ItemId).ok_or_else(|| bad(CMD, "need `item`"))?;
    if s.project.sequence(item).and_then(|q| q.composition.as_ref()).is_none() {
        return Err(bad(CMD, format!("item {} is not a composition", item.0)));
    }
    let name = match p.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            let text = text.trim().to_string();
            if text.is_empty() || text.len() > 120 || text.chars().any(|c| c.is_control()) {
                return Err(bad(CMD, "`name` must be 1..=120 printable characters"));
            }
            Some(text)
        }
        Some(_) => return Err(bad(CMD, "`name` must be a string")),
    };
    let background = if p.get("background").is_some() { Some(parse_background(p.get("background"), CMD)?) } else { None };
    let duration = match p.get("durationSeconds").filter(|v| !v.is_null()) {
        Some(v) => {
            let secs =
                v.as_f64().filter(|n| n.is_finite() && (0.1..=3600.0).contains(n)).ok_or_else(|| bad(CMD, "`durationSeconds` must be between 0.1 and 3600"))?;
            Some(Tick::from_seconds_f64(secs))
        }
        None => None,
    };
    if name.is_none() && background.is_none() && duration.is_none() {
        return Err(bad(CMD, "nothing to change: pass `name`, `background` or `durationSeconds`"));
    }
    let services = s.services.clone();
    s.edit("Edit Composition", |proj, _| -> Result<()> {
        if let Some(comp) = proj.sequence(item).and_then(|q| q.composition.as_deref()) {
            ensure_linked_unchanged(&*services, comp)?;
        }
        if let Some(name) = &name
            && let Some(it) = proj.item_mut(item)
        {
            it.name = name.clone();
        }
        let comp = proj.sequence_mut(item).and_then(|q| q.composition.as_mut()).ok_or_else(|| err("composition vanished"))?;
        if let Some(bg) = background {
            comp.background = bg;
        }
        if let Some(d) = duration {
            comp.duration = d;
            filmcraft_compositing::set_duration(&mut comp.document, d).map_err(err)?;
        }
        write_linked_document(&*services, comp, true)?;
        Ok(())
    })?;
    let mut out = status_value(&s.project, CompTarget::Sequence(item))?;
    if let Some(name) = name {
        out["name"] = json!(name);
    }
    Ok(out)
}

fn composition_settings_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.settings";
    let item = match p.get("item").or_else(|| p.get("composition")).and_then(Value::as_u64) {
        Some(id) => ItemId(id),
        None => s
            .state
            .active_sequence
            .filter(|id| s.project.sequence(*id).and_then(|q| q.composition.as_ref()).is_some())
            .ok_or_else(|| bad(CMD, "no active composition item; open or select a composition"))?,
    };
    if s.project.sequence(item).and_then(|q| q.composition.as_ref()).is_none() {
        return Err(bad(CMD, format!("item {} is not a composition", item.0)));
    }
    let editing = p.as_object().is_some_and(|m| m.keys().any(|k| !matches!(k.as_str(), "item" | "composition")));
    if !editing {
        let doc = s.project.sequence(item).and_then(|q| q.composition.as_ref()).map(|c| &c.document).ok_or_else(|| err("composition document vanished"))?;
        let settings = filmcraft_compositing::comp_settings(doc).map_err(err)?;
        return Ok(json!({"item": item.0, "composition": item.0, "settings": settings}));
    }
    let name = match p.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            let text = text.trim().to_string();
            if text.is_empty() || text.len() > 120 || text.chars().any(|c| c.is_control()) {
                return Err(bad(CMD, "`name` must be 1..=120 printable characters"));
            }
            Some(text)
        }
        Some(_) => return Err(bad(CMD, "`name` must be a string")),
    };
    let background = if p.get("background").is_some() { Some(parse_background(p.get("background"), CMD)?) } else { None };
    let duration = match p.get("durationSeconds").filter(|v| !v.is_null()) {
        Some(v) => {
            let secs =
                v.as_f64().filter(|n| n.is_finite() && (0.1..=3600.0).contains(n)).ok_or_else(|| bad(CMD, "`durationSeconds` must be between 0.1 and 3600"))?;
            Some(Tick::from_seconds_f64(secs))
        }
        None => None,
    };
    let rate = match p.get("fps").filter(|v| !v.is_null()) {
        Some(v) => {
            let fps = v.as_f64().filter(|n| n.is_finite() && *n > 0.0 && *n <= 240.0).ok_or_else(|| bad(CMD, "`fps` must be between 0 and 240"))?;
            let rate = FrameRate::from_f64(fps);
            if rate.num <= 0 || rate.frame_duration() <= Tick::ZERO {
                return Err(bad(CMD, "fps must be a positive frame rate"));
            }
            Some(rate)
        }
        None => None,
    };
    let services = s.services.clone();
    s.edit("Edit Composition Settings", |proj, _| -> Result<()> {
        if let Some(comp) = proj.sequence(item).and_then(|q| q.composition.as_deref()) {
            ensure_linked_unchanged(&*services, comp)?;
        }
        if let Some(name) = &name
            && let Some(it) = proj.item_mut(item)
        {
            it.name = name.clone();
        }
        if let Some(rate) = rate
            && let Some(seq) = proj.sequence_mut(item)
        {
            seq.settings.frame_rate = rate;
            seq.settings.preset = format!("{}x{} {}", seq.settings.width, seq.settings.height, rate.label());
        }
        let comp = proj.sequence_mut(item).and_then(|q| q.composition.as_mut()).ok_or_else(|| err("composition vanished"))?;
        if let Some(bg) = background {
            comp.background = bg;
        }
        if let Some(d) = duration {
            comp.duration = d;
        }
        let mut doc_params = p.clone();
        if let Some(d) = duration {
            doc_params["durationSeconds"] = json!(d.seconds());
        }
        filmcraft_compositing::update_comp_settings(&mut comp.document, &doc_params).map_err(err)?;
        if let Some(d) = duration {
            filmcraft_compositing::set_duration(&mut comp.document, d).map_err(err)?;
        }
        write_linked_document(&*services, comp, true)?;
        Ok(())
    })?;
    let doc = s.project.sequence(item).and_then(|q| q.composition.as_ref()).map(|c| &c.document).ok_or_else(|| err("composition vanished"))?;
    let settings = filmcraft_compositing::comp_settings(doc).map_err(err)?;
    let mut out = json!({"item": item.0, "composition": item.0, "settings": settings});
    if let Some(name) = name {
        out["name"] = json!(name);
    }
    Ok(out)
}

fn composition_open_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.open";
    let item = p.get("item").or_else(|| p.get("composition")).and_then(Value::as_u64).map(ItemId).ok_or_else(|| bad(CMD, "need `item`"))?;
    if s.project.sequence(item).and_then(|q| q.composition.as_ref()).is_none() {
        return Err(bad(CMD, format!("item {} is not a composition", item.0)));
    }
    s.state.active_sequence = Some(item);
    if !s.state.open_sequences.contains(&item) {
        s.state.open_sequences.push(item);
    }
    s.state.selection.clear();
    s.events.push(crate::Event::OpenSequence(item));
    let mut out = status_value(&s.project, CompTarget::Sequence(item))?;
    out["opened"] = json!(true);
    Ok(out)
}

pub(crate) fn composition_item_for_link(s: &Session, p: &Value, cmd: &str) -> Result<ItemId> {
    if let Some(id) = p.get("item").or_else(|| p.get("composition")).and_then(Value::as_u64) {
        let id = ItemId(id);
        if s.project.sequence(id).and_then(|q| q.composition.as_ref()).is_none() {
            return Err(bad(cmd, format!("item {} is not a composition", id.0)));
        }
        return Ok(id);
    }
    s.state
        .active_sequence
        .filter(|id| s.project.sequence(*id).and_then(|q| q.composition.as_ref()).is_some())
        .ok_or_else(|| bad(cmd, "no active composition item; open or select a composition"))
}

fn apply_linked_import(
    seq: &mut filmcraft_project::Sequence,
    imported: filmcraft_compositing::ImportedEffectCraft,
    stamp: Option<FileStamp>,
    path: String,
    revision: Option<String>,
) {
    let active_comp = imported.active_comp;
    let open_comps = imported.open_comps.clone();
    let comps: Vec<filmcraft_project::LinkedComposition> =
        imported.comps.iter().map(|comp| filmcraft_project::LinkedComposition { id: comp.id, name: comp.name.clone() }).collect();
    if filmcraft_project::validate_frame_size(imported.width, imported.height).is_ok() {
        seq.settings.width = imported.width;
        seq.settings.height = imported.height;
    }
    let rate = FrameRate::from_f64(imported.fps);
    if rate.num > 0 && rate.frame_duration() > Tick::ZERO {
        seq.settings.frame_rate = rate;
    }
    seq.settings.preset = format!("{}x{} {}", seq.settings.width, seq.settings.height, seq.settings.frame_rate.label());
    if let Some(comp) = seq.composition.as_mut() {
        comp.document = imported.document;
        comp.background = imported.background;
        comp.duration = Tick::from_seconds_f64(imported.duration_seconds.clamp(0.1, 3600.0));
        if let Some(link) = &mut comp.linked {
            link.path = path;
            link.stamp = stamp;
            link.paths = imported.paths;
            link.revision = revision;
            link.active_comp = Some(active_comp);
            link.open_comps = open_comps;
            link.comps = comps;
        }
    }
}

/// A linked EffectCraft project whose file no longer matches the stamp FilmCraft recorded: it
/// changed on disk (or disappeared) and could not be reloaded automatically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedConflict {
    pub item: ItemId,
    pub path: String,
    pub recorded: Option<FileStamp>,
    pub found: Option<FileStamp>,
}

/// Every linked composition whose external file differs from its recorded stamp.
pub fn linked_conflicts(s: &Session) -> Vec<LinkedConflict> {
    s.project
        .sequences()
        .filter_map(|item| {
            let link = item.as_sequence()?.composition.as_deref()?.linked.as_ref()?;
            let found = s.services.file_stamp(&link.path).ok().flatten();
            (found != link.stamp).then(|| LinkedConflict { item: item.id, path: link.path.clone(), recorded: link.stamp, found })
        })
        .collect()
}

/// The conflict of one linked composition, when its external file differs from its recorded stamp.
pub fn linked_conflict(s: &Session, item: ItemId) -> Option<LinkedConflict> {
    let link = s.project.sequence(item)?.composition.as_deref()?.linked.as_ref()?;
    let found = s.services.file_stamp(&link.path).ok().flatten();
    (found != link.stamp).then(|| LinkedConflict { item, path: link.path.clone(), recorded: link.stamp, found })
}

/// Reload linked EffectCraft `.ecproj` compositions whose file changed on disk. Called before
/// commands and from the desktop frame loop, so editing in EffectCraft updates FilmCraft like a
/// dynamic link. Returns how many compositions were refreshed.
pub fn refresh_linked_effectcraft(s: &mut Session) -> Result<usize> {
    let pending: Vec<(ItemId, LinkedEffectCraftFile)> = s
        .project
        .sequences()
        .filter_map(|item| {
            let comp = item.as_sequence()?.composition.as_deref()?;
            Some((item.id, comp.linked.clone()?))
        })
        .collect();
    if pending.is_empty() {
        return Ok(0);
    }
    let mut updates = Vec::new();
    for (item, link) in pending {
        let current = s.services.file_stamp(&link.path).ok().flatten();
        let changed = current != link.stamp;
        if !changed {
            continue;
        }
        let Ok(bytes) = s.services.read_file_bounded(&link.path, LINKED_PROJECT_MAX_BYTES) else { continue };
        let revision = Some(filmcraft_link::revision_of(&bytes));
        let Ok(text) = String::from_utf8(bytes) else { continue };
        let Ok(imported) = filmcraft_compositing::import_effectcraft_project(&text, std::path::Path::new(&link.path).parent()) else { continue };
        updates.push((item, imported, current, link.path, revision));
    }
    let count = updates.len();
    if count == 0 {
        return Ok(0);
    }
    s.edit("Reload Linked EffectCraft Project", move |proj, _| {
        for (item, imported, stamp, path, revision) in updates {
            if let Some(seq) = proj.sequence_mut(item) {
                apply_linked_import(seq, imported, stamp, path, revision);
            }
        }
        Ok(())
    })?;
    Ok(count)
}

fn composition_open_effectcraft_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.openEffectCraft";
    let path = p
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad(CMD, "need `path` (an EffectCraft .ecproj file)"))?
        .to_string();
    let bin = crate::commands::bin_p(s, p, CMD)?;
    let wanted_comp = match p.get("comp").filter(|value| !value.is_null()) {
        None => None,
        Some(value) => Some(value.as_u64().filter(|id| *id > 0).ok_or_else(|| bad(CMD, "`comp` must be a positive composition item id"))?),
    };
    let text = read_linked_project(s, &path, CMD)?;
    let imported = filmcraft_compositing::import_effectcraft_project_for_comp(&text, std::path::Path::new(&path).parent(), wanted_comp)
        .map_err(|e| bad(CMD, format!("{path}: {e}")))?;
    filmcraft_project::validate_frame_size(imported.width, imported.height).map_err(|e| bad(CMD, format!("{path}: {e}")))?;
    let mut rate = FrameRate::from_f64(imported.fps);
    if rate.num <= 0 || rate.frame_duration() <= Tick::ZERO {
        rate = s.active_sequence().map(|q| q.settings.frame_rate).unwrap_or(FrameRate::new(30, 1));
    }
    let duration = Tick::from_seconds_f64(imported.duration_seconds.clamp(0.1, 3600.0));
    let width = imported.width;
    let height = imported.height;
    let background = imported.background;
    let default_name = std::path::Path::new(&path).file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("EffectCraft Project");
    let mut name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).unwrap_or_else(|| imported.name.trim()).to_string();
    if name.is_empty() {
        name = default_name.to_string();
    }
    if name.len() > 120 || name.chars().any(|c| c.is_control()) {
        return Err(bad(CMD, "`name` must be at most 120 printable characters"));
    }
    {
        let names: std::collections::HashSet<&str> = s.project.items.values().map(|i| i.name.as_str()).collect();
        if names.contains(name.as_str()) {
            let base = name.clone();
            let mut k = 2;
            while names.contains(format!("{base} {k}").as_str()) {
                k += 1;
            }
            name = format!("{base} {k}");
        }
    }
    let stamp = s.services.file_stamp(&path).ok().flatten();
    let revision = Some(filmcraft_link::revision_of(text.as_bytes()));
    let paths = imported.paths;
    let active_comp = imported.active_comp;
    let open_comps = imported.open_comps.clone();
    let comps: Vec<filmcraft_project::LinkedComposition> =
        imported.comps.iter().map(|comp| filmcraft_project::LinkedComposition { id: comp.id, name: comp.name.clone() }).collect();
    let doc = imported.document;
    let mut settings = filmcraft_project::SequenceSettings { width, height, frame_rate: rate, ..Default::default() };
    settings.preset = format!("{width}x{height} {}", rate.label());
    settings.validate().map_err(|e| bad(CMD, e))?;
    let id = s.edit("Open EffectCraft Project", |pr, st| {
        let id = pr.new_sequence(&name, settings, 1, 0, bin);
        if let Some(q) = pr.sequence_mut(id) {
            if let Some(t) = q.video_tracks.first_mut() {
                t.name = "Composition".into();
            }
            q.composition = Some(Box::new(SequenceComposition {
                document: doc,
                background,
                duration,
                linked: Some(LinkedEffectCraftFile { path: path.clone(), stamp, paths, revision, active_comp: Some(active_comp), open_comps, comps }),
            }));
        }
        st.active_sequence = Some(id);
        if !st.open_sequences.contains(&id) {
            st.open_sequences.push(id);
        }
        st.selection.clear();
        st.project_selection = vec![id];
        Ok(id)
    })?;
    s.events.push(crate::Event::OpenSequence(id));
    let mut prefs = s.prefs.clone();
    prefs.note_recent_effectcraft(&path);
    let _ = s.set_prefs(prefs);
    let mut out = status_value(&s.project, CompTarget::Sequence(id))?;
    out["created"] = json!(true);
    out["opened"] = json!(true);
    Ok(out)
}

fn composition_resolve_conflict_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.resolveConflict";
    let action = p.get("action").and_then(Value::as_str).ok_or_else(|| bad(CMD, "need `action` (`reload` or `keepLocal`)"))?;
    match action {
        "reload" => {
            let mut out = composition_reload_linked_cmd(s, p)?;
            out["resolved"] = json!("reload");
            Ok(out)
        }
        "keepLocal" => {
            let item = composition_item_for_link(s, p, CMD)?;
            if s.project.sequence(item).and_then(|q| q.composition.as_ref()).and_then(|c| c.linked.as_ref()).is_none() {
                return Err(bad(CMD, format!("composition {} is not linked to an EffectCraft project", item.0)));
            }
            let services = s.services.clone();
            s.edit("Keep FilmCraft Version of Linked EffectCraft Project", |proj, _| {
                let comp = proj.sequence_mut(item).and_then(|q| q.composition.as_mut()).ok_or_else(|| err("composition vanished"))?;
                if comp.linked.is_none() {
                    return Err(err(format!("composition {} is not linked to an EffectCraft project", item.0)));
                }
                write_linked_document(&*services, comp, false)?;
                Ok(())
            })?;
            let mut out = status_value(&s.project, CompTarget::Sequence(item))?;
            out["resolved"] = json!("keepLocal");
            out["reloaded"] = json!(false);
            Ok(out)
        }
        other => Err(bad(CMD, format!("unknown action `{other}` (use `reload` or `keepLocal`)"))),
    }
}

fn composition_select_linked_comp_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.selectLinkedComp";
    let item = composition_item_for_link(s, p, CMD)?;
    let comp_id = p.get("comp").and_then(Value::as_u64).filter(|id| *id > 0).ok_or_else(|| bad(CMD, "need `comp` (a positive composition item id)"))?;
    let (link, current) = {
        let seq = s.project.sequence(item).ok_or(EngineError::NoSequence)?;
        let comp = seq.composition.as_ref().ok_or_else(|| err(format!("composition {} has no document", item.0)))?;
        let link = comp.linked.clone().ok_or_else(|| bad(CMD, format!("composition {} is not linked to an EffectCraft project", item.0)))?;
        (link, comp.clone())
    };
    ensure_linked_unchanged(&*s.services, &current)?;
    let text = read_linked_project(s, &link.path, CMD).map_err(|e| bad(CMD, e.to_string()))?;
    let imported = filmcraft_compositing::import_effectcraft_project_for_comp(&text, std::path::Path::new(&link.path).parent(), Some(comp_id))
        .map_err(|e| bad(CMD, format!("{}: {e}", link.path)))?;
    let stamp = s.services.file_stamp(&link.path).ok().flatten();
    let revision = Some(filmcraft_link::revision_of(text.as_bytes()));
    let path = link.path.clone();
    s.edit("Select Linked EffectCraft Composition", |proj, _| {
        let seq = proj.sequence_mut(item).ok_or(EngineError::NoSequence)?;
        apply_linked_import(seq, imported, stamp, path, revision);
        Ok(())
    })?;
    let mut out = status_value(&s.project, CompTarget::Sequence(item))?;
    out["selectedComp"] = json!(comp_id);
    Ok(out)
}

fn composition_reload_linked_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.reloadLinked";
    let item = composition_item_for_link(s, p, CMD)?;
    let link = s
        .project
        .sequence(item)
        .and_then(|q| q.composition.as_ref())
        .and_then(|c| c.linked.clone())
        .ok_or_else(|| bad(CMD, format!("composition {} is not linked to an EffectCraft project", item.0)))?;
    let text = read_linked_project(s, &link.path, CMD).map_err(|e| bad(CMD, e.to_string()))?;
    let imported = filmcraft_compositing::import_effectcraft_project(&text, std::path::Path::new(&link.path).parent())
        .map_err(|e| bad(CMD, format!("{}: {e}", link.path)))?;
    let stamp = s.services.file_stamp(&link.path).ok().flatten();
    let revision = Some(filmcraft_link::revision_of(text.as_bytes()));
    let path = link.path.clone();
    s.edit("Reload Linked EffectCraft Project", |proj, _| {
        let seq = proj.sequence_mut(item).ok_or(EngineError::NoSequence)?;
        apply_linked_import(seq, imported, stamp, path, revision);
        Ok(())
    })?;
    let mut out = status_value(&s.project, CompTarget::Sequence(item))?;
    out["reloaded"] = json!(true);
    Ok(out)
}

fn composition_unlink_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.unlink";
    let item = composition_item_for_link(s, p, CMD)?;
    if s.project.sequence(item).and_then(|q| q.composition.as_ref()).and_then(|c| c.linked.as_ref()).is_none() {
        return Err(bad(CMD, format!("composition {} is not linked to an EffectCraft project", item.0)));
    }
    s.edit("Unlink EffectCraft Project", |proj, _| {
        if let Some(comp) = proj.sequence_mut(item).and_then(|q| q.composition.as_mut()) {
            comp.linked = None;
        }
        Ok(())
    })?;
    let mut out = status_value(&s.project, CompTarget::Sequence(item))?;
    out["unlinked"] = json!(true);
    Ok(out)
}

fn composition_insert_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.insert";
    let item = p.get("item").or_else(|| p.get("composition")).and_then(Value::as_u64).map(ItemId).ok_or_else(|| bad(CMD, "need `item`"))?;
    if s.project.sequence(item).and_then(|q| q.composition.as_ref()).is_none() {
        return Err(bad(CMD, format!("item {} is not a composition", item.0)));
    }
    let target_seq = match p.get("sequence").and_then(Value::as_u64) {
        Some(id) => Some(ItemId(id)),
        None => s.state.active_sequence,
    };
    let target_seq = target_seq.ok_or(EngineError::NoSequence)?;
    if s.project.sequence(target_seq).is_none() {
        return Err(bad(CMD, "no such target sequence"));
    }
    let previous_active = s.state.active_sequence;
    let previous_selection = s.state.selection.clone();
    let switched = previous_active != Some(target_seq);
    if switched {
        s.state.active_sequence = Some(target_seq);
    }
    let mut place = json!({"item": item.0});
    if let Some(o) = place.as_object_mut() {
        for key in ["track", "audioTrack", "time", "seconds", "frame", "duration", "sourceIn", "insert", "video", "audio"] {
            if let Some(v) = p.get(key) {
                o.insert(key.into(), v.clone());
            }
        }
        if !o.contains_key("time") && !o.contains_key("seconds") && !o.contains_key("frame") {
            let at = if target_seq == previous_active.unwrap_or(target_seq) {
                s.playhead()
            } else {
                s.state.playheads.get(&target_seq).copied().unwrap_or_default()
            };
            o.insert("time".into(), json!(at.0));
        }
        if !o.contains_key("duration") && !o.contains_key("sourceIn") {
            // default to the composition's full duration (timeline.place uses the item duration too)
        }
        if !o.contains_key("track") && !o.contains_key("audioTrack") {
            let target = s.project.sequence(target_seq).ok_or(EngineError::NoSequence)?;
            if let Some(t) = target.video_tracks.first() {
                o.insert("track".into(), json!(t.id.0));
            }
        }
    }
    let placed = s.execute("timeline.place", place);
    if switched {
        s.state.active_sequence = previous_active;
        s.state.selection = previous_selection;
    }
    let mut out = placed?;
    out["item"] = json!(item.0);
    out["sequence"] = json!(target_seq.0);
    Ok(out)
}

/// Default output path of a flattened composition: beside the saved project, or in the system temp
/// folder when the project has no file yet; never overwrites an existing file.
fn default_flatten_path(s: &Session, name: &str, extension: &str) -> String {
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_') { c } else { '_' }).collect();
    let stem = safe.trim().trim_matches('_').trim();
    let stem = if stem.is_empty() { "Composition" } else { stem };
    let dir = s
        .path
        .as_deref()
        .and_then(|path| std::path::Path::new(path).parent())
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("FilmCraft Flattens"));
    let mut n = 1u64;
    loop {
        let file = if n == 1 { format!("{stem} Flattened.{extension}") } else { format!("{stem} Flattened {n}.{extension}") };
        let candidate = dir.join(file).to_string_lossy().into_owned();
        if !std::path::Path::new(&candidate).exists() && !s.flatten_jobs.iter().any(|pending| pending.out_path == candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// The chosen output format, size, range, frame rate and audio of a flatten job.
#[derive(Clone)]
pub(crate) struct FlattenRender {
    pub format: &'static str,
    pub profile: &'static str,
    pub alpha: bool,
    pub width: u32,
    pub height: u32,
    pub frame_size: Option<(u32, u32)>,
    pub start: Tick,
    pub duration: Tick,
    pub total_duration: Tick,
    pub fps: FrameRate,
    pub fps_requested: Option<FrameRate>,
    pub audio: bool,
    /// Selected audio tracks, numbered from 1. Empty when audio is off.
    pub audio_tracks: Vec<u32>,
}

fn frame_rate_value(rate: FrameRate) -> f64 {
    rate.num as f64 / rate.den as f64
}

/// Strictly parse one time field (`start…`/`end…`/`duration…`): wrong types are refused instead
/// of being ignored. Times are relative to the flattened composition or clip timeline.
fn flatten_time_p(p: &Value, prefix: &str, rate: FrameRate, drop_frame: bool, cmd: &str) -> Result<Option<Tick>> {
    let key = |n: &str| if prefix.is_empty() { n.to_string() } else { format!("{prefix}{}{}", n[..1].to_uppercase(), &n[1..]) };
    if let Some(v) = p.get(key("time")).filter(|v| !v.is_null())
        && v.as_i64().is_none()
    {
        return Err(bad(cmd, format!("`{}` must be an integer number of ticks", key("time"))));
    }
    if let Some(v) = p.get(key("frame")).filter(|v| !v.is_null())
        && v.as_i64().is_none()
    {
        return Err(bad(cmd, format!("`{}` must be an integer frame number", key("frame"))));
    }
    if let Some(v) = p.get(key("seconds")).filter(|v| !v.is_null())
        && !v.as_f64().is_some_and(|n| n.is_finite())
    {
        return Err(bad(cmd, format!("`{}` must be a finite number of seconds", key("seconds"))));
    }
    if let Some(v) = p.get(key("timecode")).filter(|v| !v.is_null())
        && !v.is_string()
    {
        return Err(bad(cmd, format!("`{}` must be a timecode string", key("timecode"))));
    }
    Ok(crate::commands::time_p_at(p, prefix, rate, drop_frame, Tick::ZERO))
}

fn flatten_range_params(p: &Value, total: Tick, rate: FrameRate, drop_frame: bool, cmd: &str) -> Result<(Tick, Tick)> {
    let range_mode = match p.get("range") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => match text.trim().to_ascii_lowercase().replace(['-', '_', ' '], "").as_str() {
            "entire" | "all" | "full" => Some(false),
            "custom" => Some(true),
            other => return Err(bad(cmd, format!("range `{other}`: entire | custom"))),
        },
        Some(other) => return Err(bad(cmd, format!("`range` must be \"entire\" or \"custom\", not {other}"))),
    };
    let start = flatten_time_p(p, "start", rate, drop_frame, cmd)?;
    let end = flatten_time_p(p, "end", rate, drop_frame, cmd)?;
    let duration = flatten_time_p(p, "duration", rate, drop_frame, cmd)?;
    if end.is_some() && duration.is_some() {
        return Err(bad(cmd, "give either an end or a duration, not both"));
    }
    let custom = start.is_some() || end.is_some() || duration.is_some();
    if range_mode == Some(false) && custom {
        return Err(bad(cmd, "`range: entire` cannot be combined with start/end/duration"));
    }
    if range_mode == Some(true) && !custom {
        return Err(bad(cmd, "a custom range needs start, end or duration times"));
    }
    if !custom {
        return Ok((Tick::ZERO, total));
    }
    let start = start.unwrap_or(Tick::ZERO);
    if start < Tick::ZERO {
        return Err(bad(cmd, "range start must not be negative"));
    }
    if start >= total {
        return Err(bad(cmd, format!("range start must be before the end of the flattened media ({} s)", total.seconds())));
    }
    let duration = if let Some(end) = end {
        if end <= start {
            return Err(bad(cmd, "range end must be after start"));
        }
        end - start
    } else if let Some(duration) = duration {
        if duration <= Tick::ZERO {
            return Err(bad(cmd, "range duration must be positive"));
        }
        duration
    } else {
        total - start
    };
    let end = start.checked_add(duration).ok_or_else(|| bad(cmd, "range overflows"))?;
    if end > total {
        return Err(bad(cmd, format!("range must end within the flattened media ({} s)", total.seconds())));
    }
    Ok((start, duration))
}

struct FlattenRequest<'a> {
    p: &'a Value,
    default_alpha: bool,
    seq_width: u32,
    seq_height: u32,
    rate: FrameRate,
    drop_frame: bool,
    total: Tick,
    default_audio: bool,
    /// Active or composition audio track numbers that can be selected, 1-based.
    audio_tracks: &'a [u32],
    cmd: &'a str,
}

fn flatten_render_params(request: FlattenRequest<'_>) -> Result<FlattenRender> {
    let FlattenRequest { p, default_alpha, seq_width, seq_height, rate, drop_frame, total, default_audio, audio_tracks: available_audio_tracks, cmd } = request;
    let format = match p.get("format").and_then(Value::as_str).unwrap_or("prores").trim().to_ascii_lowercase().as_str() {
        "prores" => "prores",
        "dnxhr" => "dnxhr",
        "h264" => "h264",
        other => return Err(bad(cmd, format!("unknown flatten format `{other}`: use prores, dnxhr or h264"))),
    };
    let supports_alpha = format == "prores";
    let alpha = match p.get("alpha") {
        None | Some(Value::Null) => supports_alpha && default_alpha,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(bad(cmd, "`alpha` must be true or false")),
    };
    if alpha && !supports_alpha {
        return Err(bad(cmd, format!("format `{format}` does not carry alpha; use format `prores` with profile 4444/4444xq or set alpha:false")));
    }
    let profile_text = p.get("proresProfile").or_else(|| p.get("dnxProfile"));
    if let Some(value) = profile_text.filter(|v| !v.is_null())
        && !value.is_string()
    {
        return Err(bad(cmd, "`proresProfile` and `dnxProfile` must be strings"));
    }
    let profile: &'static str = match format {
        "prores" => {
            if p.get("dnxProfile").is_some_and(|v| !v.is_null()) {
                return Err(bad(cmd, "`dnxProfile` applies to DNxHR output, not ProRes"));
            }
            let text = p.get("proresProfile").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
            let picked = match text.map(str::to_ascii_lowercase).as_deref() {
                None => {
                    if alpha {
                        "4444"
                    } else {
                        "hq"
                    }
                }
                Some("proxy") => "proxy",
                Some("lt") => "lt",
                Some("standard") => "standard",
                Some("hq") => "hq",
                Some("4444") => "4444",
                Some("4444xq") => "4444xq",
                Some(other) => return Err(bad(cmd, format!("unknown ProRes profile `{other}`: use proxy, lt, standard, hq, 4444 or 4444xq"))),
            };
            if alpha && !matches!(picked, "4444" | "4444xq") {
                return Err(bad(cmd, "ProRes alpha requires `proresProfile` 4444 or 4444xq (or alpha:false)"));
            }
            picked
        }
        "dnxhr" => {
            if p.get("proresProfile").is_some_and(|v| !v.is_null()) {
                return Err(bad(cmd, "`proresProfile` applies to ProRes output, not DNxHR"));
            }
            match p.get("dnxProfile").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_ascii_lowercase).as_deref() {
                None | Some("hq") => "hq",
                Some("lb") => "lb",
                Some("sq") => "sq",
                Some("hqx") => "hqx",
                Some(other) => return Err(bad(cmd, format!("unknown DNxHR profile `{other}`: use lb, sq, hq or hqx"))),
            }
        }
        _ => {
            if p.get("proresProfile").is_some_and(|v| !v.is_null()) || p.get("dnxProfile").is_some_and(|v| !v.is_null()) {
                return Err(bad(cmd, "ProRes and DNxHR profiles apply only to format `prores` or `dnxhr`"));
            }
            ""
        }
    };
    let parse_dim = |key: &str| -> Result<Option<u32>> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .filter(|v| (1..=16384).contains(v))
                .map(|v| Some(v as u32))
                .ok_or_else(|| bad(cmd, format!("`{key}` must be a whole number of pixels between 1 and 16384"))),
        }
    };
    let (width, height) = match (parse_dim("width")?, parse_dim("height")?) {
        (None, None) => (seq_width, seq_height),
        (Some(width), Some(height)) => {
            filmcraft_project::validate_frame_size(width, height).map_err(|e| bad(cmd, format!("invalid output size {width}x{height}: {e}")))?;
            (width, height)
        }
        _ => return Err(bad(cmd, "`width` and `height` must be passed together")),
    };
    let (start, duration) = flatten_range_params(p, total, rate, drop_frame, cmd)?;
    let fps_requested = match p.get("fps").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(crate::export_tools::parse_rate(v).ok_or_else(|| bad(cmd, "`fps` must be a positive number or a \"num/den\" rate"))?),
    };
    let audio = match p.get("audio") {
        None | Some(Value::Null) => default_audio,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(bad(cmd, "`audio` must be true or false")),
    };
    let audio_tracks = match p.get("audioTracks").filter(|v| !v.is_null()) {
        None => {
            if audio {
                available_audio_tracks.to_vec()
            } else {
                Vec::new()
            }
        }
        Some(value) => {
            if !audio {
                return Err(bad(cmd, "`audioTracks` cannot be combined with `audio: false`"));
            }
            let list = value.as_array().ok_or_else(|| bad(cmd, "`audioTracks` must be an array of 1-based audio track numbers"))?;
            if list.is_empty() {
                return Err(bad(cmd, "`audioTracks` must name at least one audio track"));
            }
            let mut selected = Vec::with_capacity(list.len());
            for entry in list {
                let number = entry.as_u64().filter(|n| *n <= u32::MAX as u64 && available_audio_tracks.contains(&(*n as u32))).ok_or_else(|| {
                    bad(
                        cmd,
                        format!(
                            "`audioTracks` numbers must be available audio tracks ({})",
                            available_audio_tracks.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
                        ),
                    )
                })? as u32;
                if selected.contains(&number) {
                    return Err(bad(cmd, format!("audio track {number} is listed more than once")));
                }
                selected.push(number);
            }
            selected
        }
    };
    Ok(FlattenRender {
        format,
        profile,
        alpha,
        width,
        height,
        frame_size: (width != seq_width || height != seq_height).then_some((width, height)),
        start,
        duration,
        total_duration: total,
        fps: fps_requested.unwrap_or(rate),
        fps_requested,
        audio,
        audio_tracks,
    })
}

fn flatten_export_settings(path: &str, render: &FlattenRender) -> filmcraft_export::ExportSettings {
    let (format, multiplexer) = match render.format {
        "prores" => (filmcraft_export::Format::ProRes, filmcraft_export::Multiplexer::Mov),
        "dnxhr" => (filmcraft_export::Format::DnxHr, filmcraft_export::Multiplexer::Mov),
        _ => (filmcraft_export::Format::H264, filmcraft_export::Multiplexer::Mp4),
    };
    filmcraft_export::ExportSettings {
        format,
        path: path.to_string(),
        range: Some(filmcraft_time::TimeRange::new(render.start, render.duration)),
        include_audio: render.audio,
        multiplexer,
        prores_profile: if render.format == "prores" { render.profile.to_string() } else { String::new() },
        dnx_profile: if render.format == "dnxhr" { render.profile.to_string() } else { String::new() },
        alpha: render.format == "prores" && render.alpha,
        frame_size: render.frame_size,
        frame_rate: render.fps_requested,
        ..Default::default()
    }
}

/// What a flatten job will turn into media once its render succeeds.
#[derive(Clone)]
pub(crate) enum FlattenTarget {
    Composition {
        item: ItemId,
        name: String,
        source_width: u32,
        source_height: u32,
        render: FlattenRender,
        linked: bool,
    },
    Clip {
        seq: ItemId,
        clip: ClipId,
        source_item: ItemId,
        name: String,
        label: Label,
        blend: Option<u32>,
        dropped: usize,
        media_name: String,
        bin: Option<BinId>,
        render: FlattenRender,
    },
}

impl FlattenTarget {
    fn started_json(&self, job: u64, path: &str) -> Value {
        match self {
            FlattenTarget::Composition { item, name, render, .. } => json!({
                "job": job, "item": item.0, "name": name, "path": path, "format": render.format,
                "profile": render.profile, "alpha": render.alpha, "width": render.width, "height": render.height,
                "duration": render.duration.0, "seconds": render.duration.seconds(),
                "sourceDuration": render.total_duration.0, "sourceSeconds": render.total_duration.seconds(),
                "rangeStart": render.start.0, "rangeStartSeconds": render.start.seconds(),
                "fps": frame_rate_value(render.fps), "audio": render.audio, "audioTracks": render.audio_tracks,
                "poll": "jobs.list", "cancel": "jobs.cancel",
            }),
            FlattenTarget::Clip { clip, source_item, name, render, .. } => json!({
                "job": job, "clip": clip.0, "sourceItem": source_item.0, "name": name, "path": path,
                "format": render.format, "profile": render.profile, "alpha": render.alpha,
                "width": render.width, "height": render.height,
                "duration": render.duration.0, "seconds": render.duration.seconds(),
                "sourceDuration": render.total_duration.0, "sourceSeconds": render.total_duration.seconds(),
                "rangeStart": render.start.0, "rangeStartSeconds": render.start.seconds(),
                "fps": frame_rate_value(render.fps), "audio": render.audio, "audioTracks": render.audio_tracks,
                "poll": "jobs.list", "cancel": "jobs.cancel",
            }),
        }
    }
}

/// A flatten render running in a background job; [`poll_flatten_jobs`] applies its result as one
/// undo step once the worker finishes and the project is still the snapshot it rendered.
pub(crate) struct PendingFlatten {
    pub job: u64,
    pub epoch: u64,
    pub project: Arc<Project>,
    pub target: FlattenTarget,
    pub out_path: String,
    pub outcome: Arc<Mutex<Option<std::result::Result<filmcraft_export::Report, String>>>>,
}

fn flatten_file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().and_then(|name| name.to_str()).unwrap_or(path).to_string()
}

fn fail_flatten_job(s: &Session, job: u64, message: String) {
    let Some(job) = s.jobs.iter().find(|j| j.id == job) else { return };
    *job.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err(message.clone()));
    *job.progress.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(message.clone());
    *job.progress.status.lock().unwrap_or_else(|e| e.into_inner()) = message;
    job.progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Cancel a pending flatten render before it is applied: an export still running stops through
/// the job's cancel flag; a finished render whose result was not applied yet is discarded and its
/// file removed.
pub(crate) fn cancel_flatten_job(s: &Session, job: u64) {
    let Some(pending) = s.flatten_jobs.iter().find(|p| p.job == job) else { return };
    if let Some(entry) = s.jobs.iter().find(|j| j.id == job) {
        entry.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let out_path = pending.out_path.clone();
    let mut slot = pending.outcome.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(&*slot, Some(Ok(_))) {
        let _ = s.services.remove_file(&out_path);
        *slot = Some(Err("Stopped".into()));
    }
}

enum RangeTrim {
    Kept { changed: bool },
    Removed,
}

/// Trim an occurrence of a flattened composition to the rendered local range `[start, end)`.
/// The remaining clip shows the same frames as before, shifted to the flattened media timeline
/// (local `start` becomes 0), keeping its speed, reverse playback and frame hold semantics.
fn trim_occurrence_to_range(clip: &mut filmcraft_project::TrackItem, start: Tick, end: Tick) -> RangeTrim {
    if let Some(held) = clip.frame_hold {
        if held < start || held >= end {
            return RangeTrim::Removed;
        }
        let new_hold = held - start;
        let new_source_in = (clip.source_in - start).max(Tick::ZERO);
        let changed = clip.frame_hold != Some(new_hold) || clip.source_in != new_source_in;
        clip.frame_hold = Some(new_hold);
        clip.source_in = new_source_in;
        return RangeTrim::Kept { changed };
    }
    let speed = clip.speed.abs();
    if !speed.is_finite() || speed <= 1e-9 {
        let held = clip.source_in;
        if held < start || held >= end {
            return RangeTrim::Removed;
        }
        let new_source_in = held - start;
        let changed = clip.source_in != new_source_in;
        clip.source_in = new_source_in;
        return RangeTrim::Kept { changed };
    }
    let consumed = Tick((clip.duration.0 as f64 * speed).round() as i64);
    let source_start = clip.source_in;
    let source_end = source_start + consumed;
    let lo = source_start.max(start);
    let hi = source_end.min(end);
    if hi <= lo {
        return RangeTrim::Removed;
    }
    let span = hi.0 - lo.0;
    let new_duration = Tick(((span as f64 / speed).round() as i64).max(1));
    let offset = if clip.reverse {
        let tail = (((hi.0 - source_start.0) as f64 / speed).round() as i64).clamp(0, clip.duration.0.max(0));
        Tick(clip.duration.0 - tail)
    } else {
        Tick((((lo.0 - source_start.0) as f64 / speed).round() as i64).max(0)).min(clip.duration)
    };
    let new_duration = new_duration.min(clip.duration - offset).max(Tick(1));
    let new_start = clip.start + offset;
    let new_source_in = lo - start;
    let changed = new_start != clip.start || new_duration != clip.duration || new_source_in != clip.source_in;
    clip.start = new_start;
    clip.duration = new_duration;
    clip.source_in = new_source_in;
    RangeTrim::Kept { changed }
}

/// Trim a linked clip to the flattened clip's timeline window when the render range is custom.
/// Returns `None` when the partner lies outside the window and should be removed.
fn trim_linked_clip_to_window(clip: &mut filmcraft_project::TrackItem, window_start: Tick, window_end: Tick) -> Option<bool> {
    let old_start = clip.start;
    let old_end = clip.end();
    let new_start = old_start.max(window_start);
    let new_end = old_end.min(window_end);
    if new_end <= new_start {
        return None;
    }
    let old_duration = clip.duration;
    let new_duration = new_end - new_start;
    let removed_head = new_start - old_start;
    let old_source_in = clip.source_in;
    clip.start = new_start;
    clip.duration = new_duration;
    let speed = clip.speed.abs();
    if clip.frame_hold.is_none() && speed.is_finite() && speed > 1e-9 {
        let consumed_old = Tick((old_duration.0 as f64 * speed).round() as i64);
        let new_consumed = Tick((new_duration.0 as f64 * speed).round() as i64);
        let scaled_head = Tick((removed_head.0 as f64 * speed).round() as i64);
        let new_source_in = if clip.reverse { old_source_in + consumed_old - scaled_head - new_consumed } else { old_source_in + scaled_head };
        clip.source_in = new_source_in.max(Tick::ZERO);
    }
    Some(new_start != old_start || new_duration != old_duration || clip.source_in != old_source_in)
}

/// Apply a finished flatten render to the project and return its command result.
fn apply_flatten(s: &mut Session, target: &FlattenTarget, out_path: &str, report: &filmcraft_export::Report, job: u64) -> Result<Value> {
    s.media.allow(out_path);
    let (src, record) =
        s.media.open_file_recorded(out_path, &*s.services, crate::media_pool::Identify::Required).map_err(|e| err(format!("{out_path}: {e}")))?;
    let mut info = src.info().clone();
    if info.video.is_none() {
        return Err(err(format!("{out_path}: the flattened media has no video stream")));
    }
    let (frames, bytes) = (report.frames, report.bytes);
    match target {
        FlattenTarget::Composition { item, name, source_width, source_height, render, linked } => {
            info.duration = info.duration.max(render.duration);
            let occurrences = s
                .project
                .sequences()
                .filter_map(|sequence| sequence.as_sequence())
                .flat_map(|seq| seq.all_tracks())
                .flat_map(|track| track.items.iter())
                .filter(|clip| clip.item == *item)
                .count();
            let item = *item;
            let media = MediaClip {
                media: MediaRef::File { path: out_path.to_string() },
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: Vec::new(),
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: record.identity,
                last_read: Some(record),
            };
            let resized = (render.width, render.height) != (*source_width, *source_height);
            let full_range = render.start == Tick::ZERO && render.duration == render.total_duration;
            let (range_start, range_end) = (render.start, render.start + render.duration);
            let mut trimmed_occurrences = 0usize;
            let mut removed_occurrences = 0usize;
            s.edit("Flatten Composition", |project, state| -> Result<()> {
                let it = project.item_mut(item).ok_or_else(|| err("the composition item vanished"))?;
                it.kind = ItemKind::Media(Box::new(media));
                if resized || !full_range {
                    for owner in project.items.values_mut() {
                        let Some(seq) = owner.as_sequence_mut() else { continue };
                        for track in seq.all_tracks_mut() {
                            let mut removed_ids: Vec<ClipId> = Vec::new();
                            for clip in &mut track.items {
                                if clip.item != item {
                                    continue;
                                }
                                if resized {
                                    clip.scale_to_frame = true;
                                }
                                if !full_range {
                                    match trim_occurrence_to_range(clip, range_start, range_end) {
                                        RangeTrim::Removed => removed_ids.push(clip.id),
                                        RangeTrim::Kept { changed } => {
                                            if changed {
                                                trimmed_occurrences += 1;
                                            }
                                        }
                                    }
                                }
                            }
                            if !removed_ids.is_empty() {
                                let before = track.items.len();
                                track.items.retain(|clip| !removed_ids.contains(&clip.id));
                                removed_occurrences += before - track.items.len();
                                track
                                    .transitions
                                    .retain(|tr| !tr.from.is_some_and(|id| removed_ids.contains(&id)) && !tr.to.is_some_and(|id| removed_ids.contains(&id)));
                            }
                        }
                    }
                }
                if state.active_sequence == Some(item) {
                    let next = project.sequences().map(|sequence| sequence.id).find(|id| *id != item);
                    state.active_sequence = next;
                    if let Some(next) = next
                        && !state.open_sequences.contains(&next)
                    {
                        state.open_sequences.push(next);
                    }
                }
                state.open_sequences.retain(|id| *id != item);
                state.timeline_views.remove(&item);
                state.playheads.remove(&item);
                Ok(())
            })?;
            s.media.insert_file(item, out_path, src);
            s.note_reads(&[item]);
            Ok(json!({
                "job": job,
                "item": item.0,
                "name": name,
                "path": out_path,
                "format": render.format,
                "profile": render.profile,
                "alpha": render.alpha,
                "width": render.width,
                "height": render.height,
                "duration": render.duration.0,
                "seconds": render.duration.seconds(),
                "sourceDuration": render.total_duration.0,
                "sourceSeconds": render.total_duration.seconds(),
                "rangeStart": render.start.0,
                "rangeStartSeconds": render.start.seconds(),
                "fps": frame_rate_value(render.fps),
                "audio": render.audio,
                "audioTracks": render.audio_tracks,
                "frames": frames,
                "bytes": bytes,
                "occurrences": occurrences,
                "occurrencesTrimmed": trimmed_occurrences,
                "occurrencesRemoved": removed_occurrences,
                "unlinked": linked,
            }))
        }
        FlattenTarget::Clip { seq, clip, source_item, name, label, blend, dropped, media_name, bin, render } => {
            info.duration = info.duration.max(render.duration);
            let media = MediaClip {
                media: MediaRef::File { path: out_path.to_string() },
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: Vec::new(),
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: record.identity,
                last_read: Some(record),
            };
            let mut fresh_effects = filmcraft_project::effect::intrinsic_video();
            if let Some(choice) = *blend
                && let Some(opacity) = fresh_effects.iter_mut().find(|effect| effect.effect == "opacity")
                && let Some(param) = opacity.params.get_mut("blend")
            {
                param.value = ParamValue::Choice(choice);
            }
            let (seq, clip, bin, media_name, label) = (*seq, *clip, *bin, media_name.clone(), *label);
            let custom_range = render.start != Tick::ZERO || render.duration != render.total_duration;
            let mut linked_trimmed = 0usize;
            let mut linked_removed = 0usize;
            let media_item = s.edit("Flatten Clip Composition", |project, _| -> Result<ItemId> {
                let media_item = project.add_item(&media_name, label, ItemKind::Media(Box::new(media)), bin);
                project.compositing.remove(&clip);
                let active = project.sequence_mut(seq).ok_or(EngineError::NoSequence)?;
                let resized = (render.width, render.height) != (active.settings.width, active.settings.height);
                let (_, item) = active.find_item_mut(clip).ok_or_else(|| err("the clip vanished"))?;
                let clip_start = item.start;
                let link = item.link;
                item.start = clip_start + render.start;
                item.duration = render.duration;
                item.item = media_item;
                item.source_in = Tick::ZERO;
                item.speed = 1.0;
                item.reverse = false;
                item.frame_hold = None;
                item.time_interpolation = Default::default();
                item.maintain_pitch = false;
                item.hold_filters = false;
                item.scale_to_frame = resized;
                item.field_options = None;
                item.multicam = None;
                item.graphic = None;
                item.source_channels.clear();
                item.audio_stream = 0;
                item.effects = fresh_effects;
                if custom_range && let Some(link) = link {
                    let window_start = clip_start + render.start;
                    let window_end = window_start + render.duration;
                    for owner in project.items.values_mut() {
                        let Some(partner_seq) = owner.as_sequence_mut() else { continue };
                        for track in partner_seq.all_tracks_mut() {
                            let mut removed_ids: Vec<ClipId> = Vec::new();
                            for partner in &mut track.items {
                                if partner.id == clip || partner.link != Some(link) {
                                    continue;
                                }
                                match trim_linked_clip_to_window(partner, window_start, window_end) {
                                    None => removed_ids.push(partner.id),
                                    Some(changed) => {
                                        if changed {
                                            linked_trimmed += 1;
                                        }
                                    }
                                }
                            }
                            if !removed_ids.is_empty() {
                                let before = track.items.len();
                                track.items.retain(|partner| !removed_ids.contains(&partner.id));
                                linked_removed += before - track.items.len();
                                track.transitions.retain(|transition| {
                                    !transition.from.is_some_and(|id| removed_ids.contains(&id)) && !transition.to.is_some_and(|id| removed_ids.contains(&id))
                                });
                            }
                        }
                    }
                }
                if render.audio
                    && let Some(link) = link
                {
                    let flattened_start = clip_start + render.start;
                    let partner_seq = project.sequence_mut(seq).ok_or(EngineError::NoSequence)?;
                    let mut target_id: Option<ClipId> = None;
                    let mut remove_ids: Vec<ClipId> = Vec::new();
                    for (index, track) in partner_seq.audio_tracks.iter().enumerate() {
                        let selected = render.audio_tracks.contains(&(index as u32 + 1));
                        for partner in &track.items {
                            if partner.id == clip || partner.link != Some(link) || !selected {
                                continue;
                            }
                            if target_id.is_none() {
                                target_id = Some(partner.id);
                            } else {
                                remove_ids.push(partner.id);
                            }
                        }
                    }
                    if let Some(target_id) = target_id
                        && let Some((_, target)) = partner_seq.find_item_mut(target_id)
                    {
                        target.item = media_item;
                        target.start = flattened_start;
                        target.duration = render.duration;
                        target.source_in = Tick::ZERO;
                        target.speed = 1.0;
                        target.reverse = false;
                        target.frame_hold = None;
                        target.time_interpolation = Default::default();
                        target.maintain_pitch = false;
                        target.hold_filters = false;
                        target.field_options = None;
                        target.multicam = None;
                        target.graphic = None;
                        target.source_channels.clear();
                        target.audio_stream = 0;
                        target.effects = filmcraft_project::effect::intrinsic_audio();
                        target.essential = None;
                    }
                    if !remove_ids.is_empty() {
                        for track in &mut partner_seq.audio_tracks {
                            let before = track.items.len();
                            track.items.retain(|partner| !remove_ids.contains(&partner.id));
                            linked_removed += before - track.items.len();
                            track.transitions.retain(|transition| {
                                !transition.from.is_some_and(|id| remove_ids.contains(&id)) && !transition.to.is_some_and(|id| remove_ids.contains(&id))
                            });
                        }
                    }
                }
                Ok(media_item)
            })?;
            s.media.insert_file(media_item, out_path, src);
            s.note_reads(&[media_item]);
            Ok(json!({
                "job": job,
                "clip": clip.0,
                "media": media_item.0,
                "sourceItem": source_item.0,
                "name": name,
                "path": out_path,
                "format": render.format,
                "profile": render.profile,
                "alpha": render.alpha,
                "width": render.width,
                "height": render.height,
                "duration": render.duration.0,
                "seconds": render.duration.seconds(),
                "sourceDuration": render.total_duration.0,
                "sourceSeconds": render.total_duration.seconds(),
                "rangeStart": render.start.0,
                "rangeStartSeconds": render.start.seconds(),
                "fps": frame_rate_value(render.fps),
                "audio": render.audio,
                "audioTracks": render.audio_tracks,
                "frames": frames,
                "bytes": bytes,
                "droppedEffects": dropped,
                "linkedTrimmed": linked_trimmed,
                "linkedRemoved": linked_removed,
            }))
        }
    }
}

/// Settle finished flatten jobs: apply successful renders as one undo step when the project is
/// still the snapshot they rendered, discard results of a changed or cancelled job and remove
/// partial files. Runs before commands and from the UI frame loop.
pub(crate) fn poll_flatten_jobs(s: &mut Session) {
    let mut i = 0;
    while i < s.flatten_jobs.len() {
        let job_id = s.flatten_jobs[i].job;
        let outcome = s.flatten_jobs[i].outcome.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(result) = outcome {
            let out_path = s.flatten_jobs[i].out_path.clone();
            let target = s.flatten_jobs[i].target.clone();
            let project = s.flatten_jobs[i].project.clone();
            let epoch = s.flatten_jobs[i].epoch;
            match result {
                Ok(report) => {
                    if epoch != s.document_epoch || !Arc::ptr_eq(&s.project, &project) {
                        let _ = s.services.remove_file(&out_path);
                        fail_flatten_job(s, job_id, "the project changed while flattening ran; nothing was applied".into());
                    } else {
                        match apply_flatten(s, &target, &out_path, &report, job_id) {
                            Ok(value) => {
                                if let Some(job) = s.jobs.iter().find(|j| j.id == job_id) {
                                    *job.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(report));
                                    *job.progress.status.lock().unwrap_or_else(|e| e.into_inner()) = format!("Flattened to {}", flatten_file_name(&out_path));
                                    job.progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                                s.flatten_results.insert(job_id, value);
                            }
                            Err(e) => {
                                let _ = s.services.remove_file(&out_path);
                                fail_flatten_job(s, job_id, e.to_string());
                            }
                        }
                    }
                    s.flatten_jobs.remove(i);
                    continue;
                }
                Err(e) => {
                    let _ = s.services.remove_file(&out_path);
                    let stopped = s.jobs.iter().find(|j| j.id == job_id).is_some_and(|j| j.progress.cancel.load(std::sync::atomic::Ordering::Relaxed));
                    fail_flatten_job(s, job_id, if stopped { "Stopped".into() } else { e });
                    s.flatten_jobs.remove(i);
                    continue;
                }
            }
        }
        // No outcome yet: if the job vanished or guard_job published a panic failure, drop its
        // pending entry and partial file.
        let job_state = s.jobs.iter().find(|j| j.id == job_id).map(|j| j.result.lock().unwrap_or_else(|e| e.into_inner()).is_some());
        if job_state != Some(false) {
            let out_path = s.flatten_jobs[i].out_path.clone();
            let _ = s.services.remove_file(&out_path);
            if let Some(job) = s.jobs.iter().find(|j| j.id == job_id) {
                job.progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            s.flatten_jobs.remove(i);
            continue;
        }
        i += 1;
    }
}

enum FlattenLaunch {
    Done(Value),
    Started(u64),
}

fn launch_flatten(
    s: &mut Session,
    wait: bool,
    render_project: Arc<Project>,
    seq: ItemId,
    mut settings: filmcraft_export::ExportSettings,
    mut pending: PendingFlatten,
    label: String,
) -> Result<FlattenLaunch> {
    let id = s.next_job_id();
    pending.job = id;
    let out_path = pending.out_path.clone();
    let outcome = pending.outcome.clone();
    let job = crate::Job::new(id, label, crate::JobKind::Other);
    let progress = job.progress.clone();
    let result_slot = job.result.clone();
    if s.services.export_in_memory() {
        let services = s.services.clone();
        settings.sink = Some(filmcraft_export::OutputSink(Arc::new(move |path: &str, data: Vec<u8>| services.write_file(path, &data))));
    }
    let provider = s.media.full_res_provider(render_project.clone(), s.services.clone());
    s.jobs.push(job);
    s.flatten_jobs.push(pending);
    let guard_progress = progress.clone();
    let run = move || {
        let exported =
            filmcraft_export::on_own_threads(settings.max_threads, || filmcraft_export::export(&render_project, seq, &settings, &provider, &progress))
                .map_err(|e| e.to_string());
        let mut slot = outcome.lock().unwrap_or_else(|e| e.into_inner());
        let cancelled = progress.cancel.load(std::sync::atomic::Ordering::Relaxed);
        let result = if cancelled { Err("Stopped".to_string()) } else { exported };
        if let Err(e) = &result {
            let stopped = cancelled || progress.cancel.load(std::sync::atomic::Ordering::Relaxed);
            let text = if stopped { "Stopped".to_string() } else { e.clone() };
            *progress.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(text.clone());
            *progress.status.lock().unwrap_or_else(|x| x.into_inner()) = text;
            progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        *slot = Some(result);
    };
    let run = crate::export_tools::guard_job(guard_progress, result_slot, run);
    if wait || cfg!(target_arch = "wasm32") {
        run();
        poll_flatten_jobs(s);
        if let Some(value) = s.flatten_results.get(&id).cloned() {
            return Ok(FlattenLaunch::Done(value));
        }
        let error = s.jobs.iter().find(|j| j.id == id).and_then(|j| j.result.lock().unwrap_or_else(|e| e.into_inner()).clone());
        return Err(match error {
            Some(Err(e)) => EngineError::Other(e),
            _ => err("flatten produced no result"),
        });
    }
    if let Err(e) = crate::export_tools::spawn_job(s, id, "filmcraft-flatten", run) {
        s.jobs.retain(|j| j.id != id);
        s.flatten_jobs.retain(|pending| pending.job != id);
        let _ = s.services.remove_file(&out_path);
        return Err(e);
    }
    Ok(FlattenLaunch::Started(id))
}

/// `composition.flatten`: render a standalone composition (background, own tracks, layers and
/// audio) to a ProRes QuickTime file and turn the composition item into a file media item in place.
/// Asynchronous by default (returns a job and applies the media when it finishes); `wait: true`
/// renders and applies now. One undo step; the rendered file is left on disk.
fn composition_flatten_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.flatten";
    let item = p
        .get("item")
        .or_else(|| p.get("composition"))
        .and_then(Value::as_u64)
        .map(ItemId)
        .or_else(|| s.state.active_sequence.filter(|id| s.project.sequence(*id).and_then(|q| q.composition.as_ref()).is_some()))
        .ok_or_else(|| bad(CMD, "need `item` (a composition project item)"))?;
    let (name, duration, width, height, rate, drop_frame, background, linked, audio_track_count) = {
        let seq = s.project.sequence(item).ok_or_else(|| bad(CMD, format!("item {} is not a composition", item.0)))?;
        let comp = seq.composition.as_ref().ok_or_else(|| bad(CMD, format!("item {} is not a composition", item.0)))?;
        ensure_linked_unchanged(&*s.services, comp)?;
        let name = s.project.item(item).map(|it| it.name.clone()).unwrap_or_else(|| "Composition".into());
        let duration = seq.duration().max(seq.settings.frame_rate.frame_duration());
        if duration <= Tick::ZERO {
            return Err(bad(CMD, "the composition is empty"));
        }
        (
            name,
            duration,
            seq.settings.width,
            seq.settings.height,
            seq.settings.frame_rate,
            seq.settings.drop_frame,
            comp.background,
            comp.linked.is_some(),
            seq.audio_tracks.len(),
        )
    };
    let available_audio_tracks: Vec<u32> = (1..=audio_track_count as u32).collect();
    let render = flatten_render_params(FlattenRequest {
        p,
        default_alpha: background[3] < 255,
        seq_width: width,
        seq_height: height,
        rate,
        drop_frame,
        total: duration,
        default_audio: true,
        audio_tracks: &available_audio_tracks,
        cmd: CMD,
    })?;
    let extension = if render.format == "h264" { "mp4" } else { "mov" };
    let out_path = match p.get("path").and_then(Value::as_str).map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => path.to_string(),
        None => default_flatten_path(s, &name, extension),
    };
    if let Some(dir) = std::path::Path::new(&out_path).parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| err(format!("{}: {e}", dir.display())))?;
    }
    let target = FlattenTarget::Composition { item, name: name.clone(), source_width: width, source_height: height, render: render.clone(), linked };
    let pending = PendingFlatten {
        job: 0,
        epoch: s.document_epoch,
        project: s.project.clone(),
        target: target.clone(),
        out_path: out_path.clone(),
        outcome: Arc::new(Mutex::new(None)),
    };
    let settings = flatten_export_settings(&out_path, &render);
    settings.validate().map_err(|e| bad(CMD, e.to_string()))?;
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let mut render_project = s.project.as_ref().clone();
    if render.audio
        && let Some(seq) = render_project.sequence_mut(item)
    {
        for (index, track) in seq.audio_tracks.iter_mut().enumerate() {
            let selected = render.audio_tracks.contains(&(index as u32 + 1));
            track.muted = !selected;
            track.solo = false;
        }
    }
    let render_project = Arc::new(render_project);
    match launch_flatten(s, wait, render_project, item, settings, pending, format!("Flattening composition {name}"))? {
        FlattenLaunch::Done(value) => Ok(value),
        FlattenLaunch::Started(job) => Ok(target.started_json(job, &out_path)),
    }
}

/// `compositing.flatten`: render a clip through its layer-compositing document to a transparent
/// ProRes 4444 QuickTime file (sequence size and rate, over the clip's timeline duration) and
/// replace the clip's source with a new file media item in place. Asynchronous by default;
/// `wait: true` renders and applies now. One undo step; the rendered file stays on disk.
fn compositing_flatten_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "compositing.flatten";
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let named = p.get("clip").and_then(Value::as_u64).map(ClipId);
    let clip = named
        .or_else(|| s.state.selection.iter().copied().find(|c| s.project.sequence(seq_id).is_some_and(|q| q.find_item(*c).is_some())))
        .ok_or_else(|| bad(CMD, "select a clip or pass `clip`"))?;
    if !s.project.compositing.contains_key(&clip) {
        return Err(bad(CMD, format!("clip {} has no compositing document", clip.0)));
    }
    let (name, duration, settings, source_item, label, blend, temp_clip, dropped, clip_start, linked_audio_tracks) = {
        let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
        let (_, item) = seq.find_item(clip).ok_or_else(|| bad(CMD, format!("clip {} is not in the active sequence", clip.0)))?;
        let duration = item.duration.max(seq.settings.frame_rate.frame_duration());
        let opacity = item.effect("opacity");
        let blend = opacity.filter(|effect| effect.enabled).and_then(|effect| effect.param("blend")).and_then(|param| match &param.value {
            ParamValue::Choice(choice) => Some(*choice),
            _ => None,
        });
        let dropped = item.effects.iter().filter(|effect| effect.effect != "opacity").count();
        let mut temp = item.clone();
        temp.start = Tick::ZERO;
        temp.link = None;
        temp.group = None;
        if let Some(effect) = temp.effects.iter_mut().find(|effect| effect.effect == "opacity")
            && let Some(param) = effect.params.get_mut("blend")
        {
            // Render over a transparent canvas with normal blending; the clip keeps its blend mode.
            param.value = ParamValue::Choice(0);
        }
        let mut linked_tracks: Vec<(u32, filmcraft_project::Track)> = Vec::new();
        if let Some(link) = item.link {
            for (index, track) in seq.audio_tracks.iter().enumerate() {
                let mut copy = track.clone();
                copy.items.retain(|partner| partner.link == Some(link));
                if copy.items.is_empty() {
                    continue;
                }
                let ids: std::collections::BTreeSet<ClipId> = copy.items.iter().map(|partner| partner.id).collect();
                copy.transitions.retain(|transition| transition.from.is_none_or(|id| ids.contains(&id)) && transition.to.is_none_or(|id| ids.contains(&id)));
                linked_tracks.push((index as u32 + 1, copy));
            }
        }
        (item.name.clone(), duration, seq.settings.clone(), item.item, item.label, blend, temp, dropped, item.start, linked_tracks)
    };
    let available_audio_tracks: Vec<u32> = linked_audio_tracks.iter().map(|(number, _)| *number).collect();
    let explicit_audio_request = p.get("audio").and_then(Value::as_bool) == Some(true) || p.get("audioTracks").is_some_and(|v| !v.is_null());
    if available_audio_tracks.is_empty() && explicit_audio_request {
        return Err(bad(CMD, "the clip has no linked audio clips to bake; link an audio clip or pass audio:false"));
    }
    let default_audio = !available_audio_tracks.is_empty();
    let render = flatten_render_params(FlattenRequest {
        p,
        default_alpha: true,
        seq_width: settings.width,
        seq_height: settings.height,
        rate: settings.frame_rate,
        drop_frame: settings.drop_frame,
        total: duration,
        default_audio,
        audio_tracks: &available_audio_tracks,
        cmd: CMD,
    })?;
    let extension = if render.format == "h264" { "mp4" } else { "mov" };
    let out_path = match p.get("path").and_then(Value::as_str).map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => path.to_string(),
        None => default_flatten_path(s, &name, extension),
    };
    if let Some(dir) = std::path::Path::new(&out_path).parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| err(format!("{}: {e}", dir.display())))?;
    }
    let mut temp_project = s.project.as_ref().clone();
    let audio_track_count = if render.audio { linked_audio_tracks.len() } else { 0 };
    let temp_seq = temp_project.new_sequence("Flatten Clip", settings, 1, audio_track_count, None);
    {
        let seq = temp_project.sequence_mut(temp_seq).ok_or_else(|| err("could not make a temporary flatten sequence"))?;
        let video = seq.video_tracks.first_mut().ok_or_else(|| err("could not make a temporary flatten sequence"))?;
        video.items.push(temp_clip);
        if render.audio {
            for (slot, (active_number, source)) in linked_audio_tracks.iter().enumerate() {
                let target = seq.audio_tracks.get_mut(slot).ok_or_else(|| err("could not make a temporary flatten audio track"))?;
                target.name = source.name.clone();
                target.channels = source.channels;
                target.volume_db = source.volume_db;
                target.pan = source.pan;
                target.effects = source.effects.clone();
                target.enabled = source.enabled;
                target.muted = !render.audio_tracks.contains(active_number);
                target.solo = false;
                target.items = source
                    .items
                    .iter()
                    .map(|partner| {
                        let mut partner = partner.clone();
                        partner.start -= clip_start;
                        partner
                    })
                    .collect();
                target.transitions = source
                    .transitions
                    .iter()
                    .map(|transition| {
                        let mut transition = transition.clone();
                        transition.start -= clip_start;
                        transition
                    })
                    .collect();
            }
        }
    }
    let temp_project = Arc::new(temp_project);
    let media_name = format!("{name} Flattened");
    let bin = s.project.root.parent_of(source_item);
    let target = FlattenTarget::Clip { seq: seq_id, clip, source_item, name: name.clone(), label, blend, dropped, media_name, bin, render: render.clone() };
    let pending = PendingFlatten {
        job: 0,
        epoch: s.document_epoch,
        project: s.project.clone(),
        target: target.clone(),
        out_path: out_path.clone(),
        outcome: Arc::new(Mutex::new(None)),
    };
    let export = flatten_export_settings(&out_path, &render);
    export.validate().map_err(|e| bad(CMD, e.to_string()))?;
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    match launch_flatten(s, wait, temp_project, temp_seq, export, pending, format!("Flattening clip {name}"))? {
        FlattenLaunch::Done(value) => Ok(value),
        FlattenLaunch::Started(job) => Ok(target.started_json(job, &out_path)),
    }
}

/// What a compositing mask tracking job belongs to: a clip's compositing document or a
/// standalone composition's document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskTrackTarget {
    Clip(ClipId),
    Composition(ItemId),
}

/// A running roto mask tracking job on a compositing document. Tracked paths are written as mask
/// path keyframes as they arrive (one merged undo step), see [`poll_mask_track_jobs`].
pub struct PendingMaskTrack {
    pub job: u64,
    pub epoch: u64,
    pub target: MaskTrackTarget,
    pub layer: u64,
    pub mask_uid: u64,
    pub keys: Arc<Mutex<Vec<(Tick, Value)>>>,
    pub applied: usize,
}

fn mask_path_to_project(value: &Value) -> std::result::Result<filmcraft_project::MaskPath, String> {
    let vertices = value.get("vertices").and_then(Value::as_array).ok_or_else(|| "the mask path has no `vertices`".to_string())?;
    let closed = value.get("closed").and_then(Value::as_bool).unwrap_or(true);
    let pair = |list: Option<&Value>, index: usize| -> Vec2 {
        list.and_then(Value::as_array)
            .and_then(|array| array.get(index))
            .and_then(Value::as_array)
            .and_then(|p| Some(Vec2::new(p.first()?.as_f64()?, p.get(1)?.as_f64()?)))
            .unwrap_or(Vec2::ZERO)
    };
    let ins = value.get("inTangents");
    let outs = value.get("outTangents");
    let mut out = Vec::with_capacity(vertices.len());
    for (index, vertex) in vertices.iter().enumerate() {
        let point = vertex
            .as_array()
            .and_then(|p| Some(Vec2::new(p.first()?.as_f64()?, p.get(1)?.as_f64()?)))
            .ok_or_else(|| format!("mask path vertex {index} is not an [x, y] pair"))?;
        out.push(filmcraft_project::MaskVertex { p: point, t_in: pair(ins, index), t_out: pair(outs, index) });
    }
    Ok(filmcraft_project::MaskPath { vertices: out, closed })
}

fn mask_path_to_doc(original: &Value, path: &filmcraft_project::MaskPath) -> Value {
    let mut out = original.clone();
    out["closed"] = json!(path.closed);
    out["vertices"] = json!(path.vertices.iter().map(|v| [v.p.x, v.p.y]).collect::<Vec<_>>());
    out["inTangents"] = json!(path.vertices.iter().map(|v| [v.t_in.x, v.t_in.y]).collect::<Vec<_>>());
    out["outTangents"] = json!(path.vertices.iter().map(|v| [v.t_out.x, v.t_out.y]).collect::<Vec<_>>());
    out
}

/// Cancel and drop every pending compositing mask tracking job when the project is replaced.
pub(crate) fn discard_mask_track_jobs(s: &mut Session) {
    use std::sync::atomic::Ordering;
    for pending in std::mem::take(&mut s.compositing_mask_jobs) {
        if let Some(job) = s.jobs.iter().find(|job| job.id == pending.job) {
            job.progress.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Write newly tracked compositing mask paths as mask path keyframes, once per undo step, and
/// drop finished jobs. Called on the UI frame loop, before each command in headless sessions and
/// after a synchronous run.
pub(crate) fn poll_mask_track_jobs(s: &mut Session) {
    use std::sync::atomic::Ordering;
    let mut index = 0;
    while index < s.compositing_mask_jobs.len() {
        let job_id = s.compositing_mask_jobs[index].job;
        if s.compositing_mask_jobs[index].epoch != s.document_epoch {
            if let Some(job) = s.jobs.iter().find(|job| job.id == job_id) {
                job.progress.cancel.store(true, Ordering::Relaxed);
            }
            s.error_toast("compositing.mask.track", "the project was replaced; mask tracking stopped");
            s.compositing_mask_jobs.remove(index);
            continue;
        }
        let new: Vec<(Tick, Value)> = {
            let pending = &s.compositing_mask_jobs[index];
            let keys = pending.keys.lock().unwrap_or_else(|e| e.into_inner());
            keys.get(pending.applied..).unwrap_or(&[]).to_vec()
        };
        if !new.is_empty() {
            let new_count = new.len();
            let (target, layer, mask_uid) = {
                let pending = &s.compositing_mask_jobs[index];
                (pending.target, pending.layer, pending.mask_uid)
            };
            let key = format!("compositing-mask-track-{job_id}");
            let result = s.edit_merged("Track Compositing Mask", &key, move |project, _| -> Result<()> {
                let doc = match target {
                    MaskTrackTarget::Clip(clip) => project.compositing.get_mut(&clip).ok_or_else(|| err("the clip's compositing document is gone"))?,
                    MaskTrackTarget::Composition(item) => project
                        .sequence_mut(item)
                        .and_then(|seq| seq.composition.as_mut())
                        .map(|comp| &mut comp.document)
                        .ok_or_else(|| err("the composition's document is gone"))?,
                };
                for (time, path) in new {
                    filmcraft_compositing::set_mask_path_key(doc, layer, mask_uid, time, &path).map_err(err)?;
                }
                Ok(())
            });
            match result {
                Ok(()) => s.compositing_mask_jobs[index].applied += new_count,
                Err(error) => {
                    s.error_toast("compositing.mask.track", error.to_string());
                    if let Some(job) = s.jobs.iter().find(|job| job.id == job_id) {
                        job.progress.cancel.store(true, Ordering::Relaxed);
                    }
                    s.compositing_mask_jobs.remove(index);
                    continue;
                }
            }
        }
        let finished = s.jobs.iter().find(|job| job.id == job_id).is_none_or(|job| job.progress.finished.load(Ordering::Relaxed));
        let total = s.compositing_mask_jobs[index].keys.lock().unwrap_or_else(|e| e.into_inner()).len();
        if finished && s.compositing_mask_jobs[index].applied >= total {
            s.compositing_mask_jobs.remove(index);
            continue;
        }
        index += 1;
    }
}

/// `compositing.mask.track`: track a layer mask's contour over a clip's source footage or a
/// standalone composition's rendered frames across a local timeline range and write the solved
/// mask paths as path keyframes.
fn compositing_mask_track_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "compositing.mask.track";
    let target = target(s, p)?;
    let track_target = match target {
        CompTarget::Clip { clip, .. } => MaskTrackTarget::Clip(clip),
        CompTarget::Sequence(item) => MaskTrackTarget::Composition(item),
    };
    let layer = layer_id(p)?;
    let mask_uid = if let Some(uid) = p.get("uid").or_else(|| p.get("maskUid")).and_then(Value::as_u64) {
        uid
    } else if let Some(index) = p.get("mask").and_then(Value::as_u64) {
        let doc = doc_ref(&s.project, target)?;
        filmcraft_compositing::masks(doc, layer)
            .map_err(err)?
            .get(index as usize)
            .and_then(|mask| mask["uid"].as_u64())
            .ok_or_else(|| bad(CMD, format!("no mask {index} on layer {layer}")))?
    } else {
        return Err(bad(CMD, "need `uid` (mask uid) or `mask` (mask index)"));
    };
    if s.compositing_mask_jobs.iter().any(|pending| pending.target == track_target && pending.layer == layer && pending.mask_uid == mask_uid) {
        return Err(bad(CMD, "this mask is already being tracked"));
    }
    let (clip_start, duration, rate, drop_frame, comp_size) = {
        let doc = doc_ref(&s.project, target)?;
        let comp_size = filmcraft_compositing::comp_size(doc).map_err(err)?;
        match target {
            CompTarget::Clip { seq: seq_id, clip } => {
                let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
                let (_, item) = seq.find_item(clip).ok_or_else(|| bad(CMD, format!("clip {} is not in the active sequence", clip.0)))?;
                (item.start, item.duration, seq.settings.frame_rate, seq.settings.drop_frame, comp_size)
            }
            CompTarget::Sequence(item) => {
                let seq = s.project.sequence(item).ok_or_else(|| bad(CMD, format!("item {} is not a composition", item.0)))?;
                if seq.composition.is_none() {
                    return Err(bad(CMD, format!("item {} is not a composition", item.0)));
                }
                let duration = seq.duration().max(seq.settings.frame_rate.frame_duration());
                (Tick::ZERO, duration, seq.settings.frame_rate, seq.settings.drop_frame, comp_size)
            }
        }
    };
    let frame = rate.frame_duration();
    let direction = p.get("direction").and_then(Value::as_str).unwrap_or("forward");
    let backward = match direction {
        "forward" => false,
        "backward" => true,
        other => return Err(bad(CMD, format!("direction `{other}`: forward or backward"))),
    };
    let method = match p.get("method").and_then(Value::as_str) {
        Some(name) => filmcraft_project::TrackMethod::from_name(name).ok_or_else(|| bad(CMD, format!("unknown method `{name}`")))?,
        None => filmcraft_project::TrackMethod::PositionScaleRotation,
    };
    let start_param = flatten_time_p(p, "start", rate, drop_frame, CMD)?;
    let end_param = flatten_time_p(p, "end", rate, drop_frame, CMD)?;
    let frames_limit = match p.get("frames").filter(|v| !v.is_null()) {
        None => None,
        Some(value) => {
            Some(value.as_u64().filter(|frames| *frames <= 1_000_000).ok_or_else(|| bad(CMD, "`frames` must be a non-negative whole number"))? as usize)
        }
    };
    let has_range = start_param.is_some() || end_param.is_some();
    let (start_local, forward, steps) = if has_range {
        let start = start_param.unwrap_or(Tick::ZERO).clamp(Tick::ZERO, duration);
        let end = end_param.unwrap_or(duration).clamp(Tick::ZERO, duration);
        if end <= start {
            return Err(bad(CMD, "the tracking range must end after it starts"));
        }
        let room = ((end.0 - start.0) / frame.0.max(1)).max(0) as usize;
        let steps = frames_limit.map_or(room, |limit| limit.min(room));
        if backward { (end, false, steps) } else { (start, true, steps) }
    } else {
        let playhead_local = (s.playhead().0 - clip_start.0).clamp(0, duration.0);
        let start = Tick(playhead_local);
        let span = if backward { playhead_local } else { (duration.0 - playhead_local).max(0) };
        let room = (span / frame.0.max(1)).max(0) as usize;
        let steps = frames_limit.map_or(room, |limit| limit.min(room));
        (start, !backward, steps)
    };
    if steps == 0 {
        return Err(bad(CMD, if backward { "already at the clip's first frame" } else { "already at the clip's last frame" }));
    }
    let doc_path = {
        let doc = doc_ref(&s.project, target)?;
        filmcraft_compositing::mask_path_at(doc, layer, mask_uid, start_local).map_err(err)?
    };
    let start_path = mask_path_to_project(&doc_path).map_err(err)?;
    if start_path.vertices.len() < 3 {
        return Err(bad(CMD, "roto mask tracking needs a closed path mask with at least three vertices"));
    }
    const TRACK_MAX_WIDTH: f64 = 960.0;
    let frames: Box<dyn Fn(Tick) -> Option<(filmcraft_render::track::Prepared, f64)> + Send + Sync> = match target {
        CompTarget::Clip { seq: seq_id, clip } => {
            let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
            let (_, item) = seq.find_item(clip).ok_or_else(|| bad(CMD, format!("clip {} is not in the active sequence", clip.0)))?;
            let item = item.clone();
            let src = s.source(item.item).ok_or_else(|| bad(CMD, "the clip has no media to track"))?;
            let source_size = filmcraft_render::source_size(&s.project, item.item).ok_or_else(|| bad(CMD, "the clip has no picture"))?;
            let fetch_scale = (TRACK_MAX_WIDTH / source_size.0.max(1) as f64).min(1.0) as f32;
            let clip_start_at = clip_start;
            let end_time = item.end() - Tick(1);
            Box::new(move |local: Tick| {
                let timeline = (clip_start_at + local).clamp(clip_start_at, end_time);
                let media_time = item.source_time_at(timeline);
                let decoded = src.video_frame(filmcraft_media::FrameRequest { time: media_time, scale: fetch_scale }).ok()?;
                let gray = filmcraft_render::track::Gray::from_rgba8(decoded.width as usize, decoded.height as usize, &decoded.to_rgba8());
                Some((filmcraft_render::track::Prepared::new(gray), decoded.width as f64 / f64::from(comp_size.0.max(1))))
            })
        }
        CompTarget::Sequence(item) => {
            let project = s.project.clone();
            let provider = s.media.provider(project.clone(), s.services.clone());
            let scale = (TRACK_MAX_WIDTH / comp_size.0.max(1) as f64).min(1.0) as f32;
            Box::new(move |local: Tick| {
                let opts = filmcraft_render::RenderOptions { scale, captions: false, ..Default::default() };
                let (width, height, rgba) = filmcraft_render::render_sequence_rgba8(&project, item, local, opts, &provider);
                if width == 0 || height == 0 {
                    return None;
                }
                let gray = filmcraft_render::track::Gray::from_rgba8(width, height, &rgba);
                Some((filmcraft_render::track::Prepared::new(gray), width as f64 / f64::from(comp_size.0.max(1))))
            })
        }
    };
    let job_id = s.next_job_id();
    let label = format!("Track compositing mask ({})", if backward { "backward" } else { "forward" });
    let job = crate::Job::new(job_id, label, crate::JobKind::Other);
    job.progress.total.store((steps + 1) as u64, std::sync::atomic::Ordering::Relaxed);
    let keys: Arc<Mutex<Vec<(Tick, Value)>>> = Arc::default();
    let (progress, result_slot, out) = (job.progress.clone(), job.result.clone(), keys.clone());
    let doc_template = doc_path.clone();
    let end_local = {
        let offset = Tick(frame.0.saturating_mul(steps as i64));
        if forward { start_local + offset } else { Tick((start_local.0 - offset.0).max(Tick::ZERO.0)) }
    };
    let run = move || {
        use std::sync::atomic::Ordering;
        let t0 = web_time::Instant::now();
        let local_at = |step: usize| -> Tick {
            let offset = Tick(frame.0.saturating_mul(step as i64));
            if forward { start_local + offset } else { Tick((start_local.0 - offset.0).max(Tick::ZERO.0)) }
        };
        let mut path = start_path;
        let mut err: Option<String> = None;
        let mut done = 0u64;
        out.lock().unwrap_or_else(|e| e.into_inner()).push((start_local, mask_path_to_doc(&doc_template, &path)));
        match frames(start_local) {
            None => err = Some("can't decode the track source".into()),
            Some((mut previous, mut k_prev)) => {
                for step in 1..=steps {
                    if progress.cancel.load(Ordering::Relaxed) {
                        err = Some("stopped".into());
                        break;
                    }
                    let local = local_at(step);
                    let Some((next, k)) = frames(local) else {
                        err = Some(format!("can't decode frame {step}"));
                        break;
                    };
                    let region: Vec<Vec2> = path.flatten(0.5).into_iter().map(|q| q * k_prev).collect();
                    let Some(solution) = filmcraft_render::track::track_step(&previous, &next, &region, method) else {
                        err = Some(format!("lost track after {} frame(s): not enough detail inside the mask", step - 1));
                        break;
                    };
                    let transform = Affine::scale(1.0 / k, 1.0 / k).then_apply(&solution.transform).then_apply(&Affine::scale(k_prev, k_prev));
                    path = path.transformed(&transform);
                    out.lock().unwrap_or_else(|e| e.into_inner()).push((local, mask_path_to_doc(&doc_template, &path)));
                    done += 1;
                    progress.done.store(done, Ordering::Relaxed);
                    *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = format!("Frame {step} of {steps} · {} features", solution.inliers);
                    previous = next;
                    k_prev = k;
                }
            }
        }
        let seconds = t0.elapsed().as_secs_f64();
        let report = match &err {
            Some(error) if error != "stopped" => Err(error.clone()),
            _ => Ok(filmcraft_export::Report { frames: done, seconds, render_fps: done as f64 / seconds.max(1e-6), ..Default::default() }),
        };
        *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = match &err {
            Some(error) => format!("{error} ({done} frame(s) tracked)"),
            None => format!("Tracked {done} frame(s) in {seconds:.1}s"),
        };
        progress.finished.store(true, Ordering::Relaxed);
        *result_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    s.jobs.push(job);
    let pending = PendingMaskTrack { job: job_id, epoch: s.document_epoch, target: track_target, layer, mask_uid, keys, applied: 0 };
    s.compositing_mask_jobs.push(pending);
    let wait = crate::commands::bool_p(p, "wait").unwrap_or(false);
    if wait || cfg!(target_arch = "wasm32") {
        run();
        poll_mask_track_jobs(s);
    } else {
        crate::export_tools::spawn_job(s, job_id, "filmcraft-compositing-mask-track", run)?;
    }
    let status = s.jobs.iter().find(|job| job.id == job_id).map(crate::Job::to_json).unwrap_or(Value::Null);
    Ok(json!({"job": job_id, "frames": steps, "start": start_local.0, "end": end_local.0, "status": status}))
}

fn composition_delete_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "composition.delete";
    let item = p.get("item").or_else(|| p.get("composition")).and_then(Value::as_u64).map(ItemId).ok_or_else(|| bad(CMD, "need `item`"))?;
    if s.project.sequence(item).and_then(|q| q.composition.as_ref()).is_none() {
        return Err(bad(CMD, format!("item {} is not a composition", item.0)));
    }
    s.state.project_selection = vec![item];
    let mut out = s.execute("project.delete", json!({"items": [item.0]}))?;
    if s.state.active_sequence == Some(item) {
        s.state.active_sequence = s.project.sequences().next().map(|i| i.id);
        if let Some(next) = s.state.active_sequence
            && !s.state.open_sequences.contains(&next)
        {
            s.state.open_sequences.push(next);
        }
    }
    out["item"] = json!(item.0);
    out["deleted"] = json!(true);
    Ok(out)
}

/// Render a standalone composition's preview at composition-local time, sRGB RGBA8 over black.
pub fn preview_composition_rgba8(s: &Session, item: ItemId, local_time: Tick, max_width: u32, max_height: u32) -> Result<(u32, u32, Vec<u8>)> {
    preview_composition_rgba8_view(s, item, local_time, max_width, max_height, None)
}

/// [`preview_composition_rgba8`] with a viewer 3D view or camera layer override.
pub fn preview_composition_rgba8_view(
    s: &Session,
    item: ItemId,
    local_time: Tick,
    max_width: u32,
    max_height: u32,
    view: Option<ViewOverride>,
) -> Result<(u32, u32, Vec<u8>)> {
    if view.is_none()
        && let Some(hit) = crate::link::cached_linked_preview(s, item, local_time, max_width, max_height)
    {
        return Ok(hit);
    }
    render_composition_preview(s, item, local_time, max_width, max_height, view)
}

/// Local CPU render of a composition preview, bypassing the linked render cache.
pub(crate) fn render_composition_preview(
    s: &Session,
    item: ItemId,
    local_time: Tick,
    max_width: u32,
    max_height: u32,
    view: Option<ViewOverride>,
) -> Result<(u32, u32, Vec<u8>)> {
    let seq = s.project.sequence(item).ok_or_else(|| err(format!("composition {} was not found", item.0)))?;
    if seq.composition.is_none() {
        return Err(err(format!("item {} is not a composition", item.0)));
    }
    let (sw, sh) = (seq.settings.width as f32, seq.settings.height as f32);
    let scale = (max_width as f32 / sw).min(max_height as f32 / sh).clamp(0.02, 2.0);
    let opts = filmcraft_render::RenderOptions { scale, captions: false, composition_view: view, ..Default::default() };
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let (w, h, rgba) = filmcraft_render::render_sequence_rgba8(&s.project, item, local_time, opts, &provider);
    Ok((w as u32, h as u32, rgba))
}

/// Render a compositing preview for the panel: the clip's own picture under its layer document,
/// at most `max_width` × `max_height` pixels, sRGB RGBA8 over black. `local_time` is clip-local.
pub fn preview_rgba8(s: &Session, clip: ClipId, local_time: Tick, max_width: u32, max_height: u32) -> Result<(u32, u32, Vec<u8>)> {
    preview_rgba8_view(s, clip, local_time, max_width, max_height, None)
}

/// [`preview_rgba8`] with a viewer 3D view or camera layer override.
pub fn preview_rgba8_view(
    s: &Session,
    clip: ClipId,
    local_time: Tick,
    max_width: u32,
    max_height: u32,
    view: Option<ViewOverride>,
) -> Result<(u32, u32, Vec<u8>)> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let (_, item) = seq.find_item(clip).ok_or_else(|| err(format!("clip {} is not in the active sequence", clip.0)))?;
    let doc = doc_ref(&s.project, CompTarget::Clip { seq: seq_id, clip })?;
    let (sw, sh) = (seq.settings.width as f32, seq.settings.height as f32);
    let scale = (max_width as f32 / sw).min(max_height as f32 / sh).clamp(0.02, 2.0);
    let out_w = ((sw * scale).round() as u32).max(2) & !1;
    let out_h = ((sh * scale).round() as u32).max(2) & !1;
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let opts = filmcraft_render::RenderOptions { scale, ..Default::default() };
    let base = filmcraft_render::render_clip_base(&s.project, seq_id, clip, item.start + local_time, opts, &provider)
        .ok_or_else(|| err("the clip's picture could not be decoded for the compositing preview"))?;
    filmcraft_render::render_compositing_rgba8(
        filmcraft_render::CompositingHost { project: &s.project, sources: &provider, depth: 0 },
        doc,
        local_time,
        (out_w, out_h),
        Some(filmcraft_compositing::BaseFrame { width: base.w as u32, height: base.h as u32, pixels: &base.px }),
        view,
    )
    .map_err(err)
}

pub use filmcraft_compositing::{
    ViewOverride, ViewPreset, comp_settings as document_settings, comp_size, effects_catalog, exposed_controls as document_exposed_controls, layer_box,
    layers as document_layers, masks as document_masks, properties as document_properties, trackers as document_trackers,
};

/// The clip's compositing document, for direct UI previews.
pub fn document_for(project: &Project, clip: ClipId) -> Option<&Value> {
    project.compositing.get(&clip)
}

/// A composition sequence's document, for direct UI previews.
pub fn composition_document_for(project: &Project, item: ItemId) -> Option<&Value> {
    project.sequence(item).and_then(|q| q.composition.as_ref()).map(|c| &c.document)
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "composition.create",
            "Create Composition",
            r#"{"name":str?,"width":n?,"height":n?,"durationSeconds":f?,"fps":n?,"background":str|[r,g,b,a]?,"audio":bool?,"bin":binId?}"#,
            always,
            composition_create_cmd,
            true,
        ),
        spec("composition.open", "Open Composition Timeline", r#"{"item":id}"#, always, composition_open_cmd, false),
        spec(
            "composition.set",
            "Edit Composition",
            r#"{"item":id,"name":str?,"background":str|[r,g,b,a]?,"durationSeconds":f?}"#,
            always,
            composition_set_cmd,
            true,
        ),
        spec(
            "composition.settings",
            "Composition Settings",
            r#"{"item":id?,"name":str?,"background":str|[r,g,b,a]?,"durationSeconds":f?,"fps":f?,"motionBlur":bool?,"motionBlurSamples":n?,"shutterAngle":f?,"workAreaStartSeconds":f?,"workAreaEndSeconds":f?,"resolution":str?,"verticalGuides":[f]|str?,"horizontalGuides":[f]|str?,"guides":[{"vertical":bool,"position":f,"percent":bool?}]?}"#,
            always,
            composition_settings_cmd,
            true,
        ),
        spec(
            "composition.insert",
            "Insert Composition Into Timeline",
            r#"{"item":id,"sequence":id?,"track":id|str?,"time":int?,"seconds":f?,"duration":int?,"sourceIn":int?,"insert":bool?}"#,
            always,
            composition_insert_cmd,
            true,
        ),
        spec("composition.delete", "Delete Composition", r#"{"item":id}"#, always, composition_delete_cmd, true),
        spec(
            "composition.flatten",
            "Flatten Composition to Media",
            r#"{"item":id?,"composition":id?,"path":str?,"format":"prores"|"dnxhr"|"h264"?="prores","width":n?,"height":n?,"proresProfile":"proxy"|"lt"|"standard"|"hq"|"4444"|"4444xq"?,"dnxProfile":"lb"|"sq"|"hq"|"hqx"?,"alpha":bool?,"range":"entire"|"custom"?,"startSeconds":f?,"endSeconds":f?,"durationSeconds":f?,"fps":n|str?,"audio":bool?,"audioTracks":[n]?,"wait":bool=false}"#,
            always,
            composition_flatten_cmd,
            true,
        ),
        spec_in(
            &["File"],
            "composition.openEffectCraft",
            "Open EffectCraft Project…",
            r#"{"path":str,"name":str?,"bin":binId?,"comp":id?}"#,
            always,
            composition_open_effectcraft_cmd,
            true,
        ),
        spec(
            "composition.selectLinkedComp",
            "Select Linked EffectCraft Composition",
            r#"{"item":id?,"composition":id?,"comp":id}"#,
            always,
            composition_select_linked_comp_cmd,
            true,
        ),
        spec("composition.reloadLinked", "Reload Linked EffectCraft Project", r#"{"item":id?,"composition":id?}"#, always, composition_reload_linked_cmd, true),
        spec("composition.unlink", "Unlink EffectCraft Project", r#"{"item":id?,"composition":id?}"#, always, composition_unlink_cmd, true),
        spec(
            "composition.resolveConflict",
            "Resolve Linked EffectCraft Conflict",
            r#"{"item":id?,"composition":id?,"action":str}"#,
            always,
            composition_resolve_conflict_cmd,
            true,
        ),
        spec("compositing.status", "Compositing Status", r#"{"clip":id?,"composition":id?,"item":id?}"#, always, status_cmd, false),
        spec("compositing.ensure", "Enable Layer Compositing", r#"{"clip":id?,"composition":id?,"item":id?}"#, always, ensure_cmd, true),
        spec("compositing.remove", "Remove Layer Compositing", r#"{"clip":id?,"composition":id?,"item":id?}"#, always, remove_cmd, true),
        spec(
            "compositing.flatten",
            "Flatten Clip Composition to Media",
            r#"{"clip":id?,"path":str?,"format":"prores"|"dnxhr"|"h264"?="prores","width":n?,"height":n?,"proresProfile":"proxy"|"lt"|"standard"|"hq"|"4444"|"4444xq"?,"dnxProfile":"lb"|"sq"|"hq"|"hqx"?,"alpha":bool?,"range":"entire"|"custom"?,"startSeconds":f?,"endSeconds":f?,"durationSeconds":f?,"fps":n|str?,"audio":bool?,"audioTracks":[n]?,"wait":bool=false}"#,
            always,
            compositing_flatten_cmd,
            true,
        ),
        spec(
            "compositing.layer.add",
            "Add Compositing Layer",
            r#"{"clip":id?,"composition":id?,"item":id?,"kind":"solid"|"adjustment"|"text"|"shape"|"camera"|"light"|"null"|"composition"|"media"|"item","name":str?,"color":str|[r,g,b,a]?,"size":f?,"text":str?,"fontSize":f?,"lightKind":"Point"|"Spot"|"Parallel"|"Ambient"|"Environment"?,"sourceItem":id?}"#,
            always,
            layer_add_cmd,
            true,
        ),
        spec("compositing.layer.remove", "Remove Compositing Layer", r#"{"clip":id?,"composition":id?,"item":id?,"layer":n}"#, always, layer_remove_cmd, true),
        spec(
            "compositing.layer.set",
            "Edit Compositing Layer",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"name":str?,"visible":bool?,"solo":bool?,"shy":bool?,"locked":bool?,"adjustment":bool?,"threeD":bool?,"lightKind":str?,"blend":str?,"parent":id|null?,"trackMatte":{"layer":id,"kind":str?}|null?,"startTime":f?,"inPoint":f?,"outPoint":f?,"stretch":f?}"#,
            always,
            layer_update_cmd,
            true,
        ),
        spec("compositing.layer.move", "Move Compositing Layer", r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"to":n}"#, always, layer_move_cmd, true),
        spec(
            "compositing.layer.duplicate",
            "Duplicate Compositing Layer",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n}"#,
            always,
            layer_duplicate_cmd,
            true,
        ),
        spec("compositing.mask.list", "Compositing Masks", r#"{"clip":id?,"composition":id?,"item":id?,"layer":n}"#, always, mask_list_cmd, false),
        spec(
            "compositing.mask.add",
            "Add Compositing Mask",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"kind":"rectangle"|"ellipse"|"path","center":[x,y]?,"size":[w,h]?,"vertices":[[x,y]]?,"points":[[x,y]]?,"closed":bool?,"inTangents":[[x,y]]?,"outTangents":[[x,y]]?,"featherPoints":[{"segment":n,"t":f,"radius":f,"tension":f?}]?,"mode":str?,"name":str?,"feather":n|[x,y]?,"expansion":n?,"opacity":n?,"inverted":bool?}"#,
            always,
            mask_add_cmd,
            true,
        ),
        spec(
            "compositing.mask.set",
            "Edit Compositing Mask",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n,"name":str?,"enabled":bool?,"mode":str?,"inverted":bool?,"vertices":[[x,y]]?,"points":[[x,y]]?,"closed":bool?,"inTangents":[[x,y]]?,"outTangents":[[x,y]]?,"featherPoints":[{"segment":n,"t":f,"radius":f,"tension":f?}]?,"feather":n|[x,y]?,"expansion":n?,"opacity":n?}"#,
            always,
            mask_set_cmd,
            true,
        ),
        spec(
            "compositing.mask.remove",
            "Remove Compositing Mask",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n}"#,
            always,
            mask_remove_cmd,
            true,
        ),
        spec(
            "compositing.mask.track",
            "Track Compositing Mask",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n?,"mask":n?,"direction":"forward"|"backward"?="forward","method":"position"|"positionRotation"|"positionScaleRotation"?,"frames":n?,"startSeconds":f?,"endSeconds":f?,"startFrame":n?,"endFrame":n?,"wait":bool=false}"#,
            always,
            compositing_mask_track_cmd,
            true,
        ),
        spec(
            "compositing.effect.add",
            "Add Compositing Effect",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"effect":str}"#,
            always,
            effect_add_cmd,
            true,
        ),
        spec(
            "compositing.effect.remove",
            "Remove Compositing Effect",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n}"#,
            always,
            effect_remove_cmd,
            true,
        ),
        spec(
            "compositing.effect.set",
            "Edit Compositing Effect",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n,"enabled":bool}"#,
            always,
            effect_set_cmd,
            true,
        ),
        spec(
            "compositing.effect.reset",
            "Reset Compositing Effect",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n}"#,
            always,
            effect_reset_cmd,
            true,
        ),
        spec(
            "compositing.effect.move",
            "Move Compositing Effect",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n,"to":n}"#,
            always,
            effect_move_cmd,
            true,
        ),
        spec("compositing.effect.catalog", "Compositing Effects Catalog", r#"{}"#, always, effect_catalog_cmd, false),
        spec("compositing.exposed.list", "Compositing Exposed Controls", r#"{"clip":id?,"composition":id?,"item":id?}"#, always, exposed_list_cmd, false),
        spec(
            "compositing.exposed.add",
            "Expose Compositing Property",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n,"name":str?,"asType":str?}"#,
            always,
            exposed_add_cmd,
            true,
        ),
        spec(
            "compositing.exposed.set",
            "Edit Exposed Control",
            r#"{"clip":id?,"composition":id?,"item":id?,"id":n,"name":str?}"#,
            always,
            exposed_set_cmd,
            true,
        ),
        spec("compositing.exposed.remove", "Remove Exposed Control", r#"{"clip":id?,"composition":id?,"item":id?,"id":n}"#, always, exposed_remove_cmd, true),
        spec(
            "compositing.tracker.list",
            "Compositing Motion Trackers",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n}"#,
            always,
            tracker_list_cmd,
            false,
        ),
        spec(
            "compositing.tracker.add",
            "Add Motion Tracker",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"kind":"Transform"|"Stabilize"|"Affine"|"Perspective"|"Raw"?,"name":str?,"rotation":bool?,"scale":bool?,"target":id?}"#,
            always,
            tracker_add_cmd,
            true,
        ),
        spec(
            "compositing.tracker.track",
            "Track Motion",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n,"frames":n?}"#,
            always,
            tracker_track_cmd,
            true,
        ),
        spec(
            "compositing.tracker.apply",
            "Apply Motion Tracker",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n,"target":id?}"#,
            always,
            tracker_apply_cmd,
            true,
        ),
        spec(
            "compositing.tracker.stabilize",
            "Add Stabilization Effect",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n}"#,
            always,
            tracker_stabilize_cmd,
            true,
        ),
        spec("compositing.properties", "Compositing Layer Properties", r#"{"clip":id?,"composition":id?,"item":id?,"layer":n}"#, always, properties_cmd, false),
        spec("compositing.expression.presets", "Compositing Expression Presets", r#"{}"#, always, expression_presets_cmd, false),
        spec(
            "compositing.expression.validate",
            "Validate Compositing Expression",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n?,"path":str?,"expression":str|null,"time":f?,"timeTicks":i?}"#,
            always,
            expression_validate_cmd,
            false,
        ),
        spec(
            "compositing.expressionPreset.add",
            "Save Compositing Expression Preset",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n?,"path":str?,"name":str,"expression":str,"colorOnly":bool?,"time":f?,"timeTicks":i?}"#,
            always,
            expression_preset_add_cmd,
            true,
        ),
        spec("compositing.expressionPreset.remove", "Remove Compositing Expression Preset", r#"{"name":str}"#, always, expression_preset_remove_cmd, true),
        spec(
            "compositing.expressionPreset.rename",
            "Rename Compositing Expression Preset",
            r#"{"name":str,"newName":str}"#,
            always,
            expression_preset_rename_cmd,
            true,
        ),
        spec("compositing.expressionPreset.move", "Move Compositing Expression Preset", r#"{"name":str,"to":n}"#, always, expression_preset_move_cmd, true),
        spec(
            "compositing.expressionPreset.export",
            "Export Compositing Expression Presets",
            r#"{"names":[str]?}"#,
            always,
            expression_preset_export_cmd,
            false,
        ),
        spec(
            "compositing.expressionPreset.import",
            "Import Compositing Expression Presets",
            r#"{"presets":[{"name":str,"expression":str,"colorOnly":bool?}],"replace":bool?}"#,
            always,
            expression_preset_import_cmd,
            true,
        ),
        spec(
            "compositing.prop.set",
            "Set Compositing Property",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"path":str?,"uid":n?,"value":any,"time":f?,"key":bool?}"#,
            always,
            prop_set_cmd,
            true,
        ),
        spec(
            "compositing.key.add",
            "Add Compositing Keyframe",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"path":str?,"uid":n?,"time":f,"value":any}"#,
            always,
            key_add_cmd,
            true,
        ),
        spec(
            "compositing.key.paste",
            "Paste Compositing Keyframes",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"keys":[{"path":str?|"uid":n?,"time":ticks,"value":any,"inInterp":"Linear"|"Hold"|"Bezier"?,"outInterp":"Linear"|"Hold"|"Bezier"?,"inEase":[{"speed":f,"influence":f}]?,"outEase":[{"speed":f,"influence":f}]?}]}"#,
            always,
            key_paste_cmd,
            true,
        ),
        spec(
            "compositing.key.remove",
            "Remove Compositing Keyframe",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"path":str?,"uid":n?,"time":f}"#,
            always,
            key_remove_cmd,
            true,
        ),
        spec(
            "compositing.key.moveMany",
            "Move Compositing Keyframes",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"moves":[{"uid":n,"fromTicks":i64,"toTicks":i64}]}"#,
            always,
            key_move_many_cmd,
            true,
        ),
        spec(
            "compositing.key.removeMany",
            "Remove Compositing Keyframes",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"keys":[{"uid":n,"timeTicks":i64}]}"#,
            always,
            key_remove_many_cmd,
            true,
        ),
        spec(
            "compositing.key.spatial",
            "Set Compositing Spatial Tangent",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n?,"path":str?,"time":f,"side":"in"|"out"|"both"?,"vector":[x,y,z?]|null?,"x":f?,"y":f?,"z":f?,"continuous":bool?,"auto":bool?}"#,
            always,
            key_spatial_cmd,
            true,
        ),
        spec(
            "compositing.timeRemap",
            "Edit Compositing Time Remap",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"enabled":bool?,"freeze":bool?,"animate":bool?,"seconds":f?,"time":f?}"#,
            always,
            time_remap_cmd,
            true,
        ),
        spec(
            "compositing.marker.add",
            "Add Compositing Marker",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n?,"time":f?,"timeTicks":i?,"durationSeconds":f?,"comment":str?,"protected":bool?}"#,
            always,
            marker_add_cmd,
            true,
        ),
        spec(
            "compositing.marker.set",
            "Edit Compositing Marker",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n?,"index":n,"time":f?,"timeTicks":i?,"durationSeconds":f?,"comment":str?,"protected":bool?}"#,
            always,
            marker_set_cmd,
            true,
        ),
        spec(
            "compositing.marker.remove",
            "Remove Compositing Marker",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n?,"index":n}"#,
            always,
            marker_remove_cmd,
            true,
        ),
        spec(
            "compositing.key.options",
            "Edit Compositing Keyframe Options",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"uid":n?,"path":str?,"time":f,"autoBezier":bool?,"continuous":bool?,"roving":bool?}"#,
            always,
            key_options_cmd,
            true,
        ),
        spec(
            "compositing.workArea",
            "Set Compositing Work Area",
            r#"{"clip":id?,"composition":id?,"item":id?,"startSeconds":f?,"endSeconds":f?}"#,
            always,
            work_area_cmd,
            true,
        ),
        spec(
            "compositing.key.interp",
            "Set Compositing Keyframe Interpolation",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"path":str?,"uid":n?,"time":f,"side":"both"|"in"|"out"?,"interpolation":"linear"|"hold"|"bezier"|"ease"}"#,
            always,
            key_interp_cmd,
            true,
        ),
        spec(
            "compositing.key.ease",
            "Edit Compositing Keyframe Easing",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"path":str?,"uid":n?,"time":f,"side":"both"|"in"|"out"?,"speed":f?,"influence":f?,"dimension":n?}"#,
            always,
            key_ease_cmd,
            true,
        ),
        spec(
            "compositing.key.move",
            "Move Compositing Keyframe",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"path":str?,"uid":n?,"from":f,"to":f}"#,
            always,
            key_move_cmd,
            true,
        ),
        spec(
            "compositing.layer.transform",
            "Transform Compositing Layer",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"x":f?,"y":f?,"scaleX":f?,"scaleY":f?,"rotation":f?,"opacity":f?,"time":f?}"#,
            always,
            layer_transform_cmd,
            true,
        ),
        spec(
            "compositing.layer.box",
            "Compositing Layer Box",
            r#"{"clip":id?,"composition":id?,"item":id?,"layer":n,"time":f?}"#,
            always,
            layer_box_cmd,
            false,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_media::{DemoScene, Generator, generators::GeneratorSource};
    use filmcraft_project::Label;
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
    use serde_json::json;

    fn session() -> (Session, ClipId) {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"width": 64, "height": 36, "fps": 24})).unwrap();
        let item = crate::demo::add_generator(
            std::sync::Arc::make_mut(&mut s.project),
            &s.media,
            GeneratorSource::new(Generator::Demo(DemoScene::Aurora), 64, 36, FrameRate::FPS_24, Tick(5 * TICKS_PER_SECOND)),
            "Source clip",
            Label::Iris,
            None,
        );
        s.execute("timeline.place", json!({"item": item.0, "track": "V1"})).unwrap();
        let seq = s.state.active_sequence.unwrap();
        let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
        s.state.selection = vec![clip];
        (s, clip)
    }

    #[test]
    fn compositing_commands_attach_edit_and_render_a_clip() {
        let (mut s, clip) = session();
        let status = s.execute("compositing.status", json!({})).unwrap();
        assert_eq!(status["attached"], json!(false));
        // Playing the plain clip and then applying an opaque red solid over it changes the picture.
        let before = s.render_program(1.0).unwrap();
        let added = s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap();
        let lid = added["id"].as_u64().unwrap();
        let status = s.execute("compositing.status", json!({})).unwrap();
        assert_eq!(status["attached"], json!(true));
        assert_eq!(status["layers"].as_array().unwrap().len(), 2, "{status}");
        assert_eq!(status["layers"][0]["kind"], json!("solid"));
        assert_eq!(status["layers"][1]["kind"], json!("source"));

        let after = s.render_program(1.0).unwrap();
        assert_ne!(before.px, after.px, "the compositing document replaces the clip picture");
        let center = (18 * after.w + 32) * 4;
        assert!(after.px[center] > 0.8 && after.px[center + 2] < 0.2, "centre is red: {:?}", &after.px[center..center + 4]);

        // Edit through the generic property command and keyframe it.
        let set = s.execute("compositing.prop.set", json!({"layer": lid, "path": "transform/opacity", "value": 50.0})).unwrap();
        assert_eq!(set, json!(50.0));
        let props = s.execute("compositing.properties", json!({"layer": lid})).unwrap();
        assert!(props["properties"].as_array().unwrap().iter().any(|p| p["path"] == "transform/opacity"));
        s.execute("compositing.key.add", json!({"layer": lid, "path": "transform/opacity", "time": 0.0, "value": 100.0})).unwrap();
        s.execute("compositing.key.add", json!({"layer": lid, "path": "transform/opacity", "time": 1.0, "value": 0.0})).unwrap();
        let keyed = s.execute("compositing.status", json!({})).unwrap();
        assert_eq!(keyed["layers"][0]["id"], json!(lid));

        // Add an effect and list it.
        let fx = s.execute("compositing.effect.add", json!({"layer": lid, "effect": "Gaussian Blur"})).unwrap();
        assert_eq!(fx["id"], json!("ec.blur.gaussian"));
        let status = s.execute("compositing.status", json!({})).unwrap();
        assert_eq!(status["layers"][0]["effects"][0]["id"], json!("ec.blur.gaussian"));
        let catalog = s.execute("compositing.effect.catalog", json!({})).unwrap();
        assert!(catalog["effects"].as_array().unwrap().iter().any(|e| e["id"] == "ec.blur.gaussian"));
        s.execute("compositing.effect.remove", json!({"layer": lid, "uid": fx["uid"]})).unwrap();
        s.execute("compositing.layer.set", json!({"layer": lid, "name": "Overlay"})).unwrap();
        let status = s.execute("compositing.status", json!({})).unwrap();
        assert_eq!(status["layers"][0]["name"], json!("Overlay"));
        // Undo restores the name, and removing the document restores the plain clip.
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.execute("compositing.status", json!({})).unwrap()["layers"][0]["name"], json!("Solid"));
        let removed = s.execute("compositing.remove", json!({})).unwrap();
        assert_eq!(removed["attached"], json!(false));
        let plain = s.render_program(1.0).unwrap();
        assert_eq!(before.px, plain.px, "removing the document gives the plain clip back");
        assert!(!s.project.compositing.contains_key(&clip));
    }

    #[test]
    fn standalone_composition_creates_renders_and_edits_layers_on_its_own() {
        let mut s = Session::default();
        let created = s
            .execute(
                "composition.create",
                json!({"name": "Intro", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24, "background": "#0000FF", "audio": true}),
            )
            .unwrap();
        let item = filmcraft_project::ItemId(created["item"].as_u64().unwrap());
        assert_eq!(s.state.active_sequence, Some(item), "the new composition opens in its own timeline");
        assert_eq!(created["width"], json!(64));
        assert_eq!(created["duration"].as_i64().map(|d| d as f64 / TICKS_PER_SECOND as f64), Some(2.0));
        let seq = s.project.sequence(item).unwrap();
        assert_eq!(seq.video_tracks.len(), 1);
        assert_eq!(seq.audio_tracks.len(), 1, "audio was requested");
        assert!(seq.composition.is_some());
        assert_eq!(seq.duration(), Tick(2 * TICKS_PER_SECOND), "an empty composition keeps its own duration");
        // The background fills the frame before any layer is added.
        let bg = s.render_program_at(1.0, Tick::from_seconds_f64(0.25)).unwrap();
        let corner = 4 * (bg.w + 2);
        assert!(bg.px[corner + 2] > 0.8 && bg.px[corner] < 0.1, "background is blue: {:?}", &bg.px[corner..corner + 4]);
        // A red half-size solid above the background edits the composition directly (no clip selected).
        let added = s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap();
        let solid = added["id"].as_u64().unwrap();
        let status = s.execute("compositing.status", json!({})).unwrap();
        assert_eq!(status["composition"], json!(item.0), "{status}");
        assert_eq!(status["layers"].as_array().map(Vec::len), Some(2), "{status}");
        let framed = s.render_program_at(1.0, Tick::from_seconds_f64(0.25)).unwrap();
        let center = (framed.h / 2 * framed.w + framed.w / 2) * 4;
        assert!(framed.px[center] > 0.8 && framed.px[center + 2] < 0.2, "centre is red: {:?}", &framed.px[center..center + 4]);
        assert!(framed.px[corner + 2] > 0.8, "corner still shows the background");
        // Keyframe the solid's opacity through the composition-targeted property commands.
        let uid = s.execute("compositing.properties", json!({"layer": solid})).unwrap()["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["path"] == "transform/opacity")
            .and_then(|p| p["uid"].as_u64())
            .expect("opacity property");
        s.execute("compositing.key.add", json!({"composition": item.0, "layer": solid, "uid": uid, "time": 0.0, "value": 100.0})).unwrap();
        s.execute("compositing.key.add", json!({"composition": item.0, "layer": solid, "uid": uid, "time": 1.0, "value": 0.0})).unwrap();
        let mid = s.render_program_at(1.0, Tick::from_seconds_f64(0.5)).unwrap();
        let mid_point = (mid.h / 2 * mid.w + mid.w / 2) * 4;
        assert!(mid.px[mid_point] > 0.05 && mid.px[mid_point + 2] > 0.05, "at 0.5 s the solid is half faded: {:?}", &mid.px[mid_point..mid_point + 4]);
        let faded = s.render_program_at(1.0, Tick::from_seconds_f64(1.0)).unwrap();
        let midpoint = (faded.h / 2 * faded.w + faded.w / 2) * 4;
        assert!(faded.px[midpoint + 2] > 0.8 && faded.px[midpoint] < 0.2, "at 1 s the solid is faded out: {:?}", &faded.px[midpoint..midpoint + 4]);
        // Preview uses the same shared render path.
        let preview = preview_composition_rgba8(&s, item, Tick::ZERO, 64, 36).unwrap();
        assert_eq!((preview.0, preview.1), (64, 36));
        // Duplicate the composition item: the copy owns its own document.
        s.state.project_selection = vec![item];
        let dup = s.execute("edit.duplicate", json!({})).unwrap();
        let copy = filmcraft_project::ItemId(dup["items"][0].as_u64().unwrap());
        s.execute("compositing.layer.remove", json!({"composition": copy.0, "layer": solid})).unwrap();
        assert_eq!(s.execute("compositing.status", json!({"composition": item.0})).unwrap()["layers"].as_array().map(Vec::len), Some(2));
        assert_eq!(s.execute("compositing.status", json!({"composition": copy.0})).unwrap()["layers"].as_array().map(Vec::len), Some(1));
        // Background and duration can be edited after creation in one undo step.
        let edited = s.execute("composition.set", json!({"item": item.0, "background": "#00FF00", "durationSeconds": 3.0})).unwrap();
        assert_eq!(edited["background"], json!([0, 255, 0, 255]), "{edited}");
        assert_eq!(edited["duration"], json!(3 * TICKS_PER_SECOND));
        assert_eq!(s.project.sequence(item).unwrap().duration(), Tick(3 * TICKS_PER_SECOND));
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.sequence(item).unwrap().duration(), Tick(2 * TICKS_PER_SECOND));
        // Removing the document turns it back into a plain sequence; undo restores it.
        s.execute("compositing.remove", json!({"composition": item.0})).unwrap();
        assert!(s.project.sequence(item).unwrap().composition.is_none());
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.sequence(item).unwrap().composition.is_some());
    }

    #[test]
    fn composition_item_inserts_into_a_sequence_reuses_one_document_and_deletes_together() {
        let mut s = Session::default();
        let comp = s
            .execute("composition.create", json!({"name": "Badge", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24, "background": "#0000FF"}))
            .unwrap();
        let comp_id = filmcraft_project::ItemId(comp["item"].as_u64().unwrap());
        let solid = s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        let uid = s.execute("compositing.properties", json!({"layer": solid})).unwrap()["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["path"] == "transform/opacity")
            .and_then(|p| p["uid"].as_u64())
            .unwrap();
        s.execute("compositing.key.add", json!({"layer": solid, "uid": uid, "time": 0.0, "value": 100.0})).unwrap();
        s.execute("compositing.key.add", json!({"layer": solid, "uid": uid, "time": 1.0, "value": 0.0})).unwrap();
        // A normal main sequence hosts two occurrences of the same composition item.
        s.execute("file.newSequence", json!({"name": "Main", "width": 64, "height": 36, "fps": 24})).unwrap();
        let main = s.state.active_sequence.unwrap();
        let first = s.execute("composition.insert", json!({"item": comp_id.0, "track": "V1", "time": 0})).unwrap();
        let clip1 = filmcraft_project::ClipId(first["clips"][0].as_u64().unwrap());
        let second = s
            .execute(
                "composition.insert",
                json!({"item": comp_id.0, "track": "V1", "time": 2 * TICKS_PER_SECOND, "sourceIn": TICKS_PER_SECOND, "duration": TICKS_PER_SECOND}),
            )
            .unwrap();
        let clip2 = filmcraft_project::ClipId(second["clips"][0].as_u64().unwrap());
        let seq = s.project.sequence(main).unwrap();
        let c1 = seq.find_item(clip1).unwrap().1;
        let c2 = seq.find_item(clip2).unwrap().1;
        assert_eq!(c1.item, comp_id);
        assert_eq!(c2.item, comp_id, "both occurrences reference the same composition item");
        assert_eq!(c1.duration, Tick(2 * TICKS_PER_SECOND));
        assert_eq!(c2.duration, Tick(TICKS_PER_SECOND), "the second occurrence is trimmed to 1 s");
        assert_eq!(c2.source_in, Tick(TICKS_PER_SECOND), "the second occurrence starts 1 s into the composition");
        // Occurrence one starts at 0 s; occurrence two starts at 2 s with sourceIn 1 s, so main 2.2 s shows the faded composition.
        s.execute("sequence.open", json!({"item": main.0})).unwrap();
        let early = s.render_program_at(1.0, Tick::from_seconds_f64(0.3)).unwrap();
        let center_early = (early.h / 2 * early.w + early.w / 2) * 4;
        assert!(
            early.px[center_early] > 0.3 && early.px[center_early] > early.px[center_early + 2] * 2.0,
            "first occurrence shows the red solid early: {:?}",
            &early.px[center_early..center_early + 4]
        );
        let late = s.render_program_at(1.0, Tick::from_seconds_f64(2.2)).unwrap();
        let center_late = (late.h / 2 * late.w + late.w / 2) * 4;
        assert!(
            late.px[center_late + 2] > 0.5 && late.px[center_late] < 0.2,
            "trimmed second occurrence shows the faded (blue) composition: {:?}",
            &late.px[center_late..center_late + 4]
        );
        // Editing the one shared document changes every occurrence; undo restores both.
        s.execute("compositing.layer.remove", json!({"composition": comp_id.0, "layer": solid})).unwrap();
        let after = s.render_program_at(1.0, Tick::from_seconds_f64(0.3)).unwrap();
        let center_after = (after.h / 2 * after.w + after.w / 2) * 4;
        assert!(after.px[center_after + 2] > 0.5 && after.px[center_after] < 0.5, "both occurrences use the edited document");
        s.execute("edit.undo", json!({})).unwrap();
        let restored = s.render_program_at(1.0, Tick::from_seconds_f64(0.3)).unwrap();
        let center_restored = (restored.h / 2 * restored.w + restored.w / 2) * 4;
        assert!(
            restored.px[center_restored] > 0.3 && restored.px[center_restored] > restored.px[center_restored + 2],
            "undo brings the layer back in every occurrence"
        );
        // Opening the composition puts its own timeline active and clears the main clip selection.
        let opened = s.execute("composition.open", json!({"item": comp_id.0})).unwrap();
        assert_eq!(opened["opened"], json!(true));
        assert_eq!(s.state.active_sequence, Some(comp_id));
        assert!(s.state.selection.is_empty());
        // Deleting the shared composition removes the project item and all occurrences together; undo restores them.
        s.execute("sequence.open", json!({"item": main.0})).unwrap();
        let deleted = s.execute("composition.delete", json!({"item": comp_id.0})).unwrap();
        assert_eq!(deleted["deleted"], json!(true), "{deleted}");
        assert!(s.project.item(comp_id).is_none());
        assert!(s.project.sequence(main).unwrap().video_tracks[0].items.is_empty(), "every occurrence is removed with the composition");
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.item(comp_id).is_some());
        assert_eq!(s.project.sequence(main).unwrap().video_tracks[0].items.len(), 2, "undo restores the composition and its occurrences");
    }

    #[test]
    fn composition_survives_save_open_and_project_import() {
        let mut s = Session::default();
        let comp = s
            .execute(
                "composition.create",
                json!({"name": "Lower Third", "width": 64, "height": 36, "durationSeconds": 1.5, "fps": 24, "background": "#112233"}),
            )
            .unwrap();
        let item = filmcraft_project::ItemId(comp["item"].as_u64().unwrap());
        s.execute("compositing.layer.add", json!({"kind": "text", "text": "Hi"})).unwrap();
        let dir = std::env::temp_dir().join(format!("filmcraft-composition-item-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("composition.fcproj");
        s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        let mut back = Session::default();
        back.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        back.execute("composition.open", json!({"item": item.0})).unwrap();
        let status = back.execute("compositing.status", json!({})).unwrap();
        assert_eq!(status["layers"].as_array().map(Vec::len), Some(2), "{status}");
        assert_eq!(back.project.sequence(item).unwrap().composition.as_ref().unwrap().background, [0x11, 0x22, 0x33, 255]);
        assert_eq!(back.project.sequence(item).unwrap().duration(), Tick::from_seconds_f64(1.5));
        // Importing the saved project as a source keeps the composition document with the copy.
        let mut other = Session::default();
        let report = other.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
        let imported = filmcraft_project::ItemId(report["sequences"][0].as_u64().expect("an imported sequence"));
        assert!(other.project.sequence(imported).and_then(|q| q.composition.as_ref()).is_some(), "the imported sequence keeps its composition");
        let opened = other.execute("composition.open", json!({"item": imported.0})).unwrap();
        assert_eq!(opened["layers"].as_array().map(Vec::len), Some(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compositing_survives_save_and_open_and_requires_a_clip() {
        let (mut s, clip) = session();
        s.execute("compositing.ensure", json!({})).unwrap();
        s.execute("compositing.layer.add", json!({"kind": "text", "text": "Hi"})).unwrap();
        let dir = std::env::temp_dir().join(format!("filmcraft-compositing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("comp.fcproj");
        s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        let mut back = Session::default();
        back.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        assert!(back.state.active_sequence.is_some(), "the saved sequence opens");
        back.state.selection = vec![clip];
        let status = back.execute("compositing.status", json!({})).unwrap();
        assert_eq!(status["attached"], json!(true), "{status}");
        assert_eq!(status["layers"].as_array().unwrap().len(), 2);
        assert_eq!(status["layers"][0]["kind"], json!("text"));
        // A clip with no document cannot be edited, only ensured.
        let (mut fresh, _) = session();
        let e = fresh.execute("compositing.layer.remove", json!({"layer": 1})).unwrap_err().to_string();
        assert!(e.contains("no compositing document") || e.contains("no compositing layer"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn compositing_scales_with_sequence_resizes_and_prunes_deleted_clips() {
        let (mut s, clip) = session();
        s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap();
        // Resize the sequence after the document exists: the preview and final render follow the
        // sequence without falling back to the plain clip.
        s.execute("sequence.settings", json!({"width": 128, "height": 72})).unwrap();
        let preview = preview_rgba8(&s, clip, Tick::ZERO, 128, 72).unwrap();
        assert_eq!((preview.0, preview.1), (128, 72));
        let c = (36 * 128 + 64) * 4;
        assert!(preview.2[c] > 180 && preview.2[c + 2] < 80, "the resized preview keeps the solid at its relative place: {:?}", &preview.2[c..c + 4]);
        // Any compositing edit synchronises the document dimensions to the sequence.
        let status = s.execute("compositing.status", json!({})).unwrap();
        let solid = status["layers"][0]["id"].as_u64().unwrap();
        s.execute("compositing.layer.set", json!({"layer": solid, "name": "Overlay"})).unwrap();
        let doc = &s.project.compositing[&clip];
        assert_eq!(crate::compositing::comp_size(doc).unwrap(), (128, 72));
        s.execute("sequence.settings", json!({"width": 64, "height": 36})).unwrap();
        let _ = s.render_program(1.0).expect("the resized sequence renders the composited clip");
        // Deleting the clip prunes its document in the same undoable edit.
        s.state.selection = vec![clip];
        s.execute("edit.clear", json!({})).unwrap();
        assert!(s.active_sequence().unwrap().find_item(clip).is_none());
        assert!(!s.project.compositing.contains_key(&clip), "deleting a clip removes its compositing document");
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.compositing.contains_key(&clip), "undo brings the document back with the clip");
    }

    #[test]
    fn copy_paste_and_duplicate_keep_compositing_under_new_ids() {
        let (mut s, clip) = session();
        s.execute("compositing.layer.add", json!({"kind": "solid"})).unwrap();
        let seq = s.state.active_sequence.unwrap();
        s.state.selection = vec![clip];
        s.execute("edit.copy", json!({})).unwrap();
        // Paste at the end of the clip so both clips exist in the timeline.
        let end = s.project.sequence(seq).unwrap().video_tracks[0].items[0].end();
        s.execute("playhead.set", json!({"time": end.0})).unwrap();
        s.execute("edit.paste", json!({})).unwrap();
        let pasted = s.state.selection[0];
        assert_ne!(pasted, clip);
        assert_eq!(s.project.compositing.get(&pasted).map(|d| crate::compositing::document_layers(d).unwrap().len()), Some(2));
        // The pasted document is its own copy.
        s.execute("compositing.layer.add", json!({"kind": "text", "text": "Copy"})).unwrap();
        assert_eq!(crate::compositing::document_layers(&s.project.compositing[&pasted]).unwrap().len(), 3);
        assert_eq!(crate::compositing::document_layers(&s.project.compositing[&clip]).unwrap().len(), 2);
        // Duplicating the sequence item copies the documents onto the copied sequence's clips.
        s.state.project_selection = vec![seq];
        let copied = s.execute("edit.duplicate", json!({})).unwrap();
        let new_seq = filmcraft_project::ItemId(copied["items"][0].as_u64().unwrap());
        let new_clips: Vec<filmcraft_project::ClipId> = s.project.sequence(new_seq).unwrap().video_tracks[0].items.iter().map(|i| i.id).collect();
        assert_eq!(new_clips.len(), 2);
        assert_eq!(s.project.compositing.get(&new_clips[0]).map(|d| crate::compositing::document_layers(d).unwrap().len()), Some(2));
        assert_eq!(s.project.compositing.get(&new_clips[1]).map(|d| crate::compositing::document_layers(d).unwrap().len()), Some(3));
    }

    #[test]
    fn splitting_and_lifting_clips_keep_their_compositing_documents() {
        let (mut s, clip) = session();
        s.execute("compositing.layer.add", json!({"kind": "solid"})).unwrap();
        let layers = |s: &Session, id: ClipId| s.project.compositing.get(&id).and_then(|d| crate::compositing::document_layers(d).ok()).map(|l| l.len());
        let clips = |s: &Session| -> Vec<ClipId> {
            let seq = s.state.active_sequence.unwrap();
            s.project.sequence(seq).unwrap().video_tracks[0].items.iter().map(|i| i.id).collect()
        };
        assert_eq!(layers(&s, clip), Some(2));

        // Add Edit splits the clip and both halves keep the layer composition.
        s.execute("sequence.addEdit", json!({"seconds": 2.0})).unwrap();
        let split = clips(&s);
        assert_eq!(split.len(), 2);
        assert_eq!(split[0], clip);
        assert_eq!(layers(&s, split[0]), Some(2), "left half keeps its document");
        assert_eq!(layers(&s, split[1]), Some(2), "right half inherits the document");
        // Undo removes the right piece and prunes its document.
        s.execute("edit.undo", json!({})).unwrap();
        assert!(!s.project.compositing.contains_key(&split[1]), "the undone right piece's document is pruned");

        // Razor does the same.
        s.execute("timeline.razor", json!({"seconds": 1.0, "track": "V1"})).unwrap();
        let split = clips(&s);
        assert_eq!(split.len(), 2);
        assert_eq!(layers(&s, split[1]), Some(2), "razor gives the right piece the document");
        s.execute("edit.undo", json!({})).unwrap();

        // Lift puts the cut on the clipboard with its document, and Paste recreates it under a new id.
        s.execute("markers.markIn", json!({"frame": 24})).unwrap();
        s.execute("markers.markOut", json!({"frame": 72})).unwrap();
        let cut = s.execute("sequence.lift", json!({})).unwrap();
        assert!(cut["copied"].as_u64().is_some_and(|n| n >= 1), "{cut}");
        assert_eq!(s.state.clipboard_compositing.len(), 1, "the lifted video clip's document is on the clipboard");
        assert!(s.state.clipboard_compositing.values().next().and_then(|d| crate::compositing::document_layers(d).ok()).is_some_and(|l| l.len() == 2));
        s.execute("playhead.set", json!({"seconds": 5.0})).unwrap();
        s.execute("edit.paste", json!({})).unwrap();
        let pasted = s.state.selection.iter().copied().find(|id| layers(&s, *id) == Some(2));
        let pasted = pasted.expect("a pasted clip carries the lifted composition");
        assert_ne!(pasted, clip, "the pasted lift has its own clip id");
    }

    #[test]
    fn importing_a_project_remaps_compositing_documents() {
        let (mut s, clip) = session();
        s.execute("compositing.layer.add", json!({"kind": "solid"})).unwrap();
        let dir = std::env::temp_dir().join(format!("filmcraft-compositing-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.fcproj");
        s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        let mut other = Session::default();
        let report = other.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
        let seq = filmcraft_project::ItemId(report["sequences"][0].as_u64().expect("an imported sequence id"));
        other.execute("sequence.open", json!({"item": seq.0})).unwrap();
        let new_clips: Vec<filmcraft_project::ClipId> = other.project.sequence(seq).unwrap().video_tracks[0].items.iter().map(|i| i.id).collect();
        assert_eq!(new_clips.len(), 1);
        assert_ne!(new_clips[0], clip, "the imported clip has a fresh id");
        let doc = other.project.compositing.get(&new_clips[0]).expect("the compositing document follows the imported clip");
        assert_eq!(crate::compositing::document_layers(doc).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn layer_switches_blending_parent_matting_duplicate_and_effect_stack_edits() {
        let (mut s, _clip) = session();
        let solid = s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0]})).unwrap()["id"].as_u64().unwrap();
        let source = s.execute("compositing.status", json!({})).unwrap()["layers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["kind"] == json!("source"))
            .and_then(|l| l["id"].as_u64())
            .unwrap();
        let edited = s
            .execute("compositing.layer.set", json!({"layer": solid, "blend": "Multiply", "solo": true, "shy": true, "locked": true, "parent": source}))
            .unwrap();
        assert_eq!(edited["stretch"], json!(100.0));
        let stretched = s.execute("compositing.layer.set", json!({"layer": solid, "stretch": 50.0})).unwrap();
        assert_eq!(stretched["stretch"], json!(50.0));
        assert!(s.execute("compositing.layer.set", json!({"layer": solid, "stretch": 0.0})).is_err());
        assert!(s.execute("compositing.layer.set", json!({"layer": solid, "stretch": -20000.0})).is_err());
        assert_eq!(edited["blend"], json!("Multiply"));
        assert_eq!(edited["solo"], json!(true));
        assert_eq!(edited["shy"], json!(true));
        assert_eq!(edited["locked"], json!(true));
        assert_eq!(edited["parent"], json!(source));
        let matted = s.execute("compositing.layer.set", json!({"layer": solid, "trackMatte": {"layer": source, "kind": "Luma Matte"}})).unwrap();
        assert_eq!(matted["matte"], json!({"layer": source, "kind": "Luma Matte"}));
        assert!(s.execute("compositing.layer.set", json!({"layer": solid, "parent": solid})).is_err(), "a layer cannot parent itself");
        let cleared = s.execute("compositing.layer.set", json!({"layer": solid, "parent": null, "trackMatte": null})).unwrap();
        assert_eq!(cleared["parent"], json!(null));
        assert_eq!(cleared["matte"], json!(null));
        let copy = s.execute("compositing.layer.duplicate", json!({"layer": solid})).unwrap();
        assert_ne!(copy["id"], json!(solid));
        assert_eq!(copy["blend"], json!("Multiply"), "the copy keeps the layer switches and look");
        assert_eq!(s.execute("compositing.status", json!({})).unwrap()["layers"].as_array().unwrap().len(), 3);
        assert!(s.execute("compositing.layer.duplicate", json!({"layer": 999_999})).is_err());

        let blur = s.execute("compositing.effect.add", json!({"layer": solid, "effect": "Gaussian Blur"})).unwrap();
        let blur_uid = blur["uid"].as_u64().unwrap();
        let invert = s.execute("compositing.effect.add", json!({"layer": solid, "effect": "Invert"})).unwrap();
        let invert_uid = invert["uid"].as_u64().unwrap();
        let props = s.execute("compositing.properties", json!({"layer": solid})).unwrap();
        let blurriness = props["properties"].as_array().unwrap().iter().find(|p| p["path"].as_str().is_some_and(|p| p.contains("ec.blur.gaussian"))).unwrap();
        assert_eq!(blurriness["effectUid"], json!(blur_uid), "effect properties name their instance");
        let blurriness_uid = blurriness["uid"].as_u64().unwrap();
        s.execute("compositing.prop.set", json!({"layer": solid, "uid": blurriness_uid, "value": 42.0})).unwrap();
        s.execute("compositing.key.add", json!({"layer": solid, "uid": blurriness_uid, "time": 0.0, "value": 42.0})).unwrap();
        let disabled = s.execute("compositing.effect.set", json!({"layer": solid, "uid": blur_uid, "enabled": false})).unwrap();
        assert_eq!(disabled["enabled"], json!(false));
        let reset = s.execute("compositing.effect.reset", json!({"layer": solid, "uid": blur_uid})).unwrap();
        assert_eq!(reset["uid"], json!(blur_uid));
        let reset_props = s.execute("compositing.properties", json!({"layer": solid})).unwrap();
        let blur_after = reset_props["properties"].as_array().unwrap().iter().find(|p| p["effectUid"] == json!(blur_uid)).unwrap();
        assert_eq!(blur_after["animated"], json!(false), "reset clears the effect's keyframes");
        assert_ne!(blur_after["value"], json!(42.0), "reset restores the default parameter value");
        let moved = s.execute("compositing.effect.move", json!({"layer": solid, "uid": invert_uid, "to": 0})).unwrap();
        assert_eq!(moved["index"], json!(1));
        let effects =
            s.execute("compositing.status", json!({})).unwrap()["layers"].as_array().unwrap().iter().find(|l| l["id"] == json!(solid)).unwrap()["effects"]
                .clone();
        assert_eq!(effects[0]["uid"], json!(invert_uid));
    }

    #[test]
    fn masks_layer_timing_and_keyframe_interpolation() {
        let (mut s, _clip) = session();
        let solid = s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        let mask = s
            .execute(
                "compositing.mask.add",
                json!({"layer": solid, "kind": "rectangle", "center": [32.0, 18.0], "size": [16.0, 10.0], "mode": "Subtract", "feather": [1.0, 2.0]}),
            )
            .unwrap();
        let mask_uid = mask["uid"].as_u64().unwrap();
        assert_eq!(mask["mode"], json!("Subtract"));
        assert_eq!(mask["vertices"].as_array().map(Vec::len), Some(4));
        assert_eq!(s.execute("compositing.mask.list", json!({"layer": solid})).unwrap()["masks"].as_array().map(Vec::len), Some(1));
        let edited = s
            .execute(
                "compositing.mask.set",
                json!({"layer": solid, "uid": mask_uid, "vertices": [[20.0, 5.0], [40.0, 5.0], [32.0, 20.0]], "mode": "Add", "expansion": 2.0, "opacity": 80.0}),
            )
            .unwrap();
        assert_eq!(edited["mode"], json!("Add"));
        assert_eq!(edited["vertices"], json!([[20.0, 5.0], [40.0, 5.0], [32.0, 20.0]]));
        assert_eq!(edited["expansion"], json!(2.0));
        assert_eq!(edited["opacity"], json!(80.0));
        let detailed = s
            .execute(
                "compositing.mask.set",
                json!({
                    "layer": solid,
                    "uid": mask_uid,
                    "inTangents": [[0.0, 0.0], [0.0, 0.0], [-4.0, 2.0]],
                    "outTangents": [[0.0, 0.0], [6.0, 4.0], [0.0, 0.0]],
                    "featherPoints": [{"segment": 1, "t": 0.5, "radius": 5.0, "tension": 0.25}],
                }),
            )
            .unwrap();
        assert_eq!(detailed["inTangents"][2], json!([-4.0, 2.0]));
        assert_eq!(detailed["outTangents"][1], json!([6.0, 4.0]));
        assert_eq!(detailed["featherPoints"].as_array().map(Vec::len), Some(1));
        assert_eq!(detailed["featherPoints"][0]["segment"], json!(1));
        assert!(
            s.execute("compositing.mask.set", json!({"layer": solid, "uid": mask_uid, "featherPoints": [{"segment": 9, "t": 0.5, "radius": 5.0}]})).is_err()
        );
        s.execute("compositing.mask.remove", json!({"layer": solid, "uid": mask_uid})).unwrap();
        assert!(s.execute("compositing.mask.list", json!({"layer": solid})).unwrap()["masks"].as_array().unwrap().is_empty());

        let timed = s.execute("compositing.layer.set", json!({"layer": solid, "startTime": 0.25, "inPoint": 0.5, "outPoint": 1.5})).unwrap();
        assert_eq!(timed["inPoint"], json!(Tick::from_seconds_f64(0.5).0));
        assert_eq!(timed["outPoint"], json!(Tick::from_seconds_f64(1.5).0));
        assert_eq!(timed["startTime"], json!(Tick::from_seconds_f64(0.25).0));
        assert!(s.execute("compositing.layer.set", json!({"layer": solid, "inPoint": 1.5, "outPoint": 0.5})).is_err(), "out before in is refused");
        let props = s.execute("compositing.properties", json!({"layer": solid})).unwrap();
        let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap();
        let uid = opacity["uid"].as_u64().unwrap();
        s.execute("compositing.key.add", json!({"layer": solid, "uid": uid, "time": 0.0, "value": 100.0})).unwrap();
        s.execute("compositing.key.add", json!({"layer": solid, "uid": uid, "time": 1.0, "value": 0.0})).unwrap();
        s.execute("compositing.key.interp", json!({"layer": solid, "uid": uid, "time": 0.0, "interpolation": "ease"})).unwrap();
        let props = s.execute("compositing.properties", json!({"layer": solid})).unwrap();
        let keys = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"].clone();
        assert_eq!(keys[0]["inInterp"], json!("Bezier"));
        assert_eq!(keys[0]["eased"], json!(true));
        s.execute("compositing.key.interp", json!({"layer": solid, "uid": uid, "time": 1.0, "interpolation": "hold"})).unwrap();
        let props = s.execute("compositing.properties", json!({"layer": solid})).unwrap();
        let keys = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"].clone();
        assert_eq!(keys[1]["outInterp"], json!("Hold"));
        let sided = s.execute("compositing.key.interp", json!({"layer": solid, "uid": uid, "time": 0.0, "interpolation": "bezier", "side": "out"})).unwrap();
        assert_eq!(sided["inInterp"], json!("Bezier"));
        let eased =
            s.execute("compositing.key.ease", json!({"layer": solid, "uid": uid, "time": 0.0, "side": "out", "speed": 25.0, "influence": 0.6})).unwrap();
        assert_eq!(eased["outEase"][0]["speed"], json!(25.0));
        assert_eq!(eased["outEase"][0]["influence"], json!(0.6));
        let props = s.execute("compositing.properties", json!({"layer": solid})).unwrap();
        let keys = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"].clone();
        assert_eq!(keys[0]["outEase"][0]["influence"], json!(0.6));
        assert!(s.execute("compositing.key.ease", json!({"layer": solid, "uid": uid, "time": 0.0, "influence": 4.0})).is_err());
    }

    #[test]
    fn tracker_rotation_scale_and_corner_pin_apply() {
        let (mut s, _clip) = session();
        let target = s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        let target2 = s.execute("compositing.layer.add", json!({"kind": "solid", "color": [0.0, 1.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        let source = s.execute("compositing.status", json!({})).unwrap()["layers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["kind"] == json!("source"))
            .and_then(|l| l["id"].as_u64())
            .unwrap();
        let feature_props = |s: &mut Session, layer: u64| -> Vec<(u64, [f64; 2])> {
            let props = s.execute("compositing.properties", json!({"layer": layer})).unwrap();
            props["properties"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| p["path"].as_str().is_some_and(|path| path.starts_with("motionTrackers/") && path.ends_with("featureCenter")))
                .map(|p| {
                    let a = p["value"].as_array().unwrap();
                    (p["uid"].as_u64().unwrap(), [a[0].as_f64().unwrap(), a[1].as_f64().unwrap()])
                })
                .collect()
        };
        let transform = s.execute("compositing.tracker.add", json!({"layer": source, "kind": "Transform", "rotation": true, "scale": true})).unwrap();
        assert_eq!(transform["points"].as_array().map(Vec::len), Some(2));
        let tuid = transform["uid"].as_u64().unwrap();
        let points = feature_props(&mut s, source);
        assert_eq!(points.len(), 2);
        let h = |p: [f64; 2]| [5.0 - 2.0 * p[1], 2.0 * p[0] - 3.0];
        for &(uid, p) in &points {
            s.execute("compositing.key.add", json!({"layer": source, "uid": uid, "time": 0.0, "value": [p[0], p[1]]})).unwrap();
            let q = h(p);
            s.execute("compositing.key.add", json!({"layer": source, "uid": uid, "time": 1.0, "value": [q[0], q[1]]})).unwrap();
        }
        let applied = s.execute("compositing.tracker.apply", json!({"layer": source, "uid": tuid, "target": target})).unwrap();
        assert_eq!(applied["keys"], json!(2));
        assert_eq!(applied["rotation"], json!(true));
        assert_eq!(applied["scale"], json!(true));
        let props = s.execute("compositing.properties", json!({"layer": target})).unwrap();
        let find = |path: &str| props["properties"].as_array().unwrap().iter().find(|p| p["path"] == json!(path)).unwrap().clone();
        let pos = find("transform/position");
        let p0 = pos["keyframes"][0]["value"].as_array().unwrap();
        let p1 = pos["keyframes"][1]["value"].as_array().unwrap();
        assert!((p0[0].as_f64().unwrap() - 32.0).abs() < 1e-6 && (p0[1].as_f64().unwrap() - 18.0).abs() < 1e-6);
        assert!((p1[0].as_f64().unwrap() + 31.0).abs() < 1e-6 && (p1[1].as_f64().unwrap() - 61.0).abs() < 1e-6);
        let rot = find("transform/rotation");
        assert!((rot["keyframes"][0]["value"].as_f64().unwrap()).abs() < 1e-6);
        assert!((rot["keyframes"][1]["value"].as_f64().unwrap() - 90.0).abs() < 1e-6);
        let scale = find("transform/scale");
        assert!((scale["keyframes"][1]["value"][0].as_f64().unwrap() - 200.0).abs() < 1e-6);

        let perspective = s.execute("compositing.tracker.add", json!({"layer": source, "kind": "Perspective"})).unwrap();
        assert_eq!(perspective["points"].as_array().map(Vec::len), Some(4));
        let puid = perspective["uid"].as_u64().unwrap();
        let corner_points: Vec<(u64, [f64; 2])> = feature_props(&mut s, source).into_iter().filter(|(uid, _)| !points.iter().any(|(u, _)| u == uid)).collect();
        assert_eq!(corner_points.len(), 4);
        for &(uid, p) in &corner_points {
            s.execute("compositing.key.add", json!({"layer": source, "uid": uid, "time": 0.0, "value": [p[0], p[1]]})).unwrap();
            s.execute("compositing.key.add", json!({"layer": source, "uid": uid, "time": 1.0, "value": [p[0] * 0.5 + 10.0, p[1] * 0.5 + 5.0]})).unwrap();
        }
        let pinned = s.execute("compositing.tracker.apply", json!({"layer": source, "uid": puid, "target": target2})).unwrap();
        assert_eq!(pinned["effect"], json!("ec.distort.cornerpin"));
        assert_eq!(pinned["keys"], json!(2));
        let status = s.execute("compositing.status", json!({})).unwrap();
        let layer2 = status["layers"].as_array().unwrap().iter().find(|l| l["id"] == json!(target2)).unwrap();
        assert!(layer2["effects"].as_array().unwrap().iter().any(|e| e["id"] == json!("ec.distort.cornerpin")));
        let props = s.execute("compositing.properties", json!({"layer": target2})).unwrap();
        let upper_left = props["properties"].as_array().unwrap().iter().find(|p| p["name"] == json!("Upper Left")).unwrap().clone();
        assert_eq!(upper_left["keyframes"].as_array().map(Vec::len), Some(2));
        let pin = upper_left["keyframes"][1]["value"].as_array().unwrap();
        assert!((pin[0].as_f64().unwrap() - 10.0).abs() < 1e-6 && (pin[1].as_f64().unwrap() - 5.0).abs() < 1e-6, "{pin:?}");
    }

    #[test]
    fn composition_settings_edit_document_and_sequence() {
        let (mut s, _clip) = session();
        let created = s.execute("composition.create", json!({"name": "Settings Test", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24})).unwrap();
        let item = created["item"].as_u64().unwrap();
        let settings = s.execute("composition.settings", json!({})).unwrap()["settings"].clone();
        assert_eq!(settings["fps"], json!(24.0));
        assert_eq!(settings["motionBlur"], json!(true));
        let changed = s
            .execute(
                "composition.settings",
                json!({
                    "item": item,
                    "name": "Settings Changed",
                    "durationSeconds": 3.0,
                    "fps": 25.0,
                    "background": "#112233",
                    "motionBlur": false,
                    "motionBlurSamples": 8,
                    "shutterAngle": 90.0,
                    "workAreaStartSeconds": 0.5,
                    "workAreaEndSeconds": 2.5,
                    "resolution": "Half",
                    "verticalGuides": "10, 20",
                    "horizontalGuides": [5, 15]
                }),
            )
            .unwrap();
        let st = &changed["settings"];
        assert_eq!(st["durationSeconds"], json!(3.0));
        assert_eq!(st["fps"], json!(25.0));
        assert_eq!(st["motionBlur"], json!(false));
        assert_eq!(st["motionBlurSamples"], json!(8));
        assert_eq!(st["shutterAngle"], json!(90.0));
        assert_eq!(st["workAreaStartSeconds"], json!(0.5));
        assert_eq!(st["workAreaEndSeconds"], json!(2.5));
        assert_eq!(st["resolution"], json!("Half"));
        assert_eq!(st["guides"].as_array().map(Vec::len), Some(4));
        assert_eq!(s.project.sequence(filmcraft_project::ItemId(item)).unwrap().settings.frame_rate.as_f64(), 25.0);
        assert_eq!(s.project.sequence(filmcraft_project::ItemId(item)).unwrap().composition.as_ref().unwrap().duration, Tick::from_seconds_f64(3.0));
        assert!(s.execute("composition.settings", json!({"item": item, "resolution": "Huge"})).is_err());
        assert!(s.execute("composition.settings", json!({"item": item, "workAreaStartSeconds": 2.0, "workAreaEndSeconds": 1.0})).is_err());
    }

    #[test]
    fn three_d_layers_cameras_lights_and_view_override() {
        let (mut s, clip) = session();
        let solid = s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap()["id"].as_u64().unwrap();
        let edited = s.execute("compositing.layer.set", json!({"layer": solid, "threeD": true})).unwrap();
        assert_eq!(edited["threeD"], json!(true));
        assert_eq!(edited["is3D"], json!(true));
        let camera = s.execute("compositing.layer.add", json!({"kind": "camera"})).unwrap();
        assert_eq!(camera["kind"], json!("camera"));
        assert_eq!(camera["is3D"], json!(true));
        let light = s.execute("compositing.layer.add", json!({"kind": "light", "lightKind": "Spot"})).unwrap();
        assert_eq!(light["kind"], json!("light"));
        assert_eq!(light["lightKind"], json!("Spot"));
        let light_id = light["id"].as_u64().unwrap();
        let changed = s.execute("compositing.layer.set", json!({"layer": light_id, "lightKind": "Ambient"})).unwrap();
        assert_eq!(changed["lightKind"], json!("Ambient"));
        let null = s.execute("compositing.layer.add", json!({"kind": "null"})).unwrap();
        assert_eq!(null["kind"], json!("null"));
        assert!(s.execute("compositing.layer.add", json!({"kind": "light", "lightKind": "Disco"})).is_err());
        assert_eq!(s.execute("compositing.status", json!({})).unwrap()["layers"].as_array().map(Vec::len), Some(5));
        let active = preview_rgba8_view(&s, clip, Tick::ZERO, 64, 36, None).unwrap();
        let front = preview_rgba8_view(&s, clip, Tick::ZERO, 64, 36, Some(ViewOverride { preset: ViewPreset::Front, camera: None })).unwrap();
        assert_eq!((active.0, active.1), (64, 36));
        assert_eq!((front.0, front.1), (64, 36));
        let camera_id = camera["id"].as_u64().unwrap();
        let through =
            preview_rgba8_view(&s, clip, Tick::ZERO, 64, 36, Some(ViewOverride { preset: ViewPreset::ActiveCamera, camera: Some(camera_id) })).unwrap();
        assert_eq!((through.0, through.1), (64, 36));
    }

    #[test]
    fn exposed_controls_tracker_and_stabilization() {
        let (mut s, _clip) = session();
        s.execute("compositing.ensure", json!({})).unwrap();
        let source = s.execute("compositing.status", json!({})).unwrap()["layers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["kind"] == json!("source"))
            .and_then(|l| l["id"].as_u64())
            .unwrap();
        let props = s.execute("compositing.properties", json!({"layer": source})).unwrap();
        let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap();
        let control = s.execute("compositing.exposed.add", json!({"layer": source, "uid": opacity, "name": "Opacity"})).unwrap();
        let control_id = control["id"].as_u64().unwrap();
        assert_eq!(control["name"], json!("Opacity"));
        assert_eq!(control["controlType"], json!("Slider"));
        let list = s.execute("compositing.exposed.list", json!({})).unwrap();
        assert_eq!(list["controls"].as_array().map(Vec::len), Some(1));
        let renamed = s.execute("compositing.exposed.set", json!({"id": control_id, "name": "Fade"})).unwrap();
        assert_eq!(renamed["name"], json!("Fade"));
        s.execute("compositing.exposed.remove", json!({"id": control_id})).unwrap();
        assert!(s.execute("compositing.exposed.list", json!({})).unwrap()["controls"].as_array().unwrap().is_empty());
        assert!(s.execute("compositing.exposed.add", json!({"layer": source, "uid": 999_999})).is_err());

        let tracker = s.execute("compositing.tracker.add", json!({"layer": source, "kind": "Transform"})).unwrap();
        let tracker_uid = tracker["uid"].as_u64().unwrap();
        assert_eq!(tracker["kind"], json!("transform"));
        assert_eq!(tracker["points"].as_array().map(Vec::len), Some(1));
        let tracked = s.execute("compositing.tracker.track", json!({"layer": source, "uid": tracker_uid, "frames": 4})).unwrap();
        assert_eq!(tracked["frames"], json!(4));
        let listed = s.execute("compositing.tracker.list", json!({"layer": source})).unwrap();
        assert!(listed["trackers"][0]["points"][0]["keys"].as_u64().unwrap_or(0) >= 4, "tracking writes feature-center keys: {listed}");
        let applied = s.execute("compositing.tracker.apply", json!({"layer": source, "uid": tracker_uid, "target": source})).unwrap();
        assert_eq!(applied["keys"], json!(4));
        let position = s.execute("compositing.properties", json!({"layer": source})).unwrap()["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["path"] == "transform/position")
            .unwrap()
            .clone();
        assert_eq!(position["keyframes"].as_array().map(Vec::len), Some(4));
        let stabilized = s.execute("compositing.tracker.stabilize", json!({"layer": source})).unwrap();
        assert_eq!(stabilized["id"], json!("ec.distort.warpstabilizer"));
    }

    #[test]
    fn nested_composition_and_media_layers_render_and_refuse_cycles() {
        let (mut s, clip) = session();
        let main = s.state.active_sequence.unwrap();
        let comp = s
            .execute(
                "composition.create",
                json!({"name": "Nested Badge", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24, "background": "#000000"}),
            )
            .unwrap();
        let comp_id = filmcraft_project::ItemId(comp["item"].as_u64().unwrap());
        s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap();
        // A nested composition added to a clip layer renders through the host resolver.
        s.execute("sequence.open", json!({"item": main.0})).unwrap();
        s.state.selection = vec![clip];
        s.execute("compositing.ensure", json!({})).unwrap();
        let added = s.execute("compositing.layer.add", json!({"kind": "item", "sourceItem": comp_id.0})).unwrap();
        assert_eq!(added["kind"], json!("composition"));
        assert_eq!(added["sourceItem"], json!(comp_id.0));
        let rendered = s.render_program_at(1.0, Tick::from_seconds_f64(0.1)).unwrap();
        let center = (rendered.h / 2 * rendered.w + rendered.w / 2) * 4;
        assert!(
            rendered.px[center] > 0.5 && rendered.px[center + 2] < 0.2,
            "the nested composition's red solid draws over the clip: {:?}",
            &rendered.px[center..center + 4]
        );
        // A media item from the project renders as a media layer.
        let media = crate::demo::add_generator(
            std::sync::Arc::make_mut(&mut s.project),
            &s.media,
            GeneratorSource::new(Generator::Demo(DemoScene::Aurora), 64, 36, FrameRate::FPS_24, Tick(2 * TICKS_PER_SECOND)),
            "Plate",
            Label::Iris,
            None,
        );
        let plate = s.execute("compositing.layer.add", json!({"kind": "media", "sourceItem": media.0, "clip": clip.0})).unwrap();
        assert_eq!(plate["kind"], json!("media"));
        assert_eq!(plate["sourceItem"], json!(media.0));
        let status = s.execute("compositing.status", json!({"clip": clip.0})).unwrap();
        assert!(status["layers"].as_array().unwrap().iter().any(|l| l["kind"] == json!("media") && l["sourceItem"] == json!(media.0)));
        // A composition cannot contain itself directly or through another composition.
        let direct = s.execute("compositing.layer.add", json!({"kind": "composition", "sourceItem": comp_id.0, "composition": comp_id.0}));
        assert!(direct.is_err(), "a composition cannot nest itself");
        let inner = s.execute("composition.create", json!({"name": "Inner", "width": 64, "height": 36, "durationSeconds": 1.0, "fps": 24})).unwrap();
        let inner_id = filmcraft_project::ItemId(inner["item"].as_u64().unwrap());
        s.execute("compositing.layer.add", json!({"kind": "composition", "sourceItem": comp_id.0, "composition": inner_id.0})).unwrap();
        let indirect = s.execute("compositing.layer.add", json!({"kind": "composition", "sourceItem": inner_id.0, "composition": comp_id.0}));
        assert!(indirect.is_err(), "an indirect cycle through nested compositions is refused");
    }

    fn remap_project_items(doc: &mut Value, map: &[(u64, u64)]) {
        let remap = |n: u64| map.iter().find(|(from, _)| *from == n).map(|(_, to)| *to).unwrap_or(n);
        let Some(items) = doc.get_mut("items").and_then(Value::as_object_mut) else { return };
        let old = std::mem::take(items);
        for (key, mut item) in old {
            let Some(id) = key.parse::<u64>().ok() else { continue };
            let new_id = remap(id);
            item["id"] = json!(new_id);
            if let Some(parent) = item.get("parent").and_then(Value::as_u64) {
                item["parent"] = json!(remap(parent));
            }
            if let Some(layers) = item.pointer_mut("/kind/layers").and_then(Value::as_array_mut) {
                for layer in layers {
                    if let Some(source_item) = layer.pointer("/source/item").and_then(Value::as_u64) {
                        let new_item = remap(source_item);
                        layer["source"]["item"] = json!(new_item);
                    }
                }
            }
            items.insert(new_id.to_string(), item);
        }
        if let Some(queue) = doc.get_mut("render_queue").and_then(Value::as_array_mut) {
            for entry in queue {
                if let Some(comp) = entry.get("comp").and_then(Value::as_u64) {
                    entry["comp"] = json!(remap(comp));
                }
            }
        }
    }

    fn write_linked_fixture(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("filmcraft-compositing-linked-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plate.mov"), b"test footage placeholder").unwrap();
        // Build a real EffectCraft file whose active composition is item 7 (not FilmCraft's internal
        // item 1), with a relative footage path and a red solid layer.
        let mut fixture = Session::default();
        let created = fixture
            .execute("composition.create", json!({"name": "Hero", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24, "background": "#0000FF"}))
            .unwrap();
        fixture.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap();
        let fixture_item = ItemId(created["item"].as_u64().unwrap());
        let mut file = fixture.project.sequence(fixture_item).unwrap().composition.as_ref().unwrap().document.clone();
        remap_project_items(&mut file, &[(1, 7)]);
        file["items"]["7"]["kind"]["background"] = json!([0.0, 0.0, 1.0]);
        file["items"]["2"]["kind"]["path"] = json!("plate.mov");
        file["savedBy"] = json!("0.12.0");
        file["activeComp"] = json!(7);
        file["openComps"] = json!([7]);
        file["next_id"] = json!(10);
        let path = dir.join("hero.ecproj");
        std::fs::write(&path, serde_json::to_string_pretty(&file).unwrap()).unwrap();
        (dir, path)
    }

    #[test]
    fn linked_effectcraft_project_opens_reloads_writes_back_and_unlinks() {
        let (dir, path) = write_linked_fixture("open");
        let path_text = path.to_string_lossy().to_string();
        let mut a = Session::default();
        let opened = a.execute("composition.openEffectCraft", json!({"path": path_text})).unwrap();
        let comp = ItemId(opened["item"].as_u64().unwrap());
        assert_eq!(opened["linked"]["path"], json!(path_text), "{opened}");
        assert_eq!(opened["width"], json!(64));
        assert_eq!(opened["height"], json!(36));
        assert_eq!(opened["seconds"], json!(2.0));
        assert_eq!(opened["background"], json!([0, 0, 255, 255]));
        assert_eq!(opened["layers"].as_array().map(Vec::len), Some(2), "{opened}");
        assert_eq!(a.state.active_sequence, Some(comp), "opening the linked project shows its composition");
        assert_eq!(a.prefs.general.recent_effectcraft_projects.first().map(String::as_str), Some(path_text.as_str()), "the opened project is remembered");
        assert!(linked_conflicts(&a).is_empty());
        let doc_a = a.project.sequence(comp).unwrap().composition.as_ref().unwrap().document.clone();
        assert!(doc_a["items"].get("1").is_some(), "the active composition is normalized to FilmCraft's item 1");
        assert_eq!(doc_a["items"]["2"]["kind"]["path"], json!(dir.join("plate.mov").to_string_lossy()), "relative footage resolves beside the project");
        let preview = preview_composition_rgba8(&a, comp, Tick::ZERO, 64, 36).unwrap();
        let center = (18 * 64 + 32) * 4;
        assert!(preview.2[center] > 180 && preview.2[center + 2] < 80, "the red solid renders: {:?}", &preview.2[center..center + 4]);

        // A second session opens the same external project; an edit in A writes back to disk.
        let mut b = Session::default();
        let opened_b = b.execute("composition.openEffectCraft", json!({"path": path_text})).unwrap();
        let comp_b = ItemId(opened_b["item"].as_u64().unwrap());
        assert_eq!(opened_b["layers"].as_array().map(Vec::len), Some(2));
        let stamp_b = |s: &Session| s.project.sequence(comp_b).unwrap().composition.as_ref().unwrap().linked.clone();
        let before_b = stamp_b(&b);

        a.execute("compositing.layer.add", json!({"kind": "solid", "color": [0.0, 1.0, 0.0, 1.0], "size": 0.5})).unwrap();
        let written_text = std::fs::read_to_string(&path).unwrap();
        let written: Value = serde_json::from_str(&written_text).unwrap();
        assert_eq!(written["savedBy"], json!(env!("CARGO_PKG_VERSION")));
        assert_eq!(written["activeComp"], json!(7), "the source project's active composition id is preserved");
        assert_eq!(written["openComps"], json!([7]), "the source project's open compositions are preserved");
        assert_eq!(written["items"]["2"]["kind"]["path"], json!("plate.mov"), "relative footage paths are preserved on writeback");
        assert_eq!(written["items"]["7"]["kind"]["layers"].as_array().map(Vec::len), Some(3), "{written}");

        // B's next command reloads the external edit before running (live dynamic link).
        let status_b = b.execute("compositing.status", json!({})).unwrap();
        assert_eq!(status_b["layers"].as_array().map(Vec::len), Some(3), "{status_b}");
        assert!(status_b["layers"].as_array().unwrap().iter().any(|l| l["kind"] == json!("solid")));
        assert_ne!(before_b, stamp_b(&b), "the reload records the new file stamp");

        // Unlinking detaches the composition permanently: edits stay local to FilmCraft.
        let unlinked = a.execute("composition.unlink", json!({})).unwrap();
        assert_eq!(unlinked["linked"], json!(null));
        let bytes_before = std::fs::read(&path).unwrap();
        a.execute("compositing.layer.add", json!({"kind": "text", "text": "local"})).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes_before, "an unlinked composition never writes the external file");
        assert!(a.execute("composition.reloadLinked", json!({})).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linked_effectcraft_preserves_source_ids_and_switches_compositions() {
        let (dir, path) = write_linked_fixture("multi");
        let path_text = path.to_string_lossy().to_string();
        let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let mut second = file["items"]["7"].clone();
        second["id"] = json!(8);
        second["name"] = json!("Second");
        file["items"]["8"] = second;
        file["activeComp"] = json!(7);
        file["openComps"] = json!([7, 8]);
        std::fs::write(&path, serde_json::to_string_pretty(&file).unwrap()).unwrap();

        let mut s = Session::default();
        let opened = s.execute("composition.openEffectCraft", json!({"path": path_text})).unwrap();
        let comp = ItemId(opened["item"].as_u64().unwrap());
        assert_eq!(opened["linked"]["activeComp"], json!(7), "{opened}");
        assert_eq!(opened["linked"]["openComps"], json!([7, 8]), "{opened}");
        let ids: Vec<u64> = opened["linked"]["comps"].as_array().unwrap().iter().map(|c| c["id"].as_u64().unwrap()).collect();
        assert!(ids.contains(&7) && ids.contains(&8), "both source comps are listed: {opened}");

        // Duplicating the linked item keeps the document but drops the link: the copy is independent.
        s.state.project_selection = vec![comp];
        let duplicated = s.execute("edit.duplicate", json!({})).unwrap();
        let copy = ItemId(duplicated["items"][0].as_u64().unwrap());
        assert!(s.project.sequence(comp).unwrap().composition.as_ref().unwrap().linked.is_some(), "the source stays linked");
        assert!(s.project.sequence(copy).unwrap().composition.as_ref().unwrap().linked.is_none(), "the duplicate is not linked to the same file");
        s.execute("project.delete", json!({"items": [copy.0]})).unwrap();

        // Editing writes back the original ids, active comp and open comps instead of FilmCraft's item 1.
        s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [0.0, 1.0, 0.0, 1.0], "size": 0.5})).unwrap();
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["activeComp"], json!(7));
        assert_eq!(written["openComps"], json!([7, 8]));
        assert!(written["items"].get("7").is_some(), "the source active comp id is restored");

        // Switch the linked composition to the other comp in the file, then edit again.
        let selected = s.execute("composition.selectLinkedComp", json!({"item": comp.0, "comp": 8})).unwrap();
        assert_eq!((selected["selectedComp"].as_u64(), selected["linked"]["activeComp"].as_u64()), (Some(8), Some(8)), "{selected}");
        assert_eq!(selected["layers"].as_array().map(Vec::len), Some(2), "{selected}");
        s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "text", "text": "second"})).unwrap();
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["activeComp"], json!(8));
        assert_eq!(written["openComps"], json!([7, 8]));
        assert_eq!(written["items"]["8"]["kind"]["layers"].as_array().map(Vec::len), Some(3), "{written}");
        assert_eq!(written["items"]["7"]["kind"]["layers"].as_array().map(Vec::len), Some(3), "the other comp remains in the file");

        // Opening the same file with an explicit `comp` chooses that composition directly.
        let mut b = Session::default();
        let opened_b = b.execute("composition.openEffectCraft", json!({"path": path_text, "comp": 7})).unwrap();
        let comp_b = ItemId(opened_b["item"].as_u64().unwrap());
        assert_eq!(opened_b["linked"]["activeComp"], json!(7), "{opened_b}");
        assert_eq!(opened_b["layers"].as_array().map(Vec::len), Some(3), "{opened_b}");
        assert_eq!(b.project.sequence(comp_b).unwrap().settings.width, 64);

        let before = s.project.clone();
        assert!(s.execute("composition.selectLinkedComp", json!({"item": comp.0, "comp": 999})).is_err(), "an unknown comp is refused");
        assert_eq!(s.project.as_ref(), before.as_ref(), "a refused selection leaves the composition unchanged");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linked_effectcraft_conflicts_report_reload_and_keep_local_version() {
        let (dir, path) = write_linked_fixture("conflict");
        let path_text = path.to_string_lossy().to_string();
        let mut a = Session::default();
        let opened = a.execute("composition.openEffectCraft", json!({"path": path_text})).unwrap();
        let comp = ItemId(opened["item"].as_u64().unwrap());
        a.execute("compositing.layer.add", json!({"kind": "solid", "color": [0.0, 1.0, 0.0, 1.0], "size": 0.5})).unwrap();
        let saved_text = std::fs::read_to_string(&path).unwrap();

        // An external file that changed but cannot be read is not overwritten by a FilmCraft edit.
        std::fs::write(&path, "{ not json").unwrap();
        let err = a.execute("compositing.layer.add", json!({"kind": "text", "text": "nope"})).unwrap_err().to_string();
        assert!(err.contains("changed on disk"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json", "the external file is left for the user to resolve");
        assert_eq!(linked_conflicts(&a).len(), 1, "the changed file is reported as a conflict");
        assert_eq!(linked_conflicts(&a)[0].item, comp);
        assert!(a.execute("composition.reloadLinked", json!({})).is_err(), "an invalid external project is reported");
        assert!(a.execute("composition.resolveConflict", json!({"action": "reload"})).is_err(), "reloading an invalid file stays an error");

        // Restoring a readable file lets the Reload action resolve the conflict.
        std::fs::write(&path, &saved_text).unwrap();
        let reloaded = a.execute("composition.resolveConflict", json!({"action": "reload"})).unwrap();
        assert_eq!(reloaded["resolved"], json!("reload"));
        assert_eq!(reloaded["layers"].as_array().map(Vec::len), Some(3));
        assert!(linked_conflicts(&a).is_empty());

        // Keeping the local version writes FilmCraft's composition back over the unreadable external file.
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(linked_conflicts(&a).len(), 1);
        let kept = a.execute("composition.resolveConflict", json!({"action": "keepLocal"})).unwrap();
        assert_eq!(kept["resolved"], json!("keepLocal"));
        assert_eq!(kept["layers"].as_array().map(Vec::len), Some(3));
        assert!(linked_conflicts(&a).is_empty(), "keeping the local version updates the recorded stamp");
        let kept_text = std::fs::read_to_string(&path).unwrap();
        let kept_file: Value = serde_json::from_str(&kept_text).expect("keeping the local version writes a valid EffectCraft file");
        assert_eq!(kept_file["activeComp"], json!(7));
        assert_eq!(kept_file["items"]["7"]["kind"]["layers"].as_array().map(Vec::len), Some(3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flatten_composition_bakes_rendered_media_in_place_and_undoes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = Session { path: Some(dir.path().join("edit.fcproj").to_string_lossy().into_owned()), ..Default::default() };
        s.execute("file.newSequence", json!({"name": "Outer", "width": 64, "height": 36, "fps": 24})).unwrap();
        let outer = s.state.active_sequence.unwrap();
        let created = s
            .execute("composition.create", json!({"name": "Bake Me", "width": 64, "height": 36, "durationSeconds": 0.25, "fps": 24, "background": "#ff0000"}))
            .unwrap();
        let comp = ItemId(created["composition"].as_u64().unwrap());
        s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [0.0, 0.0, 1.0, 1.0], "size": 0.5})).unwrap();
        s.execute("composition.insert", json!({"item": comp.0, "sequence": outer.0, "time": 0, "seconds": 0.25})).unwrap();
        let mid = Tick::from_seconds_f64(0.125);
        let opts = filmcraft_render::RenderOptions { captions: false, ..Default::default() };
        let provider = s.media.full_res_provider(s.project.clone(), s.services.clone());
        let reference = filmcraft_render::render_sequence_rgba8(&s.project, comp, mid, opts, &provider);

        let flattened = s.execute("composition.flatten", json!({"item": comp.0, "wait": true})).unwrap();
        assert_eq!(flattened["item"], json!(comp.0));
        assert_eq!(flattened["alpha"], json!(false));
        assert_eq!(flattened["profile"], json!("hq"));
        assert_eq!(flattened["occurrences"], json!(1));
        let path = flattened["path"].as_str().unwrap();
        assert!(path.ends_with("Bake Me Flattened.mov") && std::path::Path::new(path).exists(), "{path}");
        assert!(s.project.sequence(comp).is_none(), "the item is no longer a composition sequence");
        let media = s.project.item(comp).and_then(|item| item.as_media()).expect("the item is media in place");
        assert_eq!(media.media, MediaRef::File { path: path.to_string() });
        assert_eq!(media.info.video.as_ref().map(|v| (v.width, v.height)), Some((64, 36)));
        assert_eq!(s.state.active_sequence, Some(outer), "an active composition timeline moves to another sequence");

        // Existing nested clips now show the baked media, with the same picture as the composition.
        let provider = s.media.full_res_provider(s.project.clone(), s.services.clone());
        let after = filmcraft_render::render_sequence_rgba8(&s.project, outer, mid, opts, &provider);
        assert_eq!((after.0, after.1), (reference.0, reference.1));
        let px = |img: &(usize, usize, Vec<u8>), x: usize, y: usize| {
            let i = (y * img.0 + x) * 4;
            [img.2[i], img.2[i + 1], img.2[i + 2], img.2[i + 3]]
        };
        let center = px(&after, 32, 18);
        let corner = px(&after, 1, 1);
        assert!(center[2] > 150 && center[0] < 100, "center is the blue solid: {center:?}");
        assert!(corner[0] > 150 && corner[2] < 100, "corner is the red background: {corner:?}");
        let before_center = px(&reference, 32, 18);
        assert!((center[2] as i32 - before_center[2] as i32).abs() < 40, "baked picture matches the composition: {center:?} vs {before_center:?}");

        // The whole flatten is one undo step; the composition and its occurrences come back.
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.sequence(comp).and_then(|q| q.composition.as_ref()).is_some(), "undo restores the composition item");
        let err = s.execute("composition.flatten", json!({"item": outer.0})).unwrap_err();
        assert!(err.to_string().contains("not a composition"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flatten_clip_composition_bakes_media_in_place_and_undoes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"width": 64, "height": 36, "fps": 24})).unwrap();
        let seq = s.state.active_sequence.unwrap();
        let matte = s.execute("file.newColorMatte", json!({"width": 64, "height": 36, "color": "#ff0000", "seconds": 0.5})).unwrap()["item"].as_u64().unwrap();
        s.execute("timeline.place", json!({"item": matte, "track": "V1", "seconds": 0.0})).unwrap();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        let start = s.active_sequence().unwrap().video_tracks[0].items[0].start;
        let duration = s.active_sequence().unwrap().video_tracks[0].items[0].duration;
        s.execute("compositing.ensure", json!({"clip": clip.0})).unwrap();
        s.execute("compositing.layer.add", json!({"clip": clip.0, "kind": "solid", "color": [0.0, 0.0, 1.0, 1.0], "size": 0.5})).unwrap();
        s.execute("effects.setParam", json!({"clip": clip.0, "effect": "opacity", "param": "opacity", "value": 50.0})).unwrap();
        s.execute("effects.apply", json!({"clips": [clip.0], "effect": "gaussian_blur"})).unwrap();
        let mid = start + Tick(duration.0 / 2);
        let opts = filmcraft_render::RenderOptions { captions: false, ..Default::default() };
        let provider = s.media.full_res_provider(s.project.clone(), s.services.clone());
        let reference = filmcraft_render::render_sequence_rgba8(&s.project, seq, mid, opts, &provider);

        let out = dir.path().join("clip-flat.mov").to_string_lossy().into_owned();
        let flattened = s.execute("compositing.flatten", json!({"clip": clip.0, "path": out, "wait": true})).unwrap();
        assert_eq!(flattened["clip"], json!(clip.0));
        assert_eq!(flattened["profile"], json!("4444"));
        assert_eq!(flattened["alpha"], json!(true));
        assert!(flattened["droppedEffects"].as_u64().unwrap() >= 1);
        assert!(!s.project.compositing.contains_key(&clip), "the clip document is removed");
        let media_item = ItemId(flattened["media"].as_u64().unwrap());
        let media = s.project.item(media_item).and_then(|item| item.as_media()).expect("a new media item holds the rendered clip");
        let MediaRef::File { path } = &media.media else { panic!("expected a movie file") };
        assert_eq!(path, &out);
        assert!(std::path::Path::new(path).exists());
        assert_eq!(media.info.video.as_ref().map(|v| (v.width, v.height)), Some((64, 36)));
        let item = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
        assert_eq!((item.item, item.start, item.duration, item.source_in), (media_item, start, duration, Tick::ZERO));
        assert_eq!((item.speed, item.reverse), (1.0, false));
        assert_eq!(item.effects.iter().map(|effect| effect.effect.as_str()).collect::<Vec<_>>(), vec!["motion", "opacity", "time_remap"]);
        assert_eq!(item.effects.iter().find(|effect| effect.effect == "opacity").unwrap().params["opacity"].value, ParamValue::Float(100.0));

        // The flattened clip shows the same composited, half-transparent picture on the timeline.
        let provider = s.media.full_res_provider(s.project.clone(), s.services.clone());
        let after = filmcraft_render::render_sequence_rgba8(&s.project, seq, mid, opts, &provider);
        let px = |img: &(usize, usize, Vec<u8>), x: usize, y: usize| {
            let i = (y * img.0 + x) * 4;
            [img.2[i], img.2[i + 1], img.2[i + 2]]
        };
        for (x, y) in [(32, 18), (1, 1)] {
            let (a, b) = (px(&reference, x, y), px(&after, x, y));
            assert!(a.iter().zip(b.iter()).all(|(x, y)| (*x as i32 - *y as i32).abs() < 40), "pixel ({x},{y}) matches the composition: {a:?} vs {b:?}");
        }
        // One undo step restores the document, source item and effects.
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.compositing.contains_key(&clip));
        assert!(s.project.item(media_item).is_none(), "undo removes the baked media item");
        let item = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
        assert_eq!(item.item, ItemId(matte));
        assert!(item.effects.iter().any(|effect| effect.effect == "gaussian_blur"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn wait_flatten_job(s: &mut Session, job: u64) -> Value {
        let start = std::time::Instant::now();
        loop {
            let jobs = s.execute("jobs.list", json!({})).unwrap();
            let entry = jobs.as_array().and_then(|jobs| jobs.iter().find(|entry| entry["id"] == json!(job))).expect("job listed").clone();
            if entry["finished"] == json!(true) {
                return entry;
            }
            assert!(start.elapsed().as_secs() < 15, "flatten job did not finish: {entry}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn flatten_composition_jobs_report_progress_apply_on_completion_and_cancel_cleanly() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Outer", "width": 64, "height": 36, "fps": 24})).unwrap();
        let outer = s.state.active_sequence.unwrap();
        let created = s
            .execute("composition.create", json!({"name": "Job Bake", "width": 64, "height": 36, "durationSeconds": 0.25, "fps": 24, "background": "#ff0000"}))
            .unwrap();
        let comp = ItemId(created["composition"].as_u64().unwrap());
        s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [0.0, 0.0, 1.0, 1.0], "size": 0.5})).unwrap();
        s.execute("composition.insert", json!({"item": comp.0, "sequence": outer.0, "time": 0, "seconds": 0.25})).unwrap();
        let out_a = dir.path().join("job-a.mov").to_string_lossy().into_owned();
        let started = s.execute("composition.flatten", json!({"item": comp.0, "path": out_a})).unwrap();
        let job = started["job"].as_u64().expect("job id");
        assert_eq!(started["poll"], json!("jobs.list"));
        assert_eq!(started["cancel"], json!("jobs.cancel"));
        assert_eq!(started["path"], json!(out_a));
        assert!(s.project.sequence(comp).is_some(), "the composition is not replaced before the job finishes");
        let finished = wait_flatten_job(&mut s, job);
        assert!(finished["result"]["error"].is_null(), "{finished}");
        assert!(finished["result"]["frames"].as_u64().unwrap() > 0, "{finished}");
        assert_eq!(finished["flatten"]["item"], json!(comp.0));
        assert_eq!(finished["flatten"]["job"], json!(job));
        assert!(s.project.item(comp).and_then(|item| item.as_media()).is_some(), "the finished job turned the item into media");
        assert!(std::path::Path::new(&out_a).exists());
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.sequence(comp).and_then(|q| q.composition.as_ref()).is_some(), "the applied flatten is one undo step");

        // A cancelled render leaves the composition untouched and removes its partial file.
        let out_b = dir.path().join("job-b.mov").to_string_lossy().into_owned();
        let started = s.execute("composition.flatten", json!({"item": comp.0, "path": out_b})).unwrap();
        let job = started["job"].as_u64().expect("job id");
        s.execute("jobs.cancel", json!({"job": job})).unwrap();
        let finished = wait_flatten_job(&mut s, job);
        assert!(finished["result"]["error"].is_string(), "a cancelled flatten reports an error: {finished}");
        assert!(s.project.sequence(comp).and_then(|q| q.composition.as_ref()).is_some(), "cancel keeps the composition");
        assert!(!std::path::Path::new(&out_b).exists(), "cancel removes the partial output");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flatten_jobs_choose_format_resolution_profile_and_alpha() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Outer", "width": 64, "height": 36, "fps": 24})).unwrap();
        let outer = s.state.active_sequence.unwrap();
        let created = s
            .execute(
                "composition.create",
                json!({"name": "Format Bake", "width": 64, "height": 36, "durationSeconds": 0.25, "fps": 24, "background": "#ff0000"}),
            )
            .unwrap();
        let comp = ItemId(created["composition"].as_u64().unwrap());
        s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [0.0, 0.0, 1.0, 1.0], "size": 0.5})).unwrap();
        s.execute("composition.insert", json!({"item": comp.0, "sequence": outer.0, "time": 0, "seconds": 0.25})).unwrap();
        for bad in [
            json!({"item": comp.0, "format": "webm"}),
            json!({"item": comp.0, "format": "h264", "alpha": true}),
            json!({"item": comp.0, "format": "prores", "proresProfile": "lt", "alpha": true}),
            json!({"item": comp.0, "format": "prores", "proresProfile": "bogus"}),
            json!({"item": comp.0, "width": 32}),
            json!({"item": comp.0, "width": 0, "height": 18}),
            json!({"item": comp.0, "format": "h264", "proresProfile": "hq"}),
            json!({"item": comp.0, "format": "dnxhr", "alpha": true}),
        ] {
            assert!(s.execute("composition.flatten", bad.clone()).is_err(), "refused: {bad}");
        }
        assert!(s.flatten_jobs.is_empty(), "refused parameters start no job");

        let out_h264 = dir.path().join("flat.mp4").to_string_lossy().into_owned();
        let h264 =
            s.execute("composition.flatten", json!({"item": comp.0, "path": out_h264, "format": "h264", "width": 32, "height": 18, "wait": true})).unwrap();
        assert_eq!((h264["format"].as_str(), h264["profile"].as_str(), h264["alpha"].as_bool()), (Some("h264"), Some(""), Some(false)));
        assert_eq!((h264["width"].as_u64(), h264["height"].as_u64()), (Some(32), Some(18)));
        let media = s.project.item(comp).and_then(|item| item.as_media()).expect("H.264 media");
        assert_eq!(media.info.video.as_ref().map(|v| (v.width, v.height)), Some((32, 18)));
        let occurrence = s.project.sequence(outer).and_then(|seq| seq.video_tracks[0].items.iter().find(|clip| clip.item == comp)).expect("occurrence kept");
        assert!(occurrence.scale_to_frame, "a resized flatten fits the occurrence frame");
        assert!(std::path::Path::new(&out_h264).exists());
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.sequence(comp).and_then(|q| q.composition.as_ref()).is_some());

        let out_prores = dir.path().join("flat-prores.mov").to_string_lossy().into_owned();
        let prores = s
            .execute(
                "composition.flatten",
                json!({"item": comp.0, "path": out_prores, "format": "prores", "proresProfile": "lt", "alpha": false, "width": 32, "height": 18, "wait": true}),
            )
            .unwrap();
        assert_eq!((prores["format"].as_str(), prores["profile"].as_str(), prores["alpha"].as_bool()), (Some("prores"), Some("lt"), Some(false)));
        assert_eq!((prores["width"].as_u64(), prores["height"].as_u64()), (Some(32), Some(18)));
        assert!(std::path::Path::new(&out_prores).exists());
        s.execute("edit.undo", json!({})).unwrap();

        let out_dnx = dir.path().join("flat-dnx.mov").to_string_lossy().into_owned();
        let dnx = s.execute("composition.flatten", json!({"item": comp.0, "path": out_dnx, "format": "dnxhr", "dnxProfile": "sq", "wait": true})).unwrap();
        assert_eq!((dnx["format"].as_str(), dnx["profile"].as_str(), dnx["alpha"].as_bool()), (Some("dnxhr"), Some("sq"), Some(false)));
        assert!(std::path::Path::new(&out_dnx).exists());
        s.execute("edit.undo", json!({})).unwrap();

        // Transparent backgrounds default to ProRes 4444 with alpha; an explicit profile/alpha wins.
        s.execute("composition.set", json!({"item": comp.0, "background": [0, 0, 0, 0]})).unwrap();
        let out_alpha = dir.path().join("flat-alpha.mov").to_string_lossy().into_owned();
        let alpha = s.execute("composition.flatten", json!({"item": comp.0, "path": out_alpha, "wait": true})).unwrap();
        assert_eq!((alpha["profile"].as_str(), alpha["alpha"].as_bool()), (Some("4444"), Some(true)));
        assert!(std::path::Path::new(&out_alpha).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flatten_range_frame_rate_and_audio_choose_output_and_trim_occurrences() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Outer", "width": 64, "height": 36, "fps": 24})).unwrap();
        let outer = s.state.active_sequence.unwrap();
        let created = s
            .execute(
                "composition.create",
                json!({"name": "Range Bake", "width": 64, "height": 36, "durationSeconds": 1.0, "fps": 24, "background": "#ff0000", "audio": true}),
            )
            .unwrap();
        let comp = ItemId(created["composition"].as_u64().unwrap());
        let wav_path = dir.path().join("tone.wav");
        let samples: Vec<f32> = (0..48_000).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.1).collect();
        std::fs::write(&wav_path, filmcraft_media::wav::write_wav16(&samples, 1, 48_000)).unwrap();
        let audio_item = s.execute("file.import", json!({"paths": [wav_path.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap();
        let audio_track = s.project.sequence(comp).unwrap().audio_tracks[0].id;
        s.execute("timeline.place", json!({"item": audio_item, "track": audio_track.0, "seconds": 0.0})).unwrap();
        s.execute("composition.insert", json!({"item": comp.0, "sequence": outer.0, "time": 0, "seconds": 1.0})).unwrap();
        for bad in [
            json!({"item": comp.0, "startSeconds": -0.1}),
            json!({"item": comp.0, "startSeconds": 1.5}),
            json!({"item": comp.0, "durationSeconds": 0.0}),
            json!({"item": comp.0, "startSeconds": 0.5, "durationSeconds": 0.75}),
            json!({"item": comp.0, "endSeconds": 0.5, "durationSeconds": 0.25}),
            json!({"item": comp.0, "startSeconds": "soon"}),
            json!({"item": comp.0, "range": "custom"}),
            json!({"item": comp.0, "range": "entire", "startSeconds": 0.25}),
            json!({"item": comp.0, "fps": "fast"}),
            json!({"item": comp.0, "audioTracks": [2]}),
            json!({"item": comp.0, "audioTracks": [0]}),
            json!({"item": comp.0, "audioTracks": []}),
            json!({"item": comp.0, "audioTracks": [1, 1]}),
            json!({"item": comp.0, "audio": false, "audioTracks": [1]}),
            json!({"item": comp.0, "audio": "yes"}),
        ] {
            assert!(s.execute("composition.flatten", bad.clone()).is_err(), "refused: {bad}");
        }
        assert!(s.flatten_jobs.is_empty(), "refused parameters start no job");

        let out = dir.path().join("range.mp4").to_string_lossy().into_owned();
        let flat = s
            .execute(
                "composition.flatten",
                json!({"item": comp.0, "path": out, "format": "h264", "startSeconds": 0.25, "durationSeconds": 0.5, "fps": 12, "wait": true}),
            )
            .unwrap();
        assert_eq!(flat["rangeStart"], json!(Tick::from_seconds_f64(0.25).0));
        assert_eq!(flat["duration"], json!(Tick::from_seconds_f64(0.5).0));
        assert_eq!(flat["sourceDuration"], json!(Tick::from_seconds_f64(1.0).0));
        assert!((flat["fps"].as_f64().unwrap() - 12.0).abs() < 1e-6, "{flat}");
        assert_eq!((flat["audio"].as_bool(), flat["audioTracks"].clone()), (Some(true), json!([1])));
        assert_eq!(flat["frames"], json!(6), "half a second at 12 fps");
        let media = s.project.item(comp).and_then(|item| item.as_media()).expect("flattened media");
        assert_eq!(media.info.audio_streams.len(), 1, "the composition audio is baked");
        let occurrence =
            s.project.sequence(outer).and_then(|seq| seq.video_tracks[0].items.iter().find(|clip| clip.item == comp)).expect("trimmed occurrence kept");
        assert_eq!(occurrence.start, Tick::from_seconds_f64(0.25));
        assert_eq!(occurrence.duration, Tick::from_seconds_f64(0.5));
        assert_eq!(occurrence.source_in, Tick::ZERO);
        assert!(flat["occurrencesTrimmed"].as_u64().unwrap() >= 1, "{flat}");
        assert_eq!(flat["occurrencesRemoved"], json!(0));
        assert!(std::path::Path::new(&out).exists());
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.sequence(comp).and_then(|q| q.composition.as_ref()).is_some());
        let restored = s.project.sequence(outer).and_then(|seq| seq.video_tracks[0].items.iter().find(|clip| clip.item == comp)).unwrap();
        assert_eq!((restored.start, restored.duration), (Tick::ZERO, Tick::from_seconds_f64(1.0)));

        let out2 = dir.path().join("range-silent.mp4").to_string_lossy().into_owned();
        let silent = s
            .execute(
                "composition.flatten",
                json!({"item": comp.0, "path": out2, "format": "h264", "startSeconds": 0.25, "endSeconds": 0.75, "audio": false, "wait": true}),
            )
            .unwrap();
        assert_eq!((silent["rangeStart"].clone(), silent["duration"].clone()), (json!(Tick::from_seconds_f64(0.25).0), json!(Tick::from_seconds_f64(0.5).0)));
        assert_eq!((silent["audio"].as_bool(), silent["audioTracks"].clone()), (Some(false), json!([])));
        let media = s.project.item(comp).and_then(|item| item.as_media()).expect("silent flattened media");
        assert!(media.info.audio_streams.is_empty(), "audio:false drops the audio stream");
        assert!(std::path::Path::new(&out2).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compositing_flatten_trims_clip_to_chosen_range_and_rate() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"width": 64, "height": 36, "fps": 24})).unwrap();
        let matte = s.execute("file.newColorMatte", json!({"width": 64, "height": 36, "color": "#FF0000", "seconds": 1.0})).unwrap()["item"].as_u64().unwrap();
        s.execute("timeline.place", json!({"item": matte, "track": "V1", "seconds": 0.5})).unwrap();
        let seq_id = s.state.active_sequence.unwrap();
        let clip = s.project.sequence(seq_id).unwrap().video_tracks[0].items[0].id;
        s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
        s.execute("compositing.ensure", json!({"clip": clip.0})).unwrap();
        s.execute("compositing.layer.add", json!({"clip": clip.0, "kind": "solid", "color": [0.0, 0.0, 1.0, 1.0], "size": 0.5})).unwrap();
        assert!(s.execute("compositing.flatten", json!({"clip": clip.0, "audio": true})).is_err(), "clip flatten is video only");
        let out = dir.path().join("clip-range.mp4").to_string_lossy().into_owned();
        let flat = s
            .execute(
                "compositing.flatten",
                json!({"clip": clip.0, "path": out, "format": "h264", "startSeconds": 0.25, "durationSeconds": 0.5, "fps": 12, "wait": true}),
            )
            .unwrap();
        assert_eq!(flat["rangeStart"], json!(Tick::from_seconds_f64(0.25).0));
        assert_eq!(flat["duration"], json!(Tick::from_seconds_f64(0.5).0));
        assert_eq!(flat["sourceDuration"], json!(Tick::from_seconds_f64(1.0).0));
        assert!((flat["fps"].as_f64().unwrap() - 12.0).abs() < 1e-6, "{flat}");
        assert_eq!((flat["audio"].as_bool(), flat["audioTracks"].clone()), (Some(false), json!([])));
        let item = s.project.sequence(seq_id).unwrap().find_item(clip).unwrap().1.clone();
        assert_eq!(item.start, Tick::from_seconds_f64(0.75));
        assert_eq!(item.duration, Tick::from_seconds_f64(0.5));
        assert_eq!(item.source_in, Tick::ZERO);
        assert!(!s.project.compositing.contains_key(&clip));
        assert!(std::path::Path::new(&out).exists());
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.compositing.contains_key(&clip), "undo restores the document and clip timing");
        assert!(std::path::Path::new(&out).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flatten_range_trims_speed_reverse_and_held_occurrences() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Outer", "width": 64, "height": 36, "fps": 24})).unwrap();
        let outer = s.state.active_sequence.unwrap();
        s.execute("sequence.addTracks", json!({"video": 3, "audio": 0})).unwrap();
        let created = s
            .execute(
                "composition.create",
                json!({"name": "Motion Bake", "width": 64, "height": 36, "durationSeconds": 1.0, "fps": 24, "background": "#ff0000"}),
            )
            .unwrap();
        let comp = ItemId(created["composition"].as_u64().unwrap());
        for track in 1..=4 {
            s.execute("composition.insert", json!({"item": comp.0, "sequence": outer.0, "track": format!("V{track}"), "time": 0, "seconds": 0.5})).unwrap();
        }
        {
            let project = std::sync::Arc::make_mut(&mut s.project);
            let seq = project.sequence_mut(outer).unwrap();
            let fwd = &mut seq.video_tracks[0].items[0];
            fwd.speed = 2.0;
            fwd.duration = Tick::from_seconds_f64(0.5);
            fwd.source_in = Tick::ZERO;
            let rev = &mut seq.video_tracks[1].items[0];
            rev.speed = 2.0;
            rev.reverse = true;
            rev.duration = Tick::from_seconds_f64(0.5);
            rev.source_in = Tick::ZERO;
            let held = &mut seq.video_tracks[2].items[0];
            held.duration = Tick::from_seconds_f64(0.5);
            held.frame_hold = Some(Tick::from_seconds_f64(0.5));
            let held_outside = &mut seq.video_tracks[3].items[0];
            held_outside.duration = Tick::from_seconds_f64(0.5);
            held_outside.frame_hold = Some(Tick::from_seconds_f64(0.9));
        }
        let out = dir.path().join("motion.mp4").to_string_lossy().into_owned();
        let flat = s
            .execute("composition.flatten", json!({"item": comp.0, "path": out, "format": "h264", "startSeconds": 0.25, "durationSeconds": 0.5, "wait": true}))
            .unwrap();
        assert_eq!((flat["occurrencesTrimmed"].as_u64(), flat["occurrencesRemoved"].as_u64()), (Some(3), Some(1)), "{flat}");
        let seq = s.project.sequence(outer).unwrap();
        let fwd = &seq.video_tracks[0].items[0];
        assert_eq!(fwd.item, comp);
        assert!((fwd.start.seconds() - 0.125).abs() < 1e-3, "forward start {}", fwd.start.seconds());
        assert!((fwd.duration.seconds() - 0.25).abs() < 1e-3, "forward duration {}", fwd.duration.seconds());
        assert_eq!(fwd.source_in, Tick::ZERO);
        assert!((fwd.speed - 2.0).abs() < 1e-9 && !fwd.reverse);
        let rev = &seq.video_tracks[1].items[0];
        assert!((rev.start.seconds() - 0.125).abs() < 1e-3, "reverse start {}", rev.start.seconds());
        assert!((rev.duration.seconds() - 0.25).abs() < 1e-3, "reverse duration {}", rev.duration.seconds());
        assert_eq!(rev.source_in, Tick::ZERO);
        assert!(rev.reverse && (rev.speed - 2.0).abs() < 1e-9);
        let held = &seq.video_tracks[2].items[0];
        assert_eq!(held.start, Tick::ZERO);
        assert_eq!(held.duration, Tick::from_seconds_f64(0.5));
        assert!((held.frame_hold.unwrap().seconds() - 0.25).abs() < 1e-3, "frame hold shifts into the rendered range");
        assert!(seq.video_tracks[3].items.is_empty(), "a held frame outside the range removes its occurrence");
        assert!(std::path::Path::new(&out).exists());
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.sequence(comp).and_then(|q| q.composition.as_ref()).is_some());
        assert_eq!(s.project.sequence(outer).unwrap().video_tracks[3].items.len(), 1, "undo restores removed occurrences");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compositing_flatten_bakes_linked_audio_selects_tracks_and_trims_partners() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Outer", "width": 64, "height": 36, "fps": 24})).unwrap();
        let outer = s.state.active_sequence.unwrap();
        let matte = s.execute("file.newColorMatte", json!({"width": 64, "height": 36, "color": "#FF0000", "seconds": 1.0})).unwrap()["item"].as_u64().unwrap();
        s.execute("timeline.place", json!({"item": matte, "track": "V1", "seconds": 0.5})).unwrap();
        let wav_path = dir.path().join("tone.wav");
        let samples: Vec<f32> = (0..48_000).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.1).collect();
        std::fs::write(&wav_path, filmcraft_media::wav::write_wav16(&samples, 1, 48_000)).unwrap();
        let audio_item = s.execute("file.import", json!({"paths": [wav_path.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap();
        s.execute("timeline.place", json!({"item": audio_item, "track": "A1", "seconds": 0.5})).unwrap();
        let (vclip, aclip) = {
            let seq = s.project.sequence(outer).unwrap();
            (seq.video_tracks[0].items[0].id, seq.audio_tracks[0].items[0].id)
        };
        s.execute("timeline.select", json!({"clips": [vclip.0, aclip.0]})).unwrap();
        s.execute("clip.link", json!({"clips": [vclip.0, aclip.0]})).unwrap();
        s.execute("timeline.select", json!({"clips": [vclip.0]})).unwrap();
        s.execute("compositing.ensure", json!({"clip": vclip.0})).unwrap();
        s.execute("compositing.layer.add", json!({"clip": vclip.0, "kind": "solid", "color": [0.0, 0.0, 1.0, 1.0], "size": 0.5})).unwrap();
        assert!(s.execute("compositing.flatten", json!({"clip": vclip.0, "audioTracks": [2]})).is_err(), "A2 has no linked audio");
        assert!(s.flatten_jobs.is_empty());

        let out = dir.path().join("linked.mp4").to_string_lossy().into_owned();
        let flat = s.execute("compositing.flatten", json!({"clip": vclip.0, "path": out, "format": "h264", "wait": true})).unwrap();
        assert_eq!((flat["audio"].as_bool(), flat["audioTracks"].clone()), (Some(true), json!([1])), "{flat}");
        let media_item = ItemId(flat["media"].as_u64().unwrap());
        let media = s.project.item(media_item).and_then(|item| item.as_media()).expect("baked media");
        assert_eq!(media.info.audio_streams.len(), 1, "linked audio is baked into the clip media");
        let seq = s.project.sequence(outer).unwrap();
        let video = seq.find_item(vclip).unwrap().1;
        assert_eq!(video.item, media_item);
        let audio = seq.find_item(aclip).unwrap().1;
        assert_eq!(audio.item, media_item, "the linked audio clip plays the baked media");
        assert_eq!(audio.start, Tick::from_seconds_f64(0.5));
        assert_eq!(audio.duration, Tick::from_seconds_f64(1.0));
        assert_eq!(audio.source_in, Tick::ZERO);
        assert!(audio.effects.iter().all(|effect| effect.effect != "volume" || effect.enabled), "fresh intrinsic audio effects");
        assert!(std::path::Path::new(&out).exists());
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.compositing.contains_key(&vclip));
        assert_eq!(s.project.sequence(outer).unwrap().find_item(aclip).unwrap().1.item, ItemId(audio_item));

        let out2 = dir.path().join("linked-range.mp4").to_string_lossy().into_owned();
        let ranged = s
            .execute(
                "compositing.flatten",
                json!({"clip": vclip.0, "path": out2, "format": "h264", "startSeconds": 0.25, "durationSeconds": 0.5, "wait": true}),
            )
            .unwrap();
        assert_eq!(ranged["audio"], json!(true));
        assert_eq!(ranged["linkedTrimmed"].as_u64(), Some(1), "{ranged}");
        let media_item = ItemId(ranged["media"].as_u64().unwrap());
        let seq = s.project.sequence(outer).unwrap();
        let video = seq.find_item(vclip).unwrap().1;
        assert_eq!(video.start, Tick::from_seconds_f64(0.75));
        assert_eq!(video.duration, Tick::from_seconds_f64(0.5));
        let audio = seq.find_item(aclip).unwrap().1;
        assert_eq!(audio.item, media_item);
        assert_eq!((audio.start, audio.duration, audio.source_in), (Tick::from_seconds_f64(0.75), Tick::from_seconds_f64(0.5), Tick::ZERO));
        s.execute("edit.undo", json!({})).unwrap();

        let out3 = dir.path().join("linked-silent.mp4").to_string_lossy().into_owned();
        let silent = s
            .execute(
                "compositing.flatten",
                json!({"clip": vclip.0, "path": out3, "format": "h264", "startSeconds": 0.25, "durationSeconds": 0.5, "audio": false, "wait": true}),
            )
            .unwrap();
        assert_eq!((silent["audio"].as_bool(), silent["audioTracks"].clone()), (Some(false), json!([])));
        let seq = s.project.sequence(outer).unwrap();
        let audio = seq.find_item(aclip).unwrap().1;
        assert_eq!(audio.item, ItemId(audio_item), "audio:false keeps the original linked audio source");
        assert_eq!((audio.start, audio.duration, audio.source_in), (Tick::from_seconds_f64(0.75), Tick::from_seconds_f64(0.5), Tick::from_seconds_f64(0.25)));
        let media = s.project.item(ItemId(silent["media"].as_u64().unwrap())).and_then(|item| item.as_media()).expect("silent media");
        assert!(media.info.audio_streams.is_empty());
        s.execute("edit.undo", json!({})).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compositing_keys_move_and_delete_as_batches() {
        let mut s = Session::default();
        let created = s
            .execute("composition.create", json!({"name": "Batch Keys", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24, "background": "#0000FF"}))
            .unwrap();
        let comp = ItemId(created["item"].as_u64().unwrap());
        let solid =
            s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap()["id"]
                .as_u64()
                .unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": solid})).unwrap();
        let uid = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap();
        let half = TICKS_PER_SECOND / 2;
        for (seconds, value) in [(0.0, 100.0), (0.5, 50.0), (1.0, 0.0)] {
            s.execute("compositing.key.add", json!({"composition": comp.0, "layer": solid, "uid": uid, "time": seconds, "value": value})).unwrap();
        }
        let before = s.history.undo.len();
        let moved = s
            .execute(
                "compositing.key.moveMany",
                json!({"composition": comp.0, "layer": solid, "moves": [
                    {"uid": uid, "fromTicks": 0, "toTicks": TICKS_PER_SECOND / 4},
                    {"uid": uid, "fromTicks": half, "toTicks": TICKS_PER_SECOND * 3 / 4},
                ]}),
            )
            .unwrap();
        assert_eq!((moved["moved"].as_u64(), s.history.undo.len()), (Some(2), before + 1), "one undo step for the batch move");
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": solid})).unwrap();
        let times: Vec<i64> = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|key| key["time"].as_i64().unwrap())
            .collect();
        assert_eq!(times, vec![TICKS_PER_SECOND / 4, TICKS_PER_SECOND * 3 / 4, TICKS_PER_SECOND]);
        let removed = s
            .execute(
                "compositing.key.removeMany",
                json!({"composition": comp.0, "layer": solid, "keys": [
                    {"uid": uid, "timeTicks": TICKS_PER_SECOND / 4},
                    {"uid": uid, "timeTicks": TICKS_PER_SECOND},
                ]}),
            )
            .unwrap();
        assert_eq!(removed["removed"], json!(2));
        assert_eq!(s.history.undo.len(), before + 2, "one undo step for the batch delete");
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": solid})).unwrap();
        let remaining = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"].as_array().unwrap().len();
        assert_eq!(remaining, 1);
        s.execute("edit.undo", json!({})).unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": solid})).unwrap();
        assert_eq!(props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn compositing_keyframes_paste_with_curves_in_one_undo_step() {
        let mut s = Session::default();
        let created = s
            .execute("composition.create", json!({"name": "Paste Keys", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24, "background": "#0000FF"}))
            .unwrap();
        let comp = ItemId(created["item"].as_u64().unwrap());
        let solid =
            s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap()["id"]
                .as_u64()
                .unwrap();
        let before = s.history.undo.len();
        let pasted = s
            .execute(
                "compositing.key.paste",
                json!({
                    "composition": comp.0,
                    "layer": solid,
                    "keys": [
                        {"path": "transform/opacity", "time": 0, "value": 100.0, "outInterp": "Bezier", "outEase": [{"speed": 0.0, "influence": 0.4}]},
                        {"path": "transform/opacity", "time": TICKS_PER_SECOND, "value": 0.0, "inInterp": "Bezier"},
                    ],
                }),
            )
            .unwrap();
        assert_eq!(pasted["pasted"], json!(2));
        assert_eq!(s.history.undo.len(), before + 1, "one paste is one undo step");
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": solid})).unwrap();
        let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap();
        let keys = opacity["keyframes"].as_array().unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0]["outEase"][0]["influence"], json!(0.4));
        assert_eq!(keys[1]["inInterp"], json!("Bezier"));
        assert!(s.execute("compositing.key.paste", json!({"composition": comp.0, "layer": solid, "keys": []})).is_err());
        s.execute("edit.undo", json!({})).unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": solid})).unwrap();
        let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap();
        assert_eq!(opacity["keyframes"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn compositing_property_expressions_validate_render_and_clear() {
        let mut s = Session::default();
        let created = s
            .execute(
                "composition.create",
                json!({"name": "Expression Bake", "width": 64, "height": 36, "durationSeconds": 0.5, "fps": 24, "background": "#0000FF"}),
            )
            .unwrap();
        let comp = ItemId(created["item"].as_u64().unwrap());
        let solid =
            s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap()["id"]
                .as_u64()
                .unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": solid})).unwrap();
        let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap();
        let uid = opacity["uid"].as_u64().unwrap();
        let at = Tick::from_seconds_f64(0.25);
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": solid, "uid": uid, "value": 50.0})).unwrap();
        let expected = preview_composition_rgba8(&s, comp, at, 64, 36).unwrap();
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": solid, "uid": uid, "value": 0.0})).unwrap();
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": solid, "uid": uid, "expression": "value + time * 200"})).unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": solid})).unwrap();
        let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap();
        assert_eq!(opacity["expression"], json!("value + time * 200"));
        let evaluated = preview_composition_rgba8(&s, comp, at, 64, 36).unwrap();
        assert_eq!(evaluated, expected, "the expression renders like the static value at the same time");
        let validation = s
            .execute(
                "compositing.expression.validate",
                json!({"composition": comp.0, "layer": solid, "uid": uid, "expression": "value + time * 200", "time": 0.25}),
            )
            .unwrap();
        assert_eq!(validation["valid"], json!(true));
        assert_eq!(validation["value"], json!(50.0));
        let samples = validation["samples"].as_array().unwrap();
        assert_eq!(samples.len(), 5);
        assert_eq!(validation["durationSeconds"], json!(0.5));
        assert_eq!(samples[0]["value"], json!(0.0));
        assert_eq!(samples[4]["value"], json!(100.0));
        let presets = s.execute("compositing.expression.presets", json!({})).unwrap();
        let oscillate = presets["presets"].as_array().unwrap().iter().find(|preset| preset["id"] == json!("oscillate")).unwrap().clone();
        assert_eq!(oscillate["expression"], json!("value + sin(time * 2) * 10"));
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": solid, "uid": uid, "expression": oscillate["expression"]})).unwrap();
        assert!(
            s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": solid, "uid": uid, "expression": "value +"}),).is_err(),
            "invalid syntax is refused"
        );
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": solid, "uid": uid, "expression": null})).unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": solid})).unwrap();
        let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap();
        assert!(opacity["expression"].is_null());
    }

    #[test]
    fn compositing_expression_references_evaluate_recursively_and_reject_cycles() {
        let mut s = Session::default();
        let created = s
            .execute(
                "composition.create",
                json!({"name": "Expression Refs", "width": 64, "height": 36, "durationSeconds": 0.5, "fps": 24, "background": "#0000FF"}),
            )
            .unwrap();
        let comp = ItemId(created["item"].as_u64().unwrap());
        let red =
            s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap()["id"]
                .as_u64()
                .unwrap();
        let other =
            s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [0.0, 1.0, 0.0, 1.0], "size": 0.25})).unwrap()["id"]
                .as_u64()
                .unwrap();
        let status = s.execute("compositing.status", json!({"composition": comp.0})).unwrap();
        let name_of =
            |id: u64| status["layers"].as_array().unwrap().iter().find(|layer| layer["id"] == json!(id)).unwrap()["name"].as_str().unwrap().to_string();
        let (red_name, other_name) = (name_of(red), name_of(other));
        let uid_of = |s: &mut Session, layer: u64| {
            let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
            props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap()
        };
        let red_uid = uid_of(&mut s, red);
        let other_uid = uid_of(&mut s, other);
        let at = Tick::from_seconds_f64(0.25);
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": other, "uid": other_uid, "value": 30.0})).unwrap();
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": other, "uid": other_uid, "expression": "value * 2"})).unwrap();
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": red, "uid": red_uid, "value": 0.0})).unwrap();
        s.execute(
            "compositing.prop.set",
            json!({"composition": comp.0, "layer": red, "uid": red_uid, "expression": format!("layer(\"{other_name}\", \"transform/opacity\")")}),
        )
        .unwrap();
        let recursive = preview_composition_rgba8(&s, comp, at, 64, 36).unwrap();
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": red, "uid": red_uid, "expression": null})).unwrap();
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": red, "uid": red_uid, "value": 60.0})).unwrap();
        let expected = preview_composition_rgba8(&s, comp, at, 64, 36).unwrap();
        assert_eq!(recursive, expected, "a referenced layer expression evaluates recursively like the same static value");
        s.execute("compositing.prop.set", json!({"composition": comp.0, "layer": red, "uid": red_uid, "value": 0.0})).unwrap();
        s.execute(
            "compositing.prop.set",
            json!({"composition": comp.0, "layer": red, "uid": red_uid, "expression": format!("layer(\"{other_name}\", \"transform/opacity\")")}),
        )
        .unwrap();
        assert!(
            s.execute(
                "compositing.prop.set",
                json!({"composition": comp.0, "layer": red, "uid": red_uid, "expression": "layer(\"thisLayer\", \"transform/opacity\")"}),
            )
            .is_err(),
            "self references are refused"
        );
        assert!(
            s.execute(
                "compositing.prop.set",
                json!({"composition": comp.0, "layer": other, "uid": other_uid, "expression": format!("layer(\"{red_name}\", \"transform/opacity\")")}),
            )
            .is_err(),
            "reference cycles through existing expressions are refused"
        );
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": other})).unwrap();
        let other_expr = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(other_uid)).unwrap();
        assert_eq!(other_expr["expression"], json!("value * 2"), "a refused cycle keeps the previous expression");
    }

    fn graph_extras_fixture() -> (Session, ItemId, u64, u64, u64) {
        let mut s = Session::default();
        let created = s
            .execute(
                "composition.create",
                json!({"name": "Graph Extras", "width": 64, "height": 36, "durationSeconds": 1.0, "fps": 24, "background": "#000000"}),
            )
            .unwrap();
        let comp = ItemId(created["item"].as_u64().unwrap());
        let layer =
            s.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap()["id"]
                .as_u64()
                .unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
        let position = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/position").unwrap().clone();
        assert_eq!(position["spatial"], json!(true));
        let pos_uid = position["uid"].as_u64().unwrap();
        let opacity_uid = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap();
        for (time, value) in [(0.0, [10.0, 10.0]), (0.5, [50.0, 10.0]), (1.0, [50.0, 50.0])] {
            s.execute("compositing.key.add", json!({"composition": comp.0, "layer": layer, "uid": pos_uid, "time": time, "value": value})).unwrap();
        }
        (s, comp, layer, pos_uid, opacity_uid)
    }

    #[test]
    fn compositing_spatial_tangents_and_keyframe_options() {
        let (mut s, comp, layer, pos_uid, opacity_uid) = graph_extras_fixture();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
        let key0 = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(pos_uid)).unwrap()["keyframes"][0].clone();
        assert_eq!(key0["spatialAuto"], json!(true));
        assert!(key0["spatialHandleOut"][0].as_f64().unwrap().abs() > 1.0, "spatial motion-path handles are exposed: {key0}");
        s.execute(
            "compositing.key.spatial",
            json!({"composition": comp.0, "layer": layer, "uid": pos_uid, "time": 0.0, "side": "out", "vector": [0.0, 20.0], "continuous": true}),
        )
        .unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
        let key0 = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(pos_uid)).unwrap()["keyframes"][0].clone();
        assert_eq!(key0["spatialAuto"], json!(false));
        assert_eq!(key0["spatialContinuous"], json!(true));
        assert_eq!(key0["spatialOut"][1], json!(20.0));
        assert_eq!(key0["spatialIn"][1], json!(-20.0), "continuous tangents mirror the other side");
        assert!(
            s.execute(
                "compositing.key.spatial",
                json!({"composition": comp.0, "layer": layer, "uid": opacity_uid, "time": 0.0, "side": "out", "vector": [1.0, 0.0]}),
            )
            .is_err(),
            "non-spatial properties refuse spatial tangents"
        );
        s.execute("compositing.key.spatial", json!({"composition": comp.0, "layer": layer, "uid": pos_uid, "time": 0.0, "auto": true})).unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
        assert_eq!(props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(pos_uid)).unwrap()["keyframes"][0]["spatialAuto"], json!(true));
        let options = s
            .execute(
                "compositing.key.options",
                json!({"composition": comp.0, "layer": layer, "uid": pos_uid, "time": 0.0, "autoBezier": true, "continuous": true}),
            )
            .unwrap();
        assert_eq!(options["autoBezier"], json!(true));
        assert_eq!(options["continuous"], json!(true));
        s.execute("compositing.key.options", json!({"composition": comp.0, "layer": layer, "uid": pos_uid, "time": 0.5, "roving": true})).unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
        let keys = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(pos_uid)).unwrap()["keyframes"].as_array().unwrap().clone();
        assert_eq!(keys[0]["autoBezier"], json!(true));
        assert_eq!(keys[0]["continuous"], json!(true));
        assert_eq!(keys[1]["roving"], json!(true), "an interior key can rove");
        assert_eq!(keys[0]["roving"], json!(false));
        assert_eq!(keys[2]["roving"], json!(false));
    }

    #[test]
    fn compositing_time_remap_markers_and_work_area_commands() {
        let (mut s, comp, layer, _, _) = graph_extras_fixture();
        let animated =
            s.execute("compositing.timeRemap", json!({"composition": comp.0, "layer": layer, "enabled": true, "animate": true, "seconds": 0.0})).unwrap();
        assert_eq!(animated["keys"], json!(2));
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
        let remap = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "timeRemap").unwrap().clone();
        assert_eq!(remap["animated"], json!(true));
        s.execute("compositing.timeRemap", json!({"composition": comp.0, "layer": layer, "freeze": true, "time": 0.5})).unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
        let remap = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "timeRemap").unwrap().clone();
        assert_eq!(remap["animated"], json!(false));
        assert!((remap["value"].as_f64().unwrap() - 0.5).abs() < 1e-6, "freeze keeps the evaluated source time: {remap}");
        s.execute("compositing.timeRemap", json!({"composition": comp.0, "layer": layer, "enabled": false})).unwrap();
        let props = s.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
        assert!(!props["properties"].as_array().unwrap().iter().any(|p| p["path"] == "timeRemap"));

        let added = s.execute("compositing.marker.add", json!({"composition": comp.0, "layer": layer, "time": 0.5, "comment": "Beat"})).unwrap();
        assert_eq!(added["index"], json!(0));
        let added = s.execute("compositing.marker.add", json!({"composition": comp.0, "layer": layer, "time": 0.25, "protected": true})).unwrap();
        assert_eq!(added["index"], json!(0), "markers are sorted by time");
        let moved = s.execute("compositing.marker.set", json!({"composition": comp.0, "layer": layer, "index": 1, "time": 0.75, "comment": "Cue"})).unwrap();
        assert_eq!(moved["index"], json!(1));
        assert_eq!(moved["marker"]["comment"], json!("Cue"));
        let status = s.execute("compositing.status", json!({"composition": comp.0})).unwrap();
        let markers = status["layers"].as_array().unwrap().iter().find(|l| l["id"] == json!(layer)).unwrap()["markers"].as_array().unwrap().clone();
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0]["time"], json!(TICKS_PER_SECOND / 4));
        assert_eq!(markers[0]["protected"], json!(true));
        assert_eq!(markers[1]["time"], json!(TICKS_PER_SECOND * 3 / 4));
        let removed = s.execute("compositing.marker.remove", json!({"composition": comp.0, "layer": layer, "index": 0})).unwrap();
        assert_eq!(removed["markers"].as_array().map(Vec::len), Some(1));

        assert_eq!(s.execute("compositing.workArea", json!({"composition": comp.0})).unwrap()["startSeconds"], json!(0.0));
        s.execute("compositing.workArea", json!({"composition": comp.0, "startSeconds": 0.25, "endSeconds": 0.75})).unwrap();
        let area = s.execute("compositing.workArea", json!({"composition": comp.0})).unwrap();
        assert_eq!(area["startSeconds"], json!(0.25));
        assert_eq!(area["endSeconds"], json!(0.75));
        let status = s.execute("compositing.status", json!({"composition": comp.0})).unwrap();
        assert_eq!(status["workAreaStartSeconds"], json!(0.25));
        assert_eq!(status["workAreaEndSeconds"], json!(0.75));

        let added = s.execute("compositing.marker.add", json!({"composition": comp.0, "time": 0.25, "comment": "Comp Beat"})).unwrap();
        assert_eq!(added["index"], json!(0), "omitting `layer` edits composition markers");
        let edited = s.execute("compositing.marker.set", json!({"composition": comp.0, "index": 0, "time": 0.6, "comment": "Edited"})).unwrap();
        assert_eq!(edited["marker"]["comment"], json!("Edited"));
        let settings = s.execute("composition.settings", json!({"item": comp.0})).unwrap();
        let markers = settings["settings"]["markers"].as_array().unwrap().clone();
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0]["comment"], json!("Edited"));
        assert_eq!(markers[0]["time"], json!(TICKS_PER_SECOND * 3 / 5));
        s.execute("compositing.marker.remove", json!({"composition": comp.0, "index": 0})).unwrap();
        let settings = s.execute("composition.settings", json!({"item": comp.0})).unwrap();
        assert!(settings["settings"]["markers"].as_array().unwrap().is_empty());
    }

    #[test]
    fn compositing_project_expression_presets_rename_move_and_transfer() {
        let mut first = Session::default();
        let created = first
            .execute(
                "composition.create",
                json!({"name": "Preset Source", "width": 64, "height": 36, "durationSeconds": 1.0, "fps": 24, "background": "#000000"}),
            )
            .unwrap();
        let comp = ItemId(created["item"].as_u64().unwrap());
        let layer =
            first.execute("compositing.layer.add", json!({"composition": comp.0, "kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap()["id"]
                .as_u64()
                .unwrap();
        let props = first.execute("compositing.properties", json!({"composition": comp.0, "layer": layer})).unwrap();
        let uid = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap();
        for (name, expression) in [("One", "value + 1"), ("Two", "value + time * 10")] {
            first
                .execute("compositing.expressionPreset.add", json!({"composition": comp.0, "layer": layer, "uid": uid, "name": name, "expression": expression}))
                .unwrap();
        }
        first.execute("compositing.expressionPreset.rename", json!({"name": "One", "newName": "Three"})).unwrap();
        assert!(first.execute("compositing.expressionPreset.rename", json!({"name": "Three", "newName": "Two"})).is_err(), "rename refuses a duplicate name");
        let moved = first.execute("compositing.expressionPreset.move", json!({"name": "Two", "to": 0})).unwrap();
        assert_eq!(moved["to"], json!(0));
        let exported = first.execute("compositing.expressionPreset.export", json!({})).unwrap();
        let presets = exported["presets"].as_array().unwrap().clone();
        assert_eq!(presets.iter().map(|p| p["name"].as_str().unwrap()).collect::<Vec<_>>(), vec!["Two", "Three"]);
        let one = first.execute("compositing.expressionPreset.export", json!({"names": ["Three"]})).unwrap();
        assert_eq!(one["presets"].as_array().map(Vec::len), Some(1));

        let mut second = Session::default();
        let created = second
            .execute(
                "composition.create",
                json!({"name": "Preset Target", "width": 64, "height": 36, "durationSeconds": 1.0, "fps": 24, "background": "#000000"}),
            )
            .unwrap();
        let target_comp = ItemId(created["item"].as_u64().unwrap());
        let imported = second.execute("compositing.expressionPreset.import", json!({"presets": presets})).unwrap();
        assert_eq!(imported["imported"], json!(2));
        assert!(second.execute("compositing.expressionPreset.import", json!({"presets": [{"name": "Bad", "expression": "value +"}]})).is_err());
        let skipped = second.execute("compositing.expressionPreset.import", json!({"presets": presets, "replace": false})).unwrap();
        assert_eq!((skipped["skipped"].as_u64(), skipped["updated"].as_u64()), (Some(2), Some(0)));
        let listed = second.execute("compositing.expression.presets", json!({})).unwrap();
        assert_eq!(listed["custom"].as_array().map(Vec::len), Some(2));
        let target_layer = second
            .execute("compositing.layer.add", json!({"composition": target_comp.0, "kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5}))
            .unwrap()["id"]
            .as_u64()
            .unwrap();
        let props = second.execute("compositing.properties", json!({"composition": target_comp.0, "layer": target_layer})).unwrap();
        let target_uid = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap();
        second
            .execute(
                "compositing.prop.set",
                json!({"composition": target_comp.0, "layer": target_layer, "uid": target_uid, "expression": listed["custom"][0]["expression"]}),
            )
            .unwrap();
        assert_eq!(listed["custom"][0]["name"], json!("Two"));
    }

    #[test]
    fn compositing_mask_tracking_follows_a_standalone_composition() {
        let (mut s, _clip) = track_session();
        let media_item = s.project.sequence(s.state.active_sequence.unwrap()).unwrap().video_tracks[0].items[0].item;
        let created = s
            .execute(
                "composition.create",
                json!({"name": "Roto Composition", "width": 320, "height": 240, "durationSeconds": 1.0, "fps": 24, "background": "#000000"}),
            )
            .unwrap();
        let comp = ItemId(created["item"].as_u64().unwrap());
        let layer = s
            .execute(
                "compositing.layer.add",
                json!({"composition": comp.0, "kind": "media", "sourceItem": media_item.0, "width": 320, "height": 240, "durationSeconds": 2.0}),
            )
            .unwrap()["id"]
            .as_u64()
            .unwrap();
        let rate = FrameRate::FPS_24;
        let center = track_truth(5.0).apply(Vec2::ZERO);
        let inverse = track_truth(5.0).inverse().unwrap();
        let world_points: Vec<Vec2> = (0..8)
            .map(|i| {
                let angle = std::f64::consts::TAU * f64::from(i) / 8.0;
                Vec2::new(center.x + 38.0 * angle.cos(), center.y + 38.0 * angle.sin())
            })
            .collect();
        let object_points: Vec<Vec2> = world_points.iter().map(|point| inverse.apply(*point)).collect();
        let vertices: Vec<Value> = world_points.iter().map(|point| json!([point.x, point.y])).collect();
        let mask = s.execute("compositing.mask.add", json!({"composition": comp.0, "layer": layer, "kind": "path", "vertices": vertices})).unwrap();
        let uid = mask["uid"].as_u64().unwrap();
        let result = s
            .execute(
                "compositing.mask.track",
                json!({"composition": comp.0, "layer": layer, "uid": uid, "startSeconds": 5.0 / 24.0, "endSeconds": 13.0 / 24.0, "method": "positionScaleRotation", "wait": true}),
            )
            .unwrap();
        assert_eq!(result["frames"], json!(8), "{result}");
        assert!(s.compositing_mask_jobs.is_empty(), "synchronous tracking settles its job");
        let listed = s.execute("compositing.mask.list", json!({"composition": comp.0, "layer": layer})).unwrap();
        assert_eq!(listed["masks"][0]["pathKeys"], json!(9), "one key per frame of range 5..=13");
        let doc = composition_document_for(&s.project, comp).unwrap();
        let mut worst = 0.0_f64;
        for frame in [5i64, 9, 13] {
            let path = filmcraft_compositing::mask_path_at(doc, layer, uid, rate.tick_of(frame)).unwrap();
            for (vertex, object) in path["vertices"].as_array().unwrap().iter().zip(&object_points) {
                let expected = track_truth(frame as f64).apply(*object);
                let x = vertex[0].as_f64().unwrap();
                let y = vertex[1].as_f64().unwrap();
                worst = worst.max((x - expected.x).hypot(y - expected.y));
            }
        }
        assert!(worst < 3.0, "tracked mask follows the rendered composition (max error {worst:.3} px)");
    }

    fn track_texture(u: f64, v: f64) -> f64 {
        let s = (u * 0.21).sin() * (v * 0.17).cos() + 0.5 * ((u + v) * 0.43).sin() + 0.35 * ((u * 0.9 - v * 0.6).sin() * (v * 0.75).cos());
        let (iu, iv) = ((u / 6.0).floor() as i64, (v / 6.0).floor() as i64);
        let mut x = (iu.wrapping_mul(73_856_093) ^ iv.wrapping_mul(19_349_663)) as u64;
        x ^= x >> 13;
        x = x.wrapping_mul(0x5bd1_e995);
        let h = (x >> 40) as f64 / (1u64 << 24) as f64;
        (0.5 + 0.22 * s + 0.12 * h).clamp(0.0, 1.0)
    }

    fn track_truth(k: f64) -> Affine {
        Affine::motion(Vec2::new(120.0 + 3.0 * k, 110.0 + 1.2 * k), Vec2::new(1.0 + 0.01 * k, 1.0 + 0.01 * k), 1.5 * k, Vec2::ZERO)
    }

    struct TrackMoving {
        info: filmcraft_media::MediaInfo,
    }

    impl filmcraft_media::MediaSource for TrackMoving {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }
        fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            let rate = FrameRate::FPS_24;
            let k = rate.frame_at(req.time) as f64;
            let inv = track_truth(k).inverse().unwrap();
            let (w, h) = (320usize, 240usize);
            let mut px = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let mut acc = 0.0;
                    for (ox, oy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                        let p = Vec2::new(x as f64 + ox, y as f64 + oy);
                        let o = inv.apply(p);
                        acc +=
                            if o.length() < 70.0 { track_texture(o.x + 200.0, o.y + 300.0) } else { 0.25 + 0.1 * track_texture(p.x * 0.5 + 900.0, p.y * 0.5) };
                    }
                    let v = (acc / 4.0 * 255.0).round() as u8;
                    px[(y * w + x) * 4..][..4].copy_from_slice(&[v, v, v, 255]);
                }
            }
            Ok(Arc::new(filmcraft_frame::VideoFrame::rgba8(w as u32, h as u32, px)))
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, 2, frames))
        }
    }

    fn track_session() -> (Session, ClipId) {
        use filmcraft_media::MediaSource;
        let rate = FrameRate::FPS_24;
        let g = filmcraft_media::generators::GeneratorSource::new(
            filmcraft_media::Generator::ColorMatte { color: [0.5, 0.5, 0.5, 1.0] },
            320,
            240,
            rate,
            rate.tick_of(48),
        );
        let info = g.info().clone();
        let mut p = Project::new("track");
        let item = p.add_item(
            "moving",
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
                info: info.clone(),
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: None,
                last_read: None,
            })),
            None,
        );
        let seq = p.new_sequence("s", filmcraft_project::SequenceSettings { width: 320, height: 240, frame_rate: rate, ..Default::default() }, 1, 0, None);
        let ti = p
            .make_track_item(item, filmcraft_project::TrackKind::Video, Tick::ZERO, filmcraft_time::TimeRange::new(Tick::ZERO, rate.tick_of(48)), rate)
            .unwrap();
        let clip = ti.id;
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
        let mut s = Session { project: Arc::new(p), ..Default::default() };
        s.state.active_sequence = Some(seq);
        s.state.selection = vec![clip];
        s.media.insert(item, Arc::new(TrackMoving { info }));
        (s, clip)
    }

    #[test]
    fn compositing_mask_tracking_writes_path_keys_over_a_timeline_range() {
        let (mut s, clip) = track_session();
        let rate = FrameRate::FPS_24;
        s.set_playhead(rate.tick_of(10));
        s.execute("compositing.ensure", json!({"clip": clip.0})).unwrap();
        let layer = s.execute("compositing.layer.add", json!({"clip": clip.0, "kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"]
            .as_u64()
            .unwrap();
        let center = track_truth(10.0).apply(Vec2::ZERO);
        let inverse = track_truth(10.0).inverse().unwrap();
        let world_points: Vec<Vec2> = (0..8)
            .map(|i| {
                let angle = std::f64::consts::TAU * f64::from(i) / 8.0;
                Vec2::new(center.x + 45.0 * angle.cos(), center.y + 45.0 * angle.sin())
            })
            .collect();
        let object_points: Vec<Vec2> = world_points.iter().map(|p| inverse.apply(*p)).collect();
        let vertices: Vec<Value> = world_points.iter().map(|p| json!([p.x, p.y])).collect();
        let mask = s.execute("compositing.mask.add", json!({"clip": clip.0, "layer": layer, "kind": "path", "vertices": vertices})).unwrap();
        let uid = mask["uid"].as_u64().unwrap();
        let start = 10.0 / 24.0;
        let end = 22.0 / 24.0;
        let result = s
            .execute("compositing.mask.track", json!({"clip": clip.0, "layer": layer, "uid": uid, "startSeconds": start, "endSeconds": end, "wait": true}))
            .unwrap();
        assert_eq!(result["frames"], json!(12), "{result}");
        assert!(s.compositing_mask_jobs.is_empty(), "synchronous tracking settles its job");
        let listed = s.execute("compositing.mask.list", json!({"clip": clip.0, "layer": layer})).unwrap();
        assert_eq!(listed["masks"][0]["pathKeys"], json!(13), "one key per frame of range 10..=22");
        let doc = s.project.compositing.get(&clip).unwrap();
        let mut worst = 0.0_f64;
        for f in [10i64, 14, 18, 22] {
            let path = filmcraft_compositing::mask_path_at(doc, layer, uid, rate.tick_of(f)).unwrap();
            let tracked = path["vertices"].as_array().unwrap();
            for (vertex, object) in tracked.iter().zip(&object_points) {
                let expected = track_truth(f as f64).apply(*object);
                let x = vertex[0].as_f64().unwrap();
                let y = vertex[1].as_f64().unwrap();
                worst = worst.max((x - expected.x).hypot(y - expected.y));
            }
        }
        assert!(worst < 1.5, "tracked mask follows the moving source (max error {worst:.3} px)");
    }
}
