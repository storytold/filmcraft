//! Layer compositing for FilmCraft clips.
//!
//! A clip's compositing document is a small [`effectcraft_project::Project`] with one composition
//! (item [`COMP_ITEM`]) whose bottom layer is the clip's own picture (footage item
//! [`SOURCE_ITEM`]) and additional solid, text, shape and adjustment layers above it. The
//! document is stored as JSON in `filmcraft_project::Project::compositing`, edited by engine
//! commands through this bridge, and rendered by `filmcraft-render` at the clip's timeline time.
//! The vendor crates are EffectCraft's compositor (see `docs/compositing.md`).

use std::sync::Arc;

use effectcraft_color::{BlendMode, Label};
use effectcraft_keyframe::{Ease, FeatherPoint, Interp, Justify, Keyframe, ShapePath, TextDoc, Value as KV};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::essential::{self, ControlType, EgControl, EgKind, EssentialGraphics};
use effectcraft_project::tracking::{self as tracking_tree, TrackKind, TrackerSettings};
use effectcraft_project::{
    Comp, Footage, FootageKind, GroupKind, Guide, Item, ItemId, ItemKind, Layer, LayerId, LayerSource, LightKind, MaskMode, MatteKind, Project, Resolution,
    Solid, TrackMatte,
};
use effectcraft_raster::{Image as RasterImage, resample};
use effectcraft_render::{Backend, FootageSource, RenderOpts, Renderer};
use effectcraft_time::Tick;
use filmcraft_color::{linear_to_srgb, srgb_to_linear};

mod expression;
pub use expression::{
    EXPRESSION_PRESETS, ExpressionCompletion, ExpressionPreset, MAX_EXPRESSION_CHARS, complete_expression, preset_expression, validate_expression,
    validate_expression_syntax,
};
use serde_json::{Value, json};

/// The single composition item every clip compositing document contains.
pub const COMP_ITEM: ItemId = ItemId(1);
/// The footage item standing for the FilmCraft clip's own picture.
pub const SOURCE_ITEM: ItemId = ItemId(2);
/// Synthetic EffectCraft item ids of FilmCraft project items used as nested composition/media layers.
pub const EXTERNAL_ITEM_BASE: u64 = 1 << 60;

/// One frame rendered by the host for a nested composition or media layer (linear premultiplied RGBA).
pub struct ExternalFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<f32>,
}

/// Host resolver for external FilmCraft items referenced by a compositing document.
pub trait ExternalSource: Sync {
    fn frame(&self, item: u64, time: Tick, width: u32, height: u32) -> Option<ExternalFrame>;
    /// A frame for a native EffectCraft footage item stored in the document (by its recorded
    /// path), resolved by the host when a linked `.ecproj` project references media files.
    fn footage(&self, _path: &str, _time: Tick, _width: u32, _height: u32) -> Option<ExternalFrame> {
        None
    }
}

fn parse_doc(doc: &Value) -> Result<Project, String> {
    serde_json::from_value::<Project>(doc.clone()).map_err(|e| format!("invalid compositing document: {e}"))
}

fn store_doc(project: &Project) -> Result<Value, String> {
    serde_json::to_value(project).map_err(|e| format!("could not serialize compositing document: {e}"))
}

/// One composition listed by an EffectCraft project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectCraftComposition {
    /// Composition item id in the external `.ecproj`.
    pub id: u64,
    pub name: String,
}

/// A linked EffectCraft `.ecproj` project imported into a FilmCraft composition: the normalized
/// document (active comp at [`COMP_ITEM`]) and the active comp's metadata.
pub struct ImportedEffectCraft {
    pub document: Value,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration_seconds: f64,
    pub background: [u8; 4],
    pub saved_by: Option<String>,
    pub notes: Vec<String>,
    /// Absolute footage path in the document → relative path in the `.ecproj`.
    pub paths: std::collections::BTreeMap<String, String>,
    /// Active composition item id in the external file before FilmCraft's normalization.
    pub active_comp: u64,
    /// Open composition ids from the external file's saved view.
    pub open_comps: Vec<u64>,
    /// Every composition in the external file, with its original id and name.
    pub comps: Vec<EffectCraftComposition>,
}

fn normalize_active_comp(project: &mut Project, active: ItemId) {
    if active == COMP_ITEM {
        return;
    }
    let has_one = project.items.contains_key(&COMP_ITEM);
    let remap = |id: ItemId| -> ItemId {
        if id == active {
            COMP_ITEM
        } else if has_one && id == COMP_ITEM {
            active
        } else {
            id
        }
    };
    let old = std::mem::take(&mut project.items);
    for (id, mut item) in old {
        let new_id = remap(id);
        item.id = new_id;
        item.parent = item.parent.map(remap);
        if let ItemKind::Comp(comp) = &mut item.kind {
            let comp = Arc::make_mut(comp);
            for layer in comp.layers.iter_mut() {
                layer.source = match &layer.source {
                    LayerSource::Footage { item } => LayerSource::Footage { item: remap(*item) },
                    LayerSource::Comp { item } => LayerSource::Comp { item: remap(*item) },
                    LayerSource::Solid { item } => LayerSource::Solid { item: remap(*item) },
                    LayerSource::Model { item } => LayerSource::Model { item: remap(*item) },
                    other => other.clone(),
                };
            }
        }
        project.items.insert(new_id, item);
    }
    for entry in &mut project.render_queue {
        entry.comp = remap(entry.comp);
    }
}

/// Parse an EffectCraft `.ecproj` project file into a compositing document. The active comp from
/// the file's saved view (else the first comp) is normalized to [`COMP_ITEM`]; relative footage
/// paths are resolved beside `base_dir` when the files exist.
pub fn import_effectcraft_project(text: &str, base_dir: Option<&std::path::Path>) -> Result<ImportedEffectCraft, String> {
    import_effectcraft_project_for_comp(text, base_dir, None)
}

/// Like [`import_effectcraft_project`], choosing `wanted_comp` (an external composition id) as
/// the active composition instead of the file's saved active comp. `None` follows the saved view.
pub fn import_effectcraft_project_for_comp(text: &str, base_dir: Option<&std::path::Path>, wanted_comp: Option<u64>) -> Result<ImportedEffectCraft, String> {
    let (mut project, notes) = Project::from_json_repaired(text).map_err(|e| e.to_string())?;
    let view = effectcraft_project::saved_view(text);
    let comps: Vec<EffectCraftComposition> =
        project.comps().map(|(id, _)| EffectCraftComposition { id: id.0, name: project.item(*id).map(|item| item.name.clone()).unwrap_or_default() }).collect();
    let active = match wanted_comp {
        Some(id) => {
            let wanted = ItemId(id);
            if project.comp(wanted).is_none() {
                return Err(format!("the EffectCraft project has no composition {id}"));
            }
            wanted
        }
        None => view
            .active_comp
            .filter(|id| project.comp(*id).is_some())
            .or_else(|| view.open_comps.iter().copied().find(|id| project.comp(*id).is_some()))
            .or_else(|| project.comps().next().map(|(id, _)| *id))
            .ok_or_else(|| "the EffectCraft project contains no composition".to_string())?,
    };
    let open_comps: Vec<u64> = view.open_comps.iter().map(|id| id.0).collect();
    let name = project.item(active).map(|item| item.name.clone()).unwrap_or_else(|| "EffectCraft Project".into());
    let (width, height, fps, duration_seconds, background) = {
        let comp = project.comp(active).ok_or_else(|| "the active EffectCraft composition is missing".to_string())?;
        let bg = comp.background.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
        (comp.width, comp.height, comp.frame_rate.as_f64(), comp.duration.seconds().max(0.1), [bg[0], bg[1], bg[2], 255])
    };
    let mut paths = std::collections::BTreeMap::new();
    if let Some(base) = base_dir {
        for item in project.items.values_mut() {
            if let ItemKind::Footage(footage) = &mut item.kind
                && !footage.path.is_empty()
                && std::path::Path::new(&footage.path).is_relative()
            {
                let candidate = base.join(&footage.path);
                if candidate.exists() {
                    let absolute = candidate.to_string_lossy().to_string();
                    let relative = std::mem::replace(&mut footage.path, absolute.clone());
                    paths.insert(absolute, relative);
                }
            }
        }
    }
    let saved_by = effectcraft_project::saved_by(text);
    normalize_active_comp(&mut project, active);
    Ok(ImportedEffectCraft {
        document: store_doc(&project)?,
        name,
        width,
        height,
        fps,
        duration_seconds,
        background,
        saved_by,
        notes,
        paths,
        active_comp: active.0,
        open_comps,
        comps,
    })
}

/// Serialize a compositing document as an EffectCraft `.ecproj` file (active comp at
/// [`COMP_ITEM`]) for writing back to a linked project file. Footage paths recorded in `paths`
/// are written with the relative spelling the external project used.
pub fn export_effectcraft_project(
    doc: &Value,
    paths: &std::collections::BTreeMap<String, String>,
    active_comp: Option<u64>,
    open_comps: &[u64],
) -> Result<String, String> {
    let mut project = parse_doc(doc)?;
    if !paths.is_empty() {
        for item in project.items.values_mut() {
            if let ItemKind::Footage(footage) = &mut item.kind
                && let Some(relative) = paths.get(&footage.path)
            {
                footage.path = relative.clone();
            }
        }
    }
    // Undo FilmCraft's import normalization so the external ids and active comp stay those of the
    // source project; older links without saved ids fall back to item 1.
    if let Some(id) = active_comp.filter(|id| *id > 0) {
        normalize_active_comp(&mut project, ItemId(id));
    }
    let active = active_comp
        .map(ItemId)
        .filter(|id| project.comp(*id).is_some())
        .or_else(|| project.comp(COMP_ITEM).map(|_| COMP_ITEM))
        .or_else(|| project.comps().next().map(|(id, _)| *id))
        .ok_or_else(|| "compositing comp is missing".to_string())?;
    let mut open: Vec<ItemId> = open_comps.iter().copied().filter(|id| project.comp(ItemId(*id)).is_some()).map(ItemId).collect();
    if open.is_empty() {
        open.push(active);
    }
    let view = effectcraft_project::SavedView { active_comp: Some(active), open_comps: open, ..Default::default() };
    project.to_file_json_with_view(&view, false).map_err(|e| e.to_string())
}

/// A new empty compositing document for a clip: a transparent comp with the clip's own picture as
/// its bottom `Source` layer.
pub fn default_document(width: u32, height: u32, rate: filmcraft_time::FrameRate, duration: Tick) -> Result<Value, String> {
    let width = width.clamp(2, 30_000);
    let height = height.clamp(2, 30_000);
    let mut project = Project::default();
    // Full float pipeline: FilmCraft's compositor speaks linear f32, so keep the 8-bit quantizer
    // out of the layer stack and convert at the bridge.
    project.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    project.settings.working_space = None;
    project.settings.output_space = None;
    project.settings.linearize = false;
    project.settings.blend_linear = false;
    let comp = Comp::new(width, height, rate, duration.max(Tick::from_seconds_f64(1.0)));
    project.add_item("Clip Composition", Label::Sandstone, None, ItemKind::Comp(Arc::new(comp)));
    let footage = Footage {
        path: "filmcraft-clip".into(),
        kind: FootageKind::Video,
        width,
        height,
        pixel_aspect: 1.0,
        frame_rate: rate,
        duration,
        has_video: true,
        has_audio: false,
        ..Default::default()
    };
    project.add_item("Clip Source", Label::Aqua, None, ItemKind::Footage(footage));
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp was not created".to_string())?.clone();
    let layer = build::layer(&mut project, &comp, "Source", LayerSource::Footage { item: SOURCE_ITEM }, (width, height), None);
    project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp vanished".to_string())?.layers.push(layer);
    store_doc(&project)
}

/// Change a composition document's own duration (standalone composition items): the comp's
/// duration and every layer whose Out point was the old composition end follow the new duration;
/// layers trimmed shorter keep their out point. Returns whether anything changed.
pub fn set_duration(doc: &mut Value, duration: Tick) -> Result<bool, String> {
    if duration <= Tick::ZERO {
        return Err("composition duration must be positive".into());
    }
    let mut project = parse_doc(doc)?;
    let Some(comp) = project.comp_mut(COMP_ITEM) else {
        return Err("compositing comp is missing".into());
    };
    let old = comp.duration;
    if old == duration {
        return Ok(false);
    }
    comp.duration = duration;
    if comp.work_area == (Tick::ZERO, old) {
        comp.work_area = (Tick::ZERO, duration);
    }
    for layer in comp.layers.iter_mut() {
        if layer.out_point == old {
            layer.out_point = duration;
        }
    }
    *doc = store_doc(&project)?;
    Ok(true)
}

/// The layers of a compositing document, top first, with their effects (for panels and commands).
pub fn layers(doc: &Value) -> Result<Vec<Value>, String> {
    let project = parse_doc(doc)?;
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    Ok(comp.layers.iter().map(layer_info).collect())
}

fn layer_kind(layer: &Layer) -> &'static str {
    if layer.comment.starts_with("filmcraft:composition:") {
        return "composition";
    }
    if layer.comment.starts_with("filmcraft:media:") {
        return "media";
    }
    match &layer.source {
        LayerSource::Footage { item } if *item == SOURCE_ITEM => "source",
        LayerSource::Footage { .. } => "footage",
        LayerSource::Solid { .. } if layer.switches.adjustment => "adjustment",
        LayerSource::Solid { .. } => "solid",
        LayerSource::Text => "text",
        LayerSource::Shape => "shape",
        LayerSource::Comp { .. } => "composition",
        LayerSource::Null => "null",
        LayerSource::Camera => "camera",
        LayerSource::Light { .. } => "light",
        LayerSource::Model { .. } => "model",
        LayerSource::Primitive { .. } => "primitive",
    }
}

fn layer_info(layer: &Layer) -> Value {
    let effects: Vec<Value> = layer
        .props
        .sub("effects")
        .map(|g| {
            g.groups()
                .enumerate()
                .filter_map(|(i, fx)| {
                    let GroupKind::Effect { effect } = &fx.kind else { return None };
                    let spec = effectcraft_effects::find(effect);
                    Some(json!({
                        "index": i + 1,
                        "uid": fx.uid,
                        "id": effect,
                        "name": spec.map(|s| s.name).unwrap_or(fx.name.as_str()),
                        "enabled": fx.enabled,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "id": layer.id.0,
        "name": layer.name,
        "kind": layer_kind(layer),
        "visible": layer.switches.video,
        "solo": layer.switches.solo,
        "shy": layer.switches.shy,
        "locked": layer.switches.locked,
        "adjustment": layer.switches.adjustment,
        "threeD": layer.switches.three_d,
        "lightKind": match &layer.source {
            LayerSource::Light { kind } => json!(kind.label()),
            _ => Value::Null,
        },
        "is3D": layer.is_3d(),
        "sourceItem": layer.comment.rsplit(':').next().and_then(|v| v.parse::<u64>().ok()),
        "blend": layer.blend_mode.label(),
        "parent": layer.parent.map(|id| id.0),
        "matte": layer.track_matte.map(|m| json!({"layer": m.layer.0, "kind": m.kind.label()})).unwrap_or(Value::Null),
        "startTime": layer.start_time.0,
        "inPoint": layer.in_point.0,
        "outPoint": layer.out_point.0,
        "stretch": layer.stretch,
        "effects": effects,
        "markers": layer_markers_json(&layer.markers),
    })
}

fn marker_json(m: &effectcraft_project::Marker) -> Value {
    json!({
        "time": m.time.0,
        "duration": m.duration.0,
        "comment": m.comment,
        "protected": m.protected,
        "chapter": m.chapter,
        "url": m.url,
    })
}

fn layer_markers_json(markers: &[effectcraft_project::Marker]) -> Vec<Value> {
    markers.iter().map(marker_json).collect()
}

fn parse_matte_kind(text: &str) -> Option<MatteKind> {
    let key: String = text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
    Some(match key.as_str() {
        "alpha" | "alphamatte" => MatteKind::Alpha,
        "alphainverted" | "alphainvertedmatte" => MatteKind::AlphaInverted,
        "luma" | "lumamatte" => MatteKind::Luma,
        "lumainverted" | "lumainvertedmatte" => MatteKind::LumaInverted,
        _ => return None,
    })
}

/// The editable properties of a layer, flattened with their stable match paths (`transform/opacity`,
/// `effects/ec.blur.gaussian#1/blurriness`, …) and UI hints. Hidden parameters are left out.
pub fn properties(doc: &Value, layer_id: u64) -> Result<Vec<Value>, String> {
    let project = parse_doc(doc)?;
    let layer = find_layer(&project, layer_id)?;
    let mut out = Vec::new();
    layer.props.walk("", &mut |_uid_path, p| {
        if matches!(p.ui, effectcraft_project::ParamUi::Hidden) {
            return;
        }
        let path = layer.props.match_path_of(p.uid).unwrap_or_else(|| format!("@{}", p.uid));
        let keyframes: Vec<Value> = p
            .keys
            .iter()
            .enumerate()
            .map(|(index, k)| {
                let (handle_in, handle_out) = if p.spatial { effectcraft_keyframe::spatial_handles(&p.keys, index) } else { ([0.0; 3], [0.0; 3]) };
                json!({
                    "time": k.time.0,
                    "value": k.value.to_json(),
                    "inInterp": k.in_interp.label(),
                    "outInterp": k.out_interp.label(),
                    "eased": k.in_interp == Interp::Bezier || k.out_interp == Interp::Bezier,
                    "inEase": k.in_ease.iter().map(|e| json!({"speed": e.speed, "influence": e.influence})).collect::<Vec<_>>(),
                    "outEase": k.out_ease.iter().map(|e| json!({"speed": e.speed, "influence": e.influence})).collect::<Vec<_>>(),
                    "spatialIn": k.spatial_in,
                    "spatialOut": k.spatial_out,
                    "spatialHandleIn": handle_in,
                    "spatialHandleOut": handle_out,
                    "spatialAuto": k.spatial_auto,
                    "spatialContinuous": k.spatial_continuous,
                    "autoBezier": k.auto_bezier,
                    "continuous": k.continuous,
                    "roving": k.roving,
                    "muted": k.muted,
                })
            })
            .collect();
        let group =
            layer.props.name_path_of(p.uid).and_then(|human| human.rsplit_once('/').map(|(group, _)| group.to_string())).unwrap_or_else(|| p.name.clone());
        let effect_uid = layer.props.node_chain(p.uid).and_then(|chain| {
            let top = chain.first()?;
            if top.match_id() != "effects" {
                return None;
            }
            let group = chain.get(1)?.as_group()?;
            matches!(group.kind, GroupKind::Effect { .. }).then_some(group.uid)
        });
        out.push(json!({
            "uid": p.uid,
            "path": path,
            "name": p.name,
            "group": group,
            "spatial": p.spatial,
            "effectUid": effect_uid,
            "value": p.value.to_json(),
            "kind": p.value.kind_name(),
            "ui": p.ui,
            "animatable": !p.static_only,
            "animated": !p.keys.is_empty(),
            "keys": p.keys.len(),
            "keyframes": keyframes,
            "expression": p.expr.as_ref().filter(|e| e.enabled).map(|e| e.text.clone()),
        }));
    });
    Ok(out)
}

fn find_layer(project: &Project, layer_id: u64) -> Result<&Layer, String> {
    project.comp(COMP_ITEM).and_then(|c| c.layer(LayerId(layer_id))).ok_or_else(|| format!("no compositing layer {layer_id}"))
}

fn find_layer_mut(project: &mut Project, layer_id: u64) -> Result<&mut Layer, String> {
    project.comp_mut(COMP_ITEM).and_then(|c| c.layers.find_mut(|l| l.id == LayerId(layer_id))).ok_or_else(|| format!("no compositing layer {layer_id}"))
}

fn hex_or_rgba(params: &Value, key: &str, default: [f64; 4]) -> [f64; 4] {
    match params.get(key) {
        Some(Value::String(s)) => {
            if let Some(c) = effectcraft_color::Rgba::from_hex(s) {
                [f64::from(c.r), f64::from(c.g), f64::from(c.b), f64::from(c.a)]
            } else {
                default
            }
        }
        Some(Value::Array(a)) => {
            let g = |i: usize, d: f64| a.get(i).and_then(Value::as_f64).unwrap_or(d);
            [g(0, default[0]), g(1, default[1]), g(2, default[2]), g(3, default[3])]
        }
        _ => default,
    }
}

fn parse_light_kind(text: &str) -> Option<LightKind> {
    let key: String = text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
    LightKind::ALL.into_iter().find(|kind| kind.label().chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase() == key)
}

/// Add a layer on top of the stack. `kind` is `solid`, `adjustment`, `text`, `shape`, `camera`, `light` or `null`.
pub fn add_layer(doc: &mut Value, kind: &str, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?.clone();
    let (cw, ch) = (comp.width as f64, comp.height as f64);
    let default_name = match kind {
        "solid" => "Solid",
        "adjustment" => "Adjustment",
        "text" => "Text",
        "shape" => "Shape",
        "camera" => "Camera",
        "light" => "Light",
        "null" => "Null",
        _ => return Err(format!("unknown layer kind `{kind}` (solid, adjustment, text, shape, camera, light, null)")),
    };
    let name = params.get("name").and_then(Value::as_str).unwrap_or(default_name).to_string();
    let rgba = hex_or_rgba(params, "color", [1.0, 1.0, 1.0, 1.0]);
    let mut layer = match kind {
        "solid" | "adjustment" => {
            let adjustment = kind == "adjustment";
            let (sw, sh) = if adjustment {
                (comp.width, comp.height)
            } else {
                let frac = params.get("size").and_then(Value::as_f64).unwrap_or(0.5).clamp(0.02, 1.0);
                (((cw * frac).round() as u32).max(2), ((ch * frac).round() as u32).max(2))
            };
            let color = if adjustment { [0.0, 0.0, 0.0] } else { [rgba[0] as f32, rgba[1] as f32, rgba[2] as f32] };
            let item = project.add_item(
                &name,
                if adjustment { Label::Lavender } else { Label::Red },
                None,
                ItemKind::Solid(Solid { color, width: sw, height: sh, pixel_aspect: 1.0 }),
            );
            let mut layer = build::layer(&mut project, &comp, &name, LayerSource::Solid { item }, (sw, sh), None);
            layer.switches.adjustment = adjustment;
            if !adjustment && let Some(p) = layer.props.prop_mut("transform/opacity") {
                p.value = KV::Scalar(rgba[3].clamp(0.0, 1.0) * 100.0);
            }
            layer
        }
        "text" => {
            let mut layer = build::layer(&mut project, &comp, &name, LayerSource::Text, (comp.width, comp.height), None);
            let text = params.get("text").and_then(Value::as_str).unwrap_or("Text");
            let size = params.get("fontSize").and_then(Value::as_f64).unwrap_or((ch * 0.1).clamp(16.0, 240.0));
            let mut text_doc = TextDoc::default();
            text_doc.set_text(text);
            text_doc.size = size;
            text_doc.justify = Justify::Center;
            text_doc.fill = [rgba[0] as f32, rgba[1] as f32, rgba[2] as f32, rgba[3] as f32];
            if let Some(p) = layer.props.prop_mut("text/sourceText") {
                p.value = KV::Text(Box::new(text_doc));
            }
            layer.name_follows_text = Some(false);
            layer
        }
        "camera" => build::layer(&mut project, &comp, &name, LayerSource::Camera, (comp.width, comp.height), None),
        "light" => {
            let kind = match params.get("lightKind").or_else(|| params.get("lightType")).and_then(Value::as_str) {
                Some(text) => parse_light_kind(text).ok_or_else(|| format!("unknown light kind `{text}`"))?,
                None => LightKind::Point,
            };
            build::layer(&mut project, &comp, &name, LayerSource::Light { kind }, (comp.width, comp.height), None)
        }
        "null" => build::layer(&mut project, &comp, &name, LayerSource::Null, (100, 100), None),
        "shape" => {
            let mut layer = build::layer(&mut project, &comp, &name, LayerSource::Shape, (comp.width, comp.height), None);
            let mut next = project.next_id;
            let mut ids = Ids(&mut next);
            let rect = build::shape_rect(&mut ids, [cw * 0.3, ch * 0.3], [0.0, 0.0], 0.0);
            let fill = build::shape_fill(&mut ids, rgba);
            let group = build::shape_group(&mut ids, "Rectangle 1", vec![rect, fill]);
            project.next_id = next;
            if let Some(contents) = layer.props.sub_mut("contents") {
                contents.children.push(group.into());
            }
            layer
        }
        _ => return Err(format!("unknown layer kind `{kind}`")),
    };
    // Keep the generated layer id unique among the comp's layers (build allocates from next_id,
    // but an older document may have been edited by other tools).
    let mut next = project.next_id;
    let existing: std::collections::BTreeSet<u64> = comp.layers.iter().map(|l| l.id.0).collect();
    while existing.contains(&layer.id.0) || layer.id.0 == 0 {
        layer.id = LayerId(next);
        next += 1;
    }
    project.next_id = next;
    let info = layer_info(&layer);
    project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp vanished".to_string())?.layers.insert(0, layer);
    *doc = store_doc(&project)?;
    Ok(info)
}

/// Add a nested composition or media item as a footage-backed layer. The host resolves the item
/// id to pixels at render time; `params` carries `item` (FilmCraft id), `name`, `kind`
/// (`composition` or `media`), `width`, `height`, `fps` and `durationSeconds`.
pub fn add_external_layer(doc: &mut Value, params: &Value) -> Result<Value, String> {
    let filmcraft_id = params
        .get("sourceItem")
        .or_else(|| params.get("item"))
        .and_then(Value::as_u64)
        .ok_or_else(|| "missing `sourceItem` (FilmCraft item id)".to_string())?;
    if filmcraft_id == 0 || filmcraft_id >= EXTERNAL_ITEM_BASE {
        return Err("FilmCraft item id is out of range".into());
    }
    let kind = params.get("kind").and_then(Value::as_str).unwrap_or("media");
    if !matches!(kind, "composition" | "media") {
        return Err(format!("unknown external layer kind `{kind}` (composition or media)"));
    }
    let width = params.get("width").and_then(Value::as_u64).unwrap_or(1920).clamp(2, 30_000) as u32;
    let height = params.get("height").and_then(Value::as_u64).unwrap_or(1080).clamp(2, 30_000) as u32;
    let fps = params.get("fps").and_then(Value::as_f64).filter(|f| *f > 0.0).unwrap_or(30.0);
    let rate = filmcraft_time::FrameRate::from_f64(fps);
    let secs = params.get("durationSeconds").and_then(Value::as_f64).filter(|v| *v > 0.0).unwrap_or(5.0);
    let duration = Tick::from_seconds_f64(secs);
    let name = params.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).unwrap_or("Project Item").to_string();
    let mut project = parse_doc(doc)?;
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?.clone();
    let synthetic = ItemId(EXTERNAL_ITEM_BASE | filmcraft_id);
    let footage = Footage {
        path: format!("filmcraft:{kind}:{filmcraft_id}"),
        kind: FootageKind::Video,
        width,
        height,
        pixel_aspect: 1.0,
        frame_rate: rate,
        duration,
        has_video: true,
        has_audio: false,
        ..Default::default()
    };
    project.items.insert(
        synthetic,
        Item {
            id: synthetic,
            name: name.clone(),
            label: Label::Aqua,
            comment: format!("filmcraft:{kind}:{filmcraft_id}"),
            parent: None,
            kind: ItemKind::Footage(footage),
            proxy: None,
        },
    );
    let mut layer = build::layer(&mut project, &comp, &name, LayerSource::Footage { item: synthetic }, (width, height), Some(duration));
    layer.comment = format!("filmcraft:{kind}:{filmcraft_id}");
    let mut next = project.next_id;
    let existing: std::collections::BTreeSet<u64> = comp.layers.iter().map(|l| l.id.0).collect();
    while existing.contains(&next) || next == 0 {
        next = next.saturating_add(1);
    }
    if layer.id.0 == 0 || existing.contains(&layer.id.0) {
        layer.id = LayerId(next);
        project.next_id = next.saturating_add(1);
    }
    let info = layer_info(&layer);
    project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp vanished".to_string())?.layers.insert(0, layer);
    *doc = store_doc(&project)?;
    Ok(info)
}

/// FilmCraft project item ids referenced by nested composition/media layers of a document.
pub fn external_items(doc: &Value) -> Result<Vec<u64>, String> {
    let project = parse_doc(doc)?;
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let mut out = Vec::new();
    for layer in comp.layers.iter() {
        if let Some(id) = layer.comment.rsplit(':').next().and_then(|v| v.parse::<u64>().ok())
            && (layer.comment.starts_with("filmcraft:composition:") || layer.comment.starts_with("filmcraft:media:"))
        {
            out.push(id);
        }
    }
    Ok(out)
}

pub fn remove_layer(doc: &mut Value, layer_id: u64) -> Result<(), String> {
    let mut project = parse_doc(doc)?;
    let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let before = comp.layers.len();
    comp.layers.retain(|l| l.id != LayerId(layer_id));
    if comp.layers.len() == before {
        return Err(format!("no compositing layer {layer_id}"));
    }
    *doc = store_doc(&project)?;
    Ok(())
}

/// Rename a layer or edit its switches, blending mode, parent or track matte.
pub fn update_layer(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let valid: std::collections::BTreeSet<u64> =
        project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?.layers.iter().map(|l| l.id.0).collect();
    let layer = find_layer_mut(&mut project, layer_id)?;
    if let Some(name) = params.get("name").and_then(Value::as_str) {
        layer.name = name.to_string();
        if matches!(layer.source, LayerSource::Text) {
            layer.name_follows_text = Some(false);
        }
    }
    if let Some(v) = params.get("visible").and_then(Value::as_bool) {
        layer.switches.video = v;
    }
    if let Some(v) = params.get("solo").and_then(Value::as_bool) {
        layer.switches.solo = v;
    }
    if let Some(v) = params.get("shy").and_then(Value::as_bool) {
        layer.switches.shy = v;
    }
    if let Some(v) = params.get("locked").and_then(Value::as_bool) {
        layer.switches.locked = v;
    }
    if let Some(v) = params.get("adjustment").and_then(Value::as_bool) {
        layer.switches.adjustment = v;
    }
    if let Some(v) = params.get("threeD").or_else(|| params.get("three_d")).and_then(Value::as_bool) {
        layer.switches.three_d = v;
    }
    if let Some(text) = params.get("lightKind").or_else(|| params.get("lightType")).and_then(Value::as_str) {
        let kind = parse_light_kind(text).ok_or_else(|| format!("unknown light kind `{text}`"))?;
        if matches!(layer.source, LayerSource::Light { .. }) {
            layer.source = LayerSource::Light { kind };
        } else {
            return Err(format!("layer {} is not a light", layer.id.0));
        }
    }
    if let Some(blend) = params.get("blend").or_else(|| params.get("blendMode")) {
        let name = blend.as_str().ok_or_else(|| "`blend` must be a blend mode name".to_string())?;
        layer.blend_mode = BlendMode::from_name(name).ok_or_else(|| format!("unknown blend mode `{name}`"))?;
    }
    if let Some(parent) = params.get("parent") {
        layer.parent = match parent {
            Value::Null => None,
            Value::Number(n) => {
                let id = n.as_u64().ok_or_else(|| "`parent` must be a layer id or null".to_string())?;
                if id == layer.id.0 {
                    return Err("a layer cannot be its own parent".into());
                }
                if !valid.contains(&id) {
                    return Err(format!("no layer {id} to use as parent"));
                }
                Some(LayerId(id))
            }
            _ => return Err("`parent` must be a layer id or null".into()),
        };
    }
    let time_param = |key: &str| -> Result<Option<Tick>, String> {
        match params.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => n
                .as_f64()
                .filter(|v| v.is_finite())
                .map(Tick::from_seconds_f64)
                .filter(|t| *t >= Tick::ZERO)
                .map(Some)
                .ok_or_else(|| format!("`{key}` must be a non-negative time in seconds")),
            Some(_) => Err(format!("`{key}` must be a time in seconds")),
        }
    };
    if let Some(start) = time_param("startTime")? {
        layer.start_time = start;
    }
    if let Some(in_point) = time_param("inPoint")? {
        layer.in_point = in_point;
    }
    if let Some(out_point) = time_param("outPoint")? {
        layer.out_point = out_point;
    }
    if let Some(stretch) = params.get("stretch").or_else(|| params.get("timeStretch")) {
        let value = stretch.as_f64().filter(|v| v.is_finite()).ok_or_else(|| "`stretch` must be a finite percent".to_string())?;
        if value == 0.0 || value.abs() < 1.0 || value.abs() > 9900.0 {
            return Err("`stretch` must be a non-zero percent between -9900 and 9900".into());
        }
        layer.stretch = value;
    }
    if layer.out_point < layer.in_point {
        return Err("a layer's out point cannot be before its in point".into());
    }
    if let Some(matte) = params.get("trackMatte").or_else(|| params.get("matte")) {
        if matte.is_null() {
            layer.track_matte = None;
        } else {
            let obj = matte.as_object().ok_or_else(|| "`trackMatte` must be null or {layer, kind}".to_string())?;
            let id = obj.get("layer").and_then(Value::as_u64).ok_or_else(|| "`trackMatte` needs a `layer`".to_string())?;
            if id == layer.id.0 {
                return Err("a layer cannot use itself as its matte".into());
            }
            if !valid.contains(&id) {
                return Err(format!("no layer {id} to use as matte"));
            }
            let kind = match obj.get("kind").and_then(Value::as_str) {
                Some(text) => parse_matte_kind(text).ok_or_else(|| format!("unknown matte kind `{text}`"))?,
                None => MatteKind::Alpha,
            };
            layer.track_matte = Some(TrackMatte { layer: LayerId(id), kind });
        }
    }
    let info = layer_info(layer);
    *doc = store_doc(&project)?;
    Ok(info)
}

/// Duplicate a layer just above the original, with a fresh layer id. The copy shares its solid,
/// footage or shape content and starts with its own effect/keyframe state (cloned values).
pub fn duplicate_layer(doc: &mut Value, layer_id: u64) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let position = project
        .comp(COMP_ITEM)
        .ok_or_else(|| "compositing comp is missing".to_string())?
        .layers
        .iter()
        .position(|l| l.id == LayerId(layer_id))
        .ok_or_else(|| format!("no compositing layer {layer_id}"))?;
    let existing: std::collections::BTreeSet<u64> =
        project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?.layers.iter().map(|l| l.id.0).collect();
    let mut next = project.next_id.max(1);
    while existing.contains(&next) || next == 0 {
        next = next.saturating_add(1);
    }
    let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let mut copy = comp.layers.iter().nth(position).cloned().ok_or_else(|| format!("no compositing layer {layer_id}"))?;
    copy.id = LayerId(next);
    copy.name = format!("{} copy", copy.name);
    let info = layer_info(&copy);
    comp.layers.insert(position, copy);
    project.next_id = next.saturating_add(1);
    *doc = store_doc(&project)?;
    Ok(info)
}

/// Move a layer to `toIndex` in the top-first stack (0 = top).
pub fn move_layer(doc: &mut Value, layer_id: u64, to_index: usize) -> Result<(), String> {
    let mut project = parse_doc(doc)?;
    let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let from = comp.layers.iter().position(|l| l.id == LayerId(layer_id)).ok_or_else(|| format!("no compositing layer {layer_id}"))?;
    let layer = comp.layers.remove(from);
    let to = to_index.min(comp.layers.len());
    comp.layers.insert(to, layer);
    *doc = store_doc(&project)?;
    Ok(())
}

fn find_effect_group_mut(layer: &mut Layer, uid: u64) -> Result<&mut effectcraft_project::PropGroup, String> {
    let effects = layer.props.sub_mut("effects").ok_or_else(|| "this layer has no effects".to_string())?;
    effects
        .children
        .iter_mut()
        .find_map(|node| match node {
            effectcraft_project::Node::Group(group) if group.uid == uid && matches!(group.kind, GroupKind::Effect { .. }) => Some(group),
            _ => None,
        })
        .ok_or_else(|| format!("no effect {uid} on layer {}", layer.id.0))
}

/// Add an effect (EffectCraft effect id or display name) to a layer and return its info.
pub fn add_effect(doc: &mut Value, layer_id: u64, effect: &str) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let spec = effectcraft_effects::lookup(effect).ok_or_else(|| format!("unknown effect `{effect}`"))?;
    let (w, h) = project.comp(COMP_ITEM).map(|c| (f64::from(c.width), f64::from(c.height))).ok_or_else(|| "compositing comp is missing".to_string())?;
    let mut next = project.next_id;
    let group = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [w, h]);
    project.next_id = next;
    let info = json!({
        "uid": group.uid,
        "id": spec.id,
        "name": spec.name,
        "category": spec.category,
    });
    let layer = find_layer_mut(&mut project, layer_id)?;
    if !layer.switches.effects && layer.switches.adjustment {
        layer.switches.effects = true;
    }
    let effects = layer.props.sub_mut("effects").ok_or_else(|| "this layer cannot carry effects".to_string())?;
    effects.children.push(group.into());
    *doc = store_doc(&project)?;
    Ok(info)
}

pub fn remove_effect(doc: &mut Value, layer_id: u64, uid: u64) -> Result<(), String> {
    let mut project = parse_doc(doc)?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    let effects = layer.props.sub_mut("effects").ok_or_else(|| "this layer has no effects".to_string())?;
    let before = effects.children.len();
    effects.children.retain(|n| n.uid() != uid);
    if effects.children.len() == before {
        return Err(format!("no effect {uid} on layer {layer_id}"));
    }
    *doc = store_doc(&project)?;
    Ok(())
}

fn prop_target(params: &Value) -> Result<String, String> {
    if let Some(uid) = params.get("uid").and_then(Value::as_u64) {
        return Ok(format!("@{uid}"));
    }
    params.get("path").and_then(Value::as_str).map(str::to_string).ok_or_else(|| "expected `path` or `uid`".to_string())
}

fn time_of(params: &Value) -> Result<Option<Tick>, String> {
    if let Some(t) = params.get("time").and_then(Value::as_f64) {
        return Ok(Some(Tick::from_seconds_f64(t)));
    }
    if let Some(t) = params.get("timeTicks").and_then(Value::as_i64) {
        return Ok(Some(Tick(t)));
    }
    Ok(None)
}

fn coerce(prop: &effectcraft_project::Property, value: &Value) -> Result<KV, String> {
    prop.value.coerce_json(value).ok_or_else(|| format!("cannot use {value} for {} property `{}`", prop.value.kind_name(), prop.name))
}

/// Enable or disable an effect instance without removing it.
pub fn update_effect(doc: &mut Value, layer_id: u64, uid: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    {
        let effect = find_effect_group_mut(layer, uid)?;
        if let Some(enabled) = params.get("enabled").and_then(Value::as_bool) {
            effect.enabled = enabled;
        }
    }
    let info = layer_info(layer);
    let entry =
        info["effects"].as_array().and_then(|a| a.iter().find(|e| e["uid"].as_u64() == Some(uid))).cloned().ok_or_else(|| format!("no effect {uid}"))?;
    *doc = store_doc(&project)?;
    Ok(entry)
}

/// Reset an effect instance to its default parameters and clear its keyframes, keeping its uid
/// and enabled switch.
pub fn reset_effect(doc: &mut Value, layer_id: u64, uid: u64) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let (w, h) = project.comp(COMP_ITEM).map(|c| (f64::from(c.width), f64::from(c.height))).ok_or_else(|| "compositing comp is missing".to_string())?;
    let (effect_id, enabled) = {
        let layer = find_layer(&project, layer_id)?;
        let effects = layer.props.sub("effects").ok_or_else(|| "this layer has no effects".to_string())?;
        let group = effects
            .children
            .iter()
            .find_map(|node| match node {
                effectcraft_project::Node::Group(group) if group.uid == uid && matches!(group.kind, GroupKind::Effect { .. }) => Some(group),
                _ => None,
            })
            .ok_or_else(|| format!("no effect {uid} on layer {layer_id}"))?;
        let GroupKind::Effect { effect } = &group.kind else {
            return Err(format!("node {uid} is not an effect"));
        };
        (effect.clone(), group.enabled)
    };
    let spec = effectcraft_effects::find(&effect_id).ok_or_else(|| format!("unknown effect `{effect_id}`"))?;
    let mut next = project.next_id;
    let mut replacement = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [w, h]);
    replacement.uid = uid;
    replacement.enabled = enabled;
    project.next_id = next;
    let layer = find_layer_mut(&mut project, layer_id)?;
    let effects = layer.props.sub_mut("effects").ok_or_else(|| "this layer has no effects".to_string())?;
    let position = effects.children.iter().position(|n| n.uid() == uid).ok_or_else(|| format!("no effect {uid}"))?;
    effects.children[position] = replacement.into();
    let info = layer_info(layer);
    let entry =
        info["effects"].as_array().and_then(|a| a.iter().find(|e| e["uid"].as_u64() == Some(uid))).cloned().ok_or_else(|| format!("no effect {uid}"))?;
    *doc = store_doc(&project)?;
    Ok(entry)
}

/// Move an effect instance to `to_index` (0 = first in the layer's effect stack).
pub fn move_effect(doc: &mut Value, layer_id: u64, uid: u64, to_index: usize) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    let effects = layer.props.sub_mut("effects").ok_or_else(|| "this layer has no effects".to_string())?;
    let from = effects
        .children
        .iter()
        .position(|node| matches!(node, effectcraft_project::Node::Group(g) if g.uid == uid && matches!(g.kind, GroupKind::Effect { .. })))
        .ok_or_else(|| format!("no effect {uid} on layer {layer_id}"))?;
    let item = effects.children.remove(from);
    let to = to_index.min(effects.children.len());
    effects.children.insert(to, item);
    let info = layer_info(layer);
    let entry =
        info["effects"].as_array().and_then(|a| a.iter().find(|e| e["uid"].as_u64() == Some(uid))).cloned().ok_or_else(|| format!("no effect {uid}"))?;
    *doc = store_doc(&project)?;
    Ok(entry)
}

fn mask_info(group: &effectcraft_project::PropGroup) -> Value {
    let GroupKind::Mask { mode, inverted, color, motion_blur: _, feather_falloff: _, roto_bezier: _, locked: _ } = &group.kind else {
        return Value::Null;
    };
    let path = group
        .prop("path")
        .and_then(|p| match &p.value {
            KV::Path(path) => Some(path.clone()),
            _ => None,
        })
        .unwrap_or_else(|| ShapePath::polygon(&[], true));
    let feather = group.prop("feather").map(|p| p.value.as_vec2()).unwrap_or([0.0, 0.0]);
    let opacity = group.prop("opacity").map(|p| p.value.as_f64()).unwrap_or(100.0);
    let expansion = group.prop("expansion").map(|p| p.value.as_f64()).unwrap_or(0.0);
    json!({
        "uid": group.uid,
        "name": group.name,
        "enabled": group.enabled,
        "mode": mode.label(),
        "inverted": inverted,
        "color": color,
        "feather": feather,
        "opacity": opacity,
        "expansion": expansion,
        "closed": path.closed,
        "segments": path.segment_count(),
        "vertices": path.vertices,
        "inTangents": path.in_tangents,
        "outTangents": path.out_tangents,
        "featherPoints": path.feather,
        "pathKeys": group.prop("path").map(|p| p.keys.len()).unwrap_or(0),
    })
}

fn mask_group_mut(layer: &mut Layer, uid: u64) -> Result<&mut effectcraft_project::PropGroup, String> {
    let masks = layer.props.sub_mut("masks").ok_or_else(|| "this layer cannot carry masks".to_string())?;
    masks
        .children
        .iter_mut()
        .find_map(|node| match node {
            effectcraft_project::Node::Group(group) if group.uid == uid && matches!(group.kind, GroupKind::Mask { .. }) => Some(group),
            _ => None,
        })
        .ok_or_else(|| format!("no mask {uid} on layer {}", layer.id.0))
}

fn mask_group_ref(layer: &Layer, uid: u64) -> Result<&effectcraft_project::PropGroup, String> {
    let masks = layer.props.sub("masks").ok_or_else(|| "this layer cannot carry masks".to_string())?;
    masks
        .children
        .iter()
        .find_map(|node| match node {
            effectcraft_project::Node::Group(group) if group.uid == uid && matches!(group.kind, GroupKind::Mask { .. }) => Some(group),
            _ => None,
        })
        .ok_or_else(|| format!("no mask {uid} on layer {}", layer.id.0))
}

fn path_json(path: &ShapePath) -> Value {
    json!({
        "closed": path.closed,
        "vertices": path.vertices,
        "inTangents": path.in_tangents,
        "outTangents": path.out_tangents,
        "featherPoints": path.feather,
    })
}

fn parse_path_json(value: &Value) -> Result<ShapePath, String> {
    let vertices = parse_points(value.get("vertices").ok_or_else(|| "mask path needs `vertices`".to_string())?)?;
    let closed = value.get("closed").and_then(Value::as_bool).unwrap_or(true);
    let mut path = ShapePath::polygon(&vertices, closed);
    if let Some(value) = value.get("inTangents") {
        path.in_tangents = parse_vec2_list(value, "inTangents")?;
    }
    if let Some(value) = value.get("outTangents") {
        path.out_tangents = parse_vec2_list(value, "outTangents")?;
    }
    path.fit_tangents();
    if let Some(value) = value.get("featherPoints") {
        path.feather = parse_feather_points(value, path.segment_count())?;
    }
    Ok(path)
}

/// A mask's animated path at `time` (layer time), in the same JSON form as `compositing.mask.list`:
/// `closed`, `vertices`, `inTangents`, `outTangents` and `featherPoints`.
pub fn mask_path_at(doc: &Value, layer_id: u64, mask_uid: u64, time: Tick) -> Result<Value, String> {
    let project = parse_doc(doc)?;
    let layer = find_layer(&project, layer_id)?;
    let group = mask_group_ref(layer, mask_uid)?;
    let prop = group.prop("path").ok_or_else(|| "this mask has no path property".to_string())?;
    match prop.value_at(time) {
        KV::Path(path) => Ok(path_json(&path)),
        _ => Err("the mask path property is not a path".into()),
    }
}

/// Write one mask path keyframe at `time` (layer time) from the JSON form of [`mask_path_at`].
pub fn set_mask_path_key(doc: &mut Value, layer_id: u64, mask_uid: u64, time: Tick, path_value: &Value) -> Result<(), String> {
    let path = parse_path_json(path_value)?;
    let mut project = parse_doc(doc)?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    let group = mask_group_mut(layer, mask_uid)?;
    let prop = group.prop_mut("path").ok_or_else(|| "this mask has no path property".to_string())?;
    effectcraft_keyframe::set_key(&mut prop.keys, Keyframe::new(time, KV::Path(path)));
    *doc = store_doc(&project)?;
    Ok(())
}

/// The masks of a layer, in stack order.
pub fn masks(doc: &Value, layer_id: u64) -> Result<Vec<Value>, String> {
    let project = parse_doc(doc)?;
    let layer = find_layer(&project, layer_id)?;
    Ok(layer
        .props
        .sub("masks")
        .map(|g| g.children.iter().filter_map(|n| n.as_group()).filter(|g| matches!(g.kind, GroupKind::Mask { .. })).map(mask_info).collect())
        .unwrap_or_default())
}

/// Add a rectangle, ellipse or polygon mask to a layer.
pub fn add_mask(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let (cw, ch) = project.comp(COMP_ITEM).map(|c| (f64::from(c.width), f64::from(c.height))).ok_or_else(|| "compositing comp is missing".to_string())?;
    let kind = params.get("kind").and_then(Value::as_str).unwrap_or("rectangle");
    let center = params
        .get("center")
        .and_then(Value::as_array)
        .filter(|a| a.len() >= 2)
        .and_then(|a| Some([a[0].as_f64()?, a[1].as_f64()?]))
        .unwrap_or([cw / 2.0, ch / 2.0]);
    let size = params
        .get("size")
        .and_then(Value::as_array)
        .filter(|a| a.len() >= 2)
        .and_then(|a| Some([a[0].as_f64()?.max(1.0), a[1].as_f64()?.max(1.0)]))
        .unwrap_or([cw * 0.5, ch * 0.5]);
    let mut path = match kind {
        "rectangle" | "rect" => ShapePath::rect(center, size[0], size[1]),
        "ellipse" => ShapePath::ellipse(center, size[0], size[1]),
        "path" | "polygon" => {
            let points_value = params.get("vertices").or_else(|| params.get("points")).ok_or_else(|| "a path mask needs `vertices` or `points`".to_string())?;
            let points = parse_points(points_value)?;
            if points.len() < 2 {
                return Err("a path mask needs at least 2 points".into());
            }
            ShapePath::polygon(&points, params.get("closed").and_then(Value::as_bool).unwrap_or(true))
        }
        other => return Err(format!("unknown mask kind `{other}` (rectangle, ellipse, path)")),
    };
    path.fit_tangents();
    apply_path_details(&mut path, params, true)?;
    let count = {
        let layer = find_layer(&project, layer_id)?;
        layer.props.sub("masks").map(|g| g.groups().filter(|g| matches!(g.kind, GroupKind::Mask { .. })).count()).unwrap_or(0)
    };
    let name = params.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| format!("Mask {}", count + 1));
    let mode = params.get("mode").and_then(Value::as_str).and_then(MaskMode::from_name).unwrap_or(MaskMode::Add);
    let color = build::MASK_COLORS[count % build::MASK_COLORS.len()];
    let feather = parse_pair(params.get("feather"), [0.0, 0.0]);
    let mut next = project.next_id.max(1);
    let mut group = build::mask(&mut Ids(&mut next), &name, path, mode, color);
    project.next_id = next;
    if let GroupKind::Mask { inverted, .. } = &mut group.kind {
        *inverted = params.get("inverted").and_then(Value::as_bool).unwrap_or(false);
    }
    if let Some(p) = group.prop_mut("feather") {
        p.value = KV::Vec2(feather);
    }
    if let Some(v) = params.get("expansion").and_then(Value::as_f64)
        && let Some(p) = group.prop_mut("expansion")
    {
        p.value = KV::Scalar(v);
    }
    if let Some(v) = params.get("opacity").and_then(Value::as_f64)
        && let Some(p) = group.prop_mut("opacity")
    {
        p.value = KV::Scalar(v.clamp(0.0, 100.0));
    }
    let info = mask_info(&group);
    let layer = find_layer_mut(&mut project, layer_id)?;
    {
        let masks = layer.props.sub_mut("masks").ok_or_else(|| "this layer cannot carry masks".to_string())?;
        masks.children.push(group.into());
    }
    *doc = store_doc(&project)?;
    Ok(info)
}

fn parse_points(value: &Value) -> Result<Vec<[f64; 2]>, String> {
    let arr = value.as_array().ok_or_else(|| "points must be an array of [x, y]".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for p in arr {
        let pair = p.as_array().filter(|a| a.len() >= 2).ok_or_else(|| "each point must be [x, y]".to_string())?;
        let x = pair[0].as_f64().filter(|v| v.is_finite()).ok_or_else(|| "point x must be a finite number".to_string())?;
        let y = pair[1].as_f64().filter(|v| v.is_finite()).ok_or_else(|| "point y must be a finite number".to_string())?;
        out.push([x, y]);
    }
    Ok(out)
}

fn parse_pair(value: Option<&Value>, default: [f64; 2]) -> [f64; 2] {
    match value {
        Some(Value::Number(n)) => n.as_f64().map(|v| [v, v]).unwrap_or(default),
        Some(Value::Array(a)) if a.len() >= 2 => [a[0].as_f64().unwrap_or(default[0]), a[1].as_f64().unwrap_or(default[1])],
        _ => default,
    }
}

fn parse_vec2_list(value: &Value, name: &str) -> Result<Vec<[f64; 2]>, String> {
    let arr = value.as_array().ok_or_else(|| format!("`{name}` must be an array of [x, y] pairs"))?;
    let mut out = Vec::with_capacity(arr.len());
    for pair in arr {
        let a = pair.as_array().filter(|a| a.len() >= 2).ok_or_else(|| format!("each `{name}` entry must be [x, y]"))?;
        let x = a[0].as_f64().filter(|v| v.is_finite()).ok_or_else(|| format!("`{name}` x must be a finite number"))?;
        let y = a[1].as_f64().filter(|v| v.is_finite()).ok_or_else(|| format!("`{name}` y must be a finite number"))?;
        out.push([x, y]);
    }
    Ok(out)
}

fn parse_feather_points(value: &Value, segments: usize) -> Result<Vec<FeatherPoint>, String> {
    let arr = value.as_array().ok_or_else(|| "`featherPoints` must be an array of objects".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for (index, item) in arr.iter().enumerate() {
        let segment = item.get("segment").and_then(Value::as_u64).ok_or_else(|| format!("feather point {index} needs `segment`"))? as usize;
        if segments == 0 || segment >= segments {
            return Err(format!("feather point {index} segment {segment} is outside the mask path ({segments} segments)"));
        }
        let t = item
            .get("t")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
            .ok_or_else(|| format!("feather point {index} `t` must be 0..1"))?;
        let radius =
            item.get("radius").and_then(Value::as_f64).filter(|v| v.is_finite()).ok_or_else(|| format!("feather point {index} needs a finite `radius`"))?;
        let tension = item.get("tension").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 1.0);
        out.push(FeatherPoint { segment, t, radius, tension });
    }
    Ok(out)
}

fn apply_path_details(path: &mut ShapePath, params: &Value, check_segments: bool) -> Result<(), String> {
    if let Some(value) = params.get("inTangents") {
        let tangents = parse_vec2_list(value, "inTangents")?;
        if tangents.len() != path.vertices.len() {
            return Err(format!("`inTangents` has {} entries but the mask path has {} vertices", tangents.len(), path.vertices.len()));
        }
        path.in_tangents = tangents;
    }
    if let Some(value) = params.get("outTangents") {
        let tangents = parse_vec2_list(value, "outTangents")?;
        if tangents.len() != path.vertices.len() {
            return Err(format!("`outTangents` has {} entries but the mask path has {} vertices", tangents.len(), path.vertices.len()));
        }
        path.out_tangents = tangents;
    }
    if let Some(value) = params.get("featherPoints") {
        let points = parse_feather_points(value, if check_segments { path.segment_count() } else { 0 })?;
        path.feather = points;
    }
    Ok(())
}

/// Edit a mask's path, mode, feather, expansion, opacity or enabled switch.
pub fn update_mask(doc: &mut Value, layer_id: u64, mask_uid: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    let group = mask_group_mut(layer, mask_uid)?;
    if let Some(name) = params.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()) {
        group.name = name.to_string();
    }
    if let Some(enabled) = params.get("enabled").and_then(Value::as_bool) {
        group.enabled = enabled;
    }
    if let Some(mode) = params.get("mode").and_then(Value::as_str) {
        let parsed = MaskMode::from_name(mode).ok_or_else(|| format!("unknown mask mode `{mode}`"))?;
        if let GroupKind::Mask { mode: current, .. } = &mut group.kind {
            *current = parsed;
        }
    }
    if let Some(inverted) = params.get("inverted").and_then(Value::as_bool)
        && let GroupKind::Mask { inverted: current, .. } = &mut group.kind
    {
        *current = inverted;
    }
    if let Some(points_value) = params.get("vertices").or_else(|| params.get("points")) {
        let points = parse_points(points_value)?;
        if points.len() < 2 {
            return Err("a mask path needs at least 2 points".into());
        }
        let closed = params.get("closed").and_then(Value::as_bool);
        if let Some(path_prop) = group.prop_mut("path")
            && let KV::Path(mut path) = path_prop.value.clone()
        {
            let changed_len = path.vertices.len() != points.len();
            path.vertices = points;
            if changed_len {
                path.in_tangents = vec![[0.0; 2]; path.vertices.len()];
                path.out_tangents = vec![[0.0; 2]; path.vertices.len()];
                path.feather.clear();
            } else {
                path.fit_tangents();
            }
            if let Some(closed) = closed {
                path.closed = closed;
            }
            path_prop.value = KV::Path(path);
        }
    } else if let Some(closed) = params.get("closed").and_then(Value::as_bool)
        && let Some(path_prop) = group.prop_mut("path")
        && let KV::Path(path) = &mut path_prop.value
    {
        path.closed = closed;
    }
    if params.get("inTangents").is_some() || params.get("outTangents").is_some() || params.get("featherPoints").is_some() {
        let mut next_path = group
            .prop("path")
            .and_then(|p| match &p.value {
                KV::Path(path) => Some(path.clone()),
                _ => None,
            })
            .ok_or_else(|| "this mask has no path property".to_string())?;
        next_path.fit_tangents();
        let segments = next_path.segment_count();
        if let Some(value) = params.get("inTangents") {
            let tangents = parse_vec2_list(value, "inTangents")?;
            if tangents.len() != next_path.vertices.len() {
                return Err(format!("`inTangents` has {} entries but the mask path has {} vertices", tangents.len(), next_path.vertices.len()));
            }
            next_path.in_tangents = tangents;
        }
        if let Some(value) = params.get("outTangents") {
            let tangents = parse_vec2_list(value, "outTangents")?;
            if tangents.len() != next_path.vertices.len() {
                return Err(format!("`outTangents` has {} entries but the mask path has {} vertices", tangents.len(), next_path.vertices.len()));
            }
            next_path.out_tangents = tangents;
        }
        if let Some(value) = params.get("featherPoints") {
            next_path.feather = parse_feather_points(value, segments)?;
        }
        if let Some(p) = group.prop_mut("path") {
            p.value = KV::Path(next_path);
        }
    }
    if let Some(feather) = params.get("feather") {
        let value = parse_pair(Some(feather), [0.0, 0.0]);
        if let Some(p) = group.prop_mut("feather") {
            p.value = KV::Vec2(value);
        }
    }
    if let Some(v) = params.get("expansion").and_then(Value::as_f64)
        && let Some(p) = group.prop_mut("expansion")
    {
        p.value = KV::Scalar(v);
    }
    if let Some(v) = params.get("opacity").and_then(Value::as_f64)
        && let Some(p) = group.prop_mut("opacity")
    {
        p.value = KV::Scalar(v.clamp(0.0, 100.0));
    }
    let info = mask_info(group);
    *doc = store_doc(&project)?;
    Ok(info)
}

/// Remove a mask from a layer.
pub fn remove_mask(doc: &mut Value, layer_id: u64, mask_uid: u64) -> Result<(), String> {
    let mut project = parse_doc(doc)?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    let masks = layer.props.sub_mut("masks").ok_or_else(|| "this layer cannot carry masks".to_string())?;
    let before = masks.children.len();
    masks.children.retain(|n| !(n.uid() == mask_uid && matches!(n.as_group().map(|g| &g.kind), Some(GroupKind::Mask { .. }))));
    if masks.children.len() == before {
        return Err(format!("no mask {mask_uid} on layer {layer_id}"));
    }
    *doc = store_doc(&project)?;
    Ok(())
}

/// Edit a spatial motion-path tangent on a keyframe. `side` is `in` or `out` (or `both`),
/// `vector` (or `x`, `y`, `z`) is the tangent relative to the key value; `continuous` mirrors
/// the edited side on the other one, and `auto: true` returns the key to automatic tangents.
pub fn set_key_spatial(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let target = prop_target(params)?;
    let t = time_of(params)?.ok_or_else(|| "missing `time`".to_string())?;
    let side = params.get("side").and_then(Value::as_str).unwrap_or("out").to_ascii_lowercase();
    if !matches!(side.as_str(), "in" | "out" | "both") {
        return Err(format!("unknown spatial tangent side `{side}` (in, out or both)"));
    }
    let layer = find_layer_mut(&mut project, layer_id)?;
    let prop = layer.props.prop_mut(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
    if !prop.spatial {
        return Err(format!("property `{target}` is not a spatial motion-path property"));
    }
    let key = prop.keys.iter_mut().find(|key| key.time == t).ok_or_else(|| format!("no keyframe at that time on `{target}`"))?;
    if key.value.dims() < 2 {
        return Err("spatial tangents need a 2D or 3D keyframe value".into());
    }
    if params.get("auto").and_then(Value::as_bool).unwrap_or(false) {
        key.spatial_auto = true;
        key.spatial_continuous = false;
        key.spatial_in = [0.0; 3];
        key.spatial_out = [0.0; 3];
    } else {
        let vector = if let Some(values) = params.get("vector").and_then(Value::as_array) {
            let component = |index: usize| values.get(index).and_then(Value::as_f64).unwrap_or(0.0);
            [component(0), component(1), values.get(2).and_then(Value::as_f64).unwrap_or(0.0)]
        } else {
            [
                params.get("x").and_then(Value::as_f64).ok_or_else(|| "need `vector` or `x`, `y`".to_string())?,
                params.get("y").and_then(Value::as_f64).ok_or_else(|| "need `vector` or `x`, `y`".to_string())?,
                params.get("z").and_then(Value::as_f64).unwrap_or(0.0),
            ]
        };
        if vector.iter().any(|value| !value.is_finite()) {
            return Err("spatial tangent values must be finite".into());
        }
        let continuous = params.get("continuous").and_then(Value::as_bool).unwrap_or(false);
        key.spatial_auto = false;
        key.spatial_continuous = continuous;
        match side.as_str() {
            "in" => {
                key.spatial_in = vector;
                if continuous {
                    key.spatial_out = [-vector[0], -vector[1], -vector[2]];
                }
            }
            "out" => {
                key.spatial_out = vector;
                if continuous {
                    key.spatial_in = [-vector[0], -vector[1], -vector[2]];
                }
            }
            _ => {
                key.spatial_in = vector;
                key.spatial_out = vector;
            }
        }
    }
    let out = json!({
        "time": t.0,
        "side": side,
        "spatialIn": key.spatial_in,
        "spatialOut": key.spatial_out,
        "spatialAuto": key.spatial_auto,
        "spatialContinuous": key.spatial_continuous,
    });
    *doc = store_doc(&project)?;
    Ok(out)
}

/// Composition markers of a compositing document, sorted by time.
pub fn comp_markers(doc: &Value) -> Result<Vec<Value>, String> {
    let project = parse_doc(doc)?;
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    Ok(layer_markers_json(&comp.markers))
}

/// Add a composition marker (`time` seconds or `timeTicks`, optional `durationSeconds`,
/// `comment`, `protected`). Returns its sorted index and the composition's markers.
pub fn add_comp_marker(doc: &mut Value, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let time = marker_time_of(params)?.unwrap_or(Tick::ZERO);
    let duration = match params.get("durationSeconds").and_then(Value::as_f64) {
        Some(value) if !value.is_finite() || value < 0.0 => return Err("`durationSeconds` must be finite and 0 or more".into()),
        Some(value) => Tick::from_seconds_f64(value),
        None => Tick::ZERO,
    };
    let marker = effectcraft_project::Marker {
        time,
        duration,
        comment: params.get("comment").and_then(Value::as_str).unwrap_or("").to_string(),
        protected: params.get("protected").and_then(Value::as_bool).unwrap_or(false),
        ..Default::default()
    };
    let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let index = comp.markers.partition_point(|existing| existing.time < time);
    comp.markers.insert(index, marker);
    let markers = layer_markers_json(&comp.markers);
    let added = markers.get(index).cloned().unwrap_or(Value::Null);
    *doc = store_doc(&project)?;
    Ok(json!({"index": index, "marker": added, "markers": markers}))
}

/// Edit a composition marker by sorted index (`time`/`timeTicks`, `durationSeconds`, `comment`,
/// `protected`). Reorders markers when the time changes and returns the new index.
pub fn set_comp_marker(doc: &mut Value, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let index = params.get("index").and_then(Value::as_u64).map(|value| value as usize).ok_or_else(|| "need `index`".to_string())?;
    let time = marker_time_of(params)?;
    let duration = match params.get("durationSeconds").and_then(Value::as_f64) {
        Some(value) if !value.is_finite() || value < 0.0 => return Err("`durationSeconds` must be finite and 0 or more".into()),
        Some(value) => Some(Tick::from_seconds_f64(value)),
        None => None,
    };
    let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let mut marker = comp.markers.get(index).cloned().ok_or_else(|| format!("no composition marker {index}"))?;
    let old_time = marker.time;
    if let Some(time) = time {
        marker.time = time;
    }
    if let Some(duration) = duration {
        marker.duration = duration;
    }
    if let Some(comment) = params.get("comment").and_then(Value::as_str) {
        marker.comment = comment.to_string();
    }
    if let Some(protected) = params.get("protected").and_then(Value::as_bool) {
        marker.protected = protected;
    }
    let new_index = if marker.time != old_time {
        comp.markers.remove(index);
        let at = comp.markers.partition_point(|existing| existing.time < marker.time);
        comp.markers.insert(at, marker);
        at
    } else {
        let marker = marker.clone();
        comp.markers[index] = marker;
        index
    };
    let markers = layer_markers_json(&comp.markers);
    let current = markers.get(new_index).cloned().unwrap_or(Value::Null);
    *doc = store_doc(&project)?;
    Ok(json!({"index": new_index, "marker": current, "markers": markers}))
}

/// Remove a composition marker by sorted index.
pub fn remove_comp_marker(doc: &mut Value, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let index = params.get("index").and_then(Value::as_u64).map(|value| value as usize).ok_or_else(|| "need `index`".to_string())?;
    let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    if index >= comp.markers.len() {
        return Err(format!("no composition marker {index}"));
    }
    comp.markers.remove(index);
    let markers = layer_markers_json(&comp.markers);
    *doc = store_doc(&project)?;
    Ok(json!({"removed": index, "markers": markers}))
}

/// Edit auto-Bezier, continuous and roving flags of a keyframe (`autoBezier`, `continuous`,
/// `roving` booleans on params). Roving keys are re-timed evenly along their motion path.
pub fn set_key_options(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let target = prop_target(params)?;
    let t = time_of(params)?.ok_or_else(|| "missing `time`".to_string())?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    let prop = layer.props.prop_mut(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
    let key = prop.keys.iter_mut().find(|key| key.time == t).ok_or_else(|| format!("no keyframe at that time on `{target}`"))?;
    if let Some(auto) = params.get("autoBezier").and_then(Value::as_bool) {
        key.auto_bezier = auto;
        if auto {
            key.in_interp = Interp::Bezier;
            key.out_interp = Interp::Bezier;
            let n = key.value.dims().max(1);
            if key.in_ease.len() != n {
                key.in_ease = vec![Ease::EASY; n];
            }
            if key.out_ease.len() != n {
                key.out_ease = vec![Ease::EASY; n];
            }
        }
    }
    if let Some(continuous) = params.get("continuous").and_then(Value::as_bool) {
        key.continuous = continuous;
    }
    let mut retime = false;
    if let Some(roving) = params.get("roving").and_then(Value::as_bool) {
        key.roving = roving;
        retime = true;
    }
    let out = json!({
        "time": t.0,
        "autoBezier": key.auto_bezier,
        "continuous": key.continuous,
        "roving": key.roving,
        "inInterp": key.in_interp.label(),
        "outInterp": key.out_interp.label(),
    });
    if retime {
        effectcraft_keyframe::retime_roving(&mut prop.keys, prop.spatial);
    }
    *doc = store_doc(&project)?;
    Ok(out)
}

fn time_remap_prop_json(prop: &effectcraft_project::Property) -> Value {
    json!({
        "uid": prop.uid,
        "path": "timeRemap",
        "value": prop.value.to_json(),
        "keys": prop.keys.len(),
        "keyframes": prop.keys.iter().map(|key| json!({"time": key.time.0, "value": key.value.to_json()})).collect::<Vec<_>>(),
    })
}

/// Enable, disable, freeze or animate a layer's Time Remap. `enabled: false` removes the Time
/// Remap property; `freeze: true` keeps a single held source time (the current remapped time at
/// `time`, or `seconds`); `animate: true` adds two linear keys mapping the layer duration at
/// normal speed when the remap has no keys yet.
pub fn set_time_remap(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let enabled = params.get("enabled").and_then(Value::as_bool);
    let freeze = params.get("freeze").and_then(Value::as_bool).unwrap_or(false);
    let animate = params.get("animate").and_then(Value::as_bool).unwrap_or(false);
    if enabled == Some(false) && !freeze && !animate {
        let layer = find_layer_mut(&mut project, layer_id)?;
        let before = layer.markers.len();
        let _ = before;
        layer.props.children.retain(|node| node.match_id() != "timeRemap");
        *doc = store_doc(&project)?;
        return Ok(json!({"enabled": false, "frozen": false, "seconds": Value::Null, "keys": 0}));
    }
    let time = params.get("time").and_then(Value::as_f64).filter(|value| value.is_finite()).map(Tick::from_seconds_f64).unwrap_or(Tick::ZERO);
    let seconds = match params.get("seconds").and_then(Value::as_f64) {
        Some(value) if !value.is_finite() || value < 0.0 => return Err("`seconds` must be a finite time of 0 or more".into()),
        other => other,
    };
    let duration = project.comp(COMP_ITEM).map(|comp| comp.duration).unwrap_or(Tick::from_seconds_f64(1.0));
    let exists = find_layer(&project, layer_id)?.props.get("timeRemap").is_some();
    let new_prop = if exists {
        None
    } else {
        let mut next = project.next_id;
        let prop = {
            let mut ids = Ids(&mut next);
            ids.prop("timeRemap", "Time Remap", KV::Scalar(seconds.unwrap_or(time.seconds())))
        };
        project.next_id = next;
        Some(prop)
    };
    let layer = find_layer_mut(&mut project, layer_id)?;
    if let Some(prop) = new_prop {
        layer.props.children.push(effectcraft_project::Node::Prop(prop));
    }
    let prop = layer.props.prop_mut("timeRemap").ok_or_else(|| "Time Remap property vanished".to_string())?;
    if freeze {
        let value = match seconds {
            Some(value) => value,
            None => {
                let value = prop.value_at(time).as_f64();
                if value.is_finite() { value.max(0.0) } else { 0.0 }
            }
        };
        prop.keys.clear();
        prop.value = KV::Scalar(value);
        prop.expr = None;
    } else if let Some(value) = seconds {
        if prop.keys.is_empty() {
            prop.value = KV::Scalar(value);
        } else {
            prop.set_value_at(time, KV::Scalar(value));
        }
    }
    if animate && prop.keys.is_empty() {
        let start = {
            let value = prop.value.as_f64();
            if value.is_finite() { value.max(0.0) } else { 0.0 }
        };
        let span = (duration.seconds().max(1.0)).max(1e-3);
        prop.value = KV::Scalar(start);
        prop.keys = vec![Keyframe::new(Tick::ZERO, KV::Scalar(start)), Keyframe::new(duration.max(Tick::from_seconds_f64(1.0)), KV::Scalar(start + span))];
    }
    let out = json!({
        "enabled": true,
        "frozen": freeze && prop.keys.is_empty(),
        "seconds": prop.value_at(time).to_json(),
        "keys": prop.keys.len(),
        "property": time_remap_prop_json(prop),
    });
    *doc = store_doc(&project)?;
    Ok(out)
}

fn marker_time_of(params: &Value) -> Result<Option<Tick>, String> {
    if let Some(seconds) = params.get("time").and_then(Value::as_f64) {
        if !seconds.is_finite() {
            return Err("`time` must be finite".into());
        }
        return Ok(Some(Tick::from_seconds_f64(seconds)));
    }
    if let Some(ticks) = params.get("timeTicks").and_then(Value::as_i64) {
        return Ok(Some(Tick(ticks)));
    }
    Ok(None)
}

/// Add a marker to a layer (`time` seconds or `timeTicks`, optional `durationSeconds`, `comment`,
/// `protected`). Returns its sorted index and the layer's markers.
pub fn add_marker(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let time = marker_time_of(params)?.unwrap_or(Tick::ZERO);
    let duration = match params.get("durationSeconds").and_then(Value::as_f64) {
        Some(value) if !value.is_finite() || value < 0.0 => return Err("`durationSeconds` must be finite and 0 or more".into()),
        Some(value) => Tick::from_seconds_f64(value),
        None => Tick::ZERO,
    };
    let marker = effectcraft_project::Marker {
        time,
        duration,
        comment: params.get("comment").and_then(Value::as_str).unwrap_or("").to_string(),
        protected: params.get("protected").and_then(Value::as_bool).unwrap_or(false),
        ..Default::default()
    };
    let layer = find_layer_mut(&mut project, layer_id)?;
    let index = layer.markers.partition_point(|existing| existing.time < time);
    layer.markers.insert(index, marker);
    let markers = layer_markers_json(&layer.markers);
    let added = markers.get(index).cloned().unwrap_or(Value::Null);
    *doc = store_doc(&project)?;
    Ok(json!({"index": index, "marker": added, "markers": markers}))
}

/// Edit a layer marker by sorted index (`time`/`timeTicks`, `durationSeconds`, `comment`,
/// `protected`). Reorders markers when the time changes and returns the new index.
pub fn set_marker(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let index = params.get("index").and_then(Value::as_u64).map(|value| value as usize).ok_or_else(|| "need `index`".to_string())?;
    let time = marker_time_of(params)?;
    let duration = match params.get("durationSeconds").and_then(Value::as_f64) {
        Some(value) if !value.is_finite() || value < 0.0 => return Err("`durationSeconds` must be finite and 0 or more".into()),
        Some(value) => Some(Tick::from_seconds_f64(value)),
        None => None,
    };
    let layer = find_layer_mut(&mut project, layer_id)?;
    let mut marker = layer.markers.get(index).cloned().ok_or_else(|| format!("no marker {index} on layer {layer_id}"))?;
    let old_time = marker.time;
    if let Some(time) = time {
        marker.time = time;
    }
    if let Some(duration) = duration {
        marker.duration = duration;
    }
    if let Some(comment) = params.get("comment").and_then(Value::as_str) {
        marker.comment = comment.to_string();
    }
    if let Some(protected) = params.get("protected").and_then(Value::as_bool) {
        marker.protected = protected;
    }
    let new_index = if marker.time != old_time {
        layer.markers.remove(index);
        let at = layer.markers.partition_point(|existing| existing.time < marker.time);
        layer.markers.insert(at, marker);
        at
    } else {
        let marker = marker.clone();
        layer.markers[index] = marker;
        index
    };
    let markers = layer_markers_json(&layer.markers);
    let current = markers.get(new_index).cloned().unwrap_or(Value::Null);
    *doc = store_doc(&project)?;
    Ok(json!({"index": new_index, "marker": current, "markers": markers}))
}

/// Remove a layer marker by sorted index.
pub fn remove_marker(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let index = params.get("index").and_then(Value::as_u64).map(|value| value as usize).ok_or_else(|| "need `index`".to_string())?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    if index >= layer.markers.len() {
        return Err(format!("no marker {index} on layer {layer_id}"));
    }
    layer.markers.remove(index);
    let markers = layer_markers_json(&layer.markers);
    *doc = store_doc(&project)?;
    Ok(json!({"removed": index, "markers": markers}))
}

/// Set the interpolation (Linear, Hold or Bezier/Easy Ease) of a keyframe. `side` may be
/// `both` (default), `in` or `out` to set the two sides independently.
pub fn set_key_interpolation(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let target = prop_target(params)?;
    let t = time_of(params)?.ok_or_else(|| "missing `time`".to_string())?;
    let side = params.get("side").and_then(Value::as_str).unwrap_or("both").to_ascii_lowercase();
    if !matches!(side.as_str(), "both" | "in" | "out") {
        return Err(format!("unknown keyframe side `{side}` (both, in or out)"));
    }
    let do_in = side != "out";
    let do_out = side != "in";
    let kind = params
        .get("interpolation")
        .or_else(|| params.get("interp"))
        .and_then(Value::as_str)
        .unwrap_or("linear")
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let layer = find_layer_mut(&mut project, layer_id)?;
    let prop = layer.props.prop_mut(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
    let key = prop.keys.iter_mut().find(|k| k.time == t).ok_or_else(|| format!("no keyframe at that time on `{target}`"))?;
    let n = key.value.dims().max(1);
    match kind.as_str() {
        "hold" | "holdkeyframe" => {
            if do_in {
                key.in_interp = Interp::Hold;
                key.in_ease.clear();
            }
            if do_out {
                key.out_interp = Interp::Hold;
                key.out_ease.clear();
            }
        }
        "bezier" | "ease" | "easyease" => {
            if do_in {
                key.in_interp = Interp::Bezier;
                key.in_ease = vec![Ease::EASY; n];
            }
            if do_out {
                key.out_interp = Interp::Bezier;
                key.out_ease = vec![Ease::EASY; n];
            }
        }
        "linear" => {
            if do_in {
                key.in_interp = Interp::Linear;
                key.in_ease.clear();
            }
            if do_out {
                key.out_interp = Interp::Linear;
                key.out_ease.clear();
            }
        }
        other => return Err(format!("unknown interpolation `{other}` (linear, hold, bezier, ease)")),
    }
    let out = key.value.to_json();
    let in_interp = key.in_interp.label();
    let out_interp = key.out_interp.label();
    let in_ease: Vec<Value> = key.in_ease.iter().map(|e| json!({"speed": e.speed, "influence": e.influence})).collect();
    let out_ease: Vec<Value> = key.out_ease.iter().map(|e| json!({"speed": e.speed, "influence": e.influence})).collect();
    *doc = store_doc(&project)?;
    Ok(json!({
        "time": t.0,
        "value": out,
        "interpolation": kind,
        "side": side,
        "inInterp": in_interp,
        "outInterp": out_interp,
        "inEase": in_ease,
        "outEase": out_ease,
    }))
}

fn update_ease_side(
    ease: &mut Vec<Ease>,
    interp: &mut Interp,
    dims: usize,
    dimension: Option<usize>,
    speed: Option<f64>,
    influence: Option<f64>,
) -> Result<(), String> {
    if ease.len() != dims {
        ease.resize(dims, Ease::EASY);
    }
    if let Some(d) = dimension {
        if d >= dims {
            return Err(format!("dimension {d} is outside this keyframe's {dims} dimension(s)"));
        }
        if let Some(e) = ease.get_mut(d) {
            if let Some(s) = speed {
                e.speed = s;
            }
            if let Some(i) = influence {
                e.influence = i.clamp(0.0, 1.0);
            }
        }
    } else {
        for e in ease.iter_mut() {
            if let Some(s) = speed {
                e.speed = s;
            }
            if let Some(i) = influence {
                e.influence = i.clamp(0.0, 1.0);
            }
        }
    }
    *interp = Interp::Bezier;
    Ok(())
}

/// Edit separate in/out Bezier easing handles (`speed` in value units per second and `influence`
/// 0..1) on a keyframe. `side` defaults to `both`; `dimension` edits one dimension, otherwise all.
pub fn set_key_ease(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let target = prop_target(params)?;
    let t = time_of(params)?.ok_or_else(|| "missing `time`".to_string())?;
    let side = params.get("side").and_then(Value::as_str).unwrap_or("both").to_ascii_lowercase();
    if !matches!(side.as_str(), "both" | "in" | "out") {
        return Err(format!("unknown keyframe side `{side}` (both, in or out)"));
    }
    let speed = params.get("speed").and_then(Value::as_f64);
    let influence = params.get("influence").and_then(Value::as_f64);
    if let Some(s) = speed
        && !s.is_finite()
    {
        return Err("`speed` must be a finite number".into());
    }
    if let Some(i) = influence
        && (!i.is_finite() || !(0.0..=1.0).contains(&i))
    {
        return Err("`influence` must be between 0 and 1".into());
    }
    if speed.is_none() && influence.is_none() {
        return Err("provide `speed` and/or `influence`".into());
    }
    let dimension = params.get("dimension").and_then(Value::as_u64).map(|d| d as usize);
    let layer = find_layer_mut(&mut project, layer_id)?;
    let prop = layer.props.prop_mut(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
    let key = prop.keys.iter_mut().find(|k| k.time == t).ok_or_else(|| format!("no keyframe at that time on `{target}`"))?;
    let n = key.value.dims().max(1);
    if side != "out" {
        update_ease_side(&mut key.in_ease, &mut key.in_interp, n, dimension, speed, influence)?;
    }
    if side != "in" {
        update_ease_side(&mut key.out_ease, &mut key.out_interp, n, dimension, speed, influence)?;
    }
    let in_interp = key.in_interp.label();
    let out_interp = key.out_interp.label();
    let in_ease: Vec<Value> = key.in_ease.iter().map(|e| json!({"speed": e.speed, "influence": e.influence})).collect();
    let out_ease: Vec<Value> = key.out_ease.iter().map(|e| json!({"speed": e.speed, "influence": e.influence})).collect();
    *doc = store_doc(&project)?;
    Ok(json!({"time": t.0, "side": side, "inInterp": in_interp, "outInterp": out_interp, "inEase": in_ease, "outEase": out_ease}))
}

fn parse_resolution(text: &str) -> Option<Resolution> {
    let key = text.trim().to_ascii_lowercase();
    Resolution::ALL.into_iter().find(|r| r.label().eq_ignore_ascii_case(&key)).or_else(|| match key.as_str() {
        "full" => Some(Resolution::Full),
        "half" => Some(Resolution::Half),
        "third" => Some(Resolution::Third),
        "quarter" => Some(Resolution::Quarter),
        _ => key.parse::<u64>().ok().map(Resolution::from_factor),
    })
}

fn number_list(value: Option<&Value>) -> Result<Vec<f64>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    if let Some(arr) = value.as_array() {
        for v in arr {
            let n = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| "guides must be finite numbers".to_string())?;
            out.push(n);
        }
    } else if let Some(text) = value.as_str() {
        for part in text.split([',', ';', ' ', '\n', '\t']).filter(|s| !s.trim().is_empty()) {
            let n = part.trim().parse::<f64>().ok().filter(|n| n.is_finite()).ok_or_else(|| format!("invalid guide position `{part}`"))?;
            out.push(n);
        }
    } else if let Some(n) = value.as_f64().filter(|n| n.is_finite()) {
        out.push(n);
    } else {
        return Err("guides must be numbers or a comma-separated string".into());
    }
    Ok(out)
}

/// The editable composition settings of a compositing document.
pub fn comp_settings(doc: &Value) -> Result<Value, String> {
    let project = parse_doc(doc)?;
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    Ok(json!({
        "width": comp.width,
        "height": comp.height,
        "fps": comp.frame_rate.as_f64(),
        "durationSeconds": comp.duration.seconds(),
        "motionBlur": comp.enable_motion_blur,
        "motionBlurSamples": comp.motion_blur_samples,
        "shutterAngle": comp.shutter_angle,
        "workAreaStartSeconds": comp.work_area.0.seconds(),
        "workAreaEndSeconds": comp.work_area.1.seconds(),
        "resolution": comp.resolution.label(),
        "guides": comp.guides.iter().map(|g| json!({"vertical": g.vertical, "position": g.position, "percent": g.percent})).collect::<Vec<_>>(),
        "markers": layer_markers_json(&comp.markers),
    }))
}

/// Update the composition's frame rate, duration, motion blur, work area, resolution and guides.
pub fn update_comp_settings(doc: &mut Value, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    if let Some(fps) = params.get("fps").and_then(Value::as_f64) {
        let rate = filmcraft_time::FrameRate::from_f64(fps);
        if rate.num <= 0 || rate.frame_duration() <= Tick::ZERO {
            return Err(format!("fps must be a positive frame rate, got {fps}"));
        }
        comp.frame_rate = rate;
    }
    if let Some(secs) = params.get("durationSeconds").and_then(Value::as_f64) {
        if !(0.1..=3600.0).contains(&secs) {
            return Err("`durationSeconds` must be between 0.1 and 3600".into());
        }
        let new_duration = Tick::from_seconds_f64(secs);
        let old = comp.duration;
        if new_duration != old {
            comp.duration = new_duration;
            if comp.work_area == (Tick::ZERO, old) {
                comp.work_area = (Tick::ZERO, new_duration);
            }
            for layer in comp.layers.iter_mut() {
                if layer.out_point == old {
                    layer.out_point = new_duration;
                }
            }
        }
    }
    if let Some(on) = params.get("motionBlur").and_then(Value::as_bool) {
        comp.enable_motion_blur = on;
    }
    if let Some(samples) = params.get("motionBlurSamples").and_then(Value::as_u64) {
        comp.motion_blur_samples = samples.clamp(1, 256) as u32;
    }
    if let Some(angle) = params.get("shutterAngle").and_then(Value::as_f64) {
        if !(0.0..=720.0).contains(&angle) {
            return Err("`shutterAngle` must be between 0 and 720 degrees".into());
        }
        comp.shutter_angle = angle;
    }
    if let Some(res) = params.get("resolution").and_then(Value::as_str) {
        comp.resolution = parse_resolution(res).ok_or_else(|| format!("unknown resolution `{res}`"))?;
    }
    let start = params.get("workAreaStartSeconds").and_then(Value::as_f64);
    let end = params.get("workAreaEndSeconds").and_then(Value::as_f64);
    if start.is_some() || end.is_some() {
        let s = start.map(Tick::from_seconds_f64).unwrap_or(comp.work_area.0);
        let e = end.map(Tick::from_seconds_f64).unwrap_or(comp.work_area.1);
        let s = s.clamp(Tick::ZERO, comp.duration);
        let e = e.clamp(Tick::ZERO, comp.duration);
        if e <= s {
            return Err("work area end must be after its start".into());
        }
        comp.work_area = (s, e);
    }
    if params.get("guides").is_some() || params.get("verticalGuides").is_some() || params.get("horizontalGuides").is_some() {
        let mut guides = Vec::new();
        if let Some(value) = params.get("guides") {
            let arr = value.as_array().ok_or_else(|| "`guides` must be an array".to_string())?;
            for g in arr {
                let vertical = g.get("vertical").and_then(Value::as_bool).ok_or_else(|| "each guide needs `vertical`".to_string())?;
                let position =
                    g.get("position").and_then(Value::as_f64).filter(|v| v.is_finite()).ok_or_else(|| "each guide needs a `position`".to_string())?;
                let percent = g.get("percent").and_then(Value::as_bool).unwrap_or(false);
                guides.push(Guide { vertical, position, percent });
            }
        } else {
            let verticals = number_list(params.get("verticalGuides"))?;
            let horizontals = number_list(params.get("horizontalGuides"))?;
            guides.extend(verticals.into_iter().map(|position| Guide { vertical: true, position, percent: false }));
            guides.extend(horizontals.into_iter().map(|position| Guide { vertical: false, position, percent: false }));
        }
        comp.guides = guides;
    }
    let out = comp_settings(&store_doc(&project)?)?;
    *doc = store_doc(&project)?;
    Ok(out)
}

/// Evaluate expression text against a layer property in a document without storing it, for live
/// validation/preview. Returns the resulting property value at `time`.
pub fn evaluate_expression_text(doc: &Value, layer_id: u64, params: &Value, time: Tick, text: &str) -> Result<Value, String> {
    let project = parse_doc(doc)?;
    let target = prop_target(params)?;
    let layer = find_layer(&project, layer_id)?;
    let prop = layer.props.prop(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
    crate::expression::evaluate_expression_for_property(&project, COMP_ITEM, layer, prop, time, text).map(|value| value.to_json())
}

/// Set a layer property (`path` like `transform/opacity`, or `uid`). With `time` and `key: true`
/// it adds/replaces a keyframe; with `time` on an already animated property it keys the value at
/// that time; otherwise it sets the static value.
pub fn set_property(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let target = prop_target(params)?;
    let time = time_of(params)?;
    let key = params.get("key").and_then(Value::as_bool).unwrap_or(false);
    let at = time.unwrap_or(Tick::ZERO);
    let expression_change = match params.get("expression") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.is_empty() { Some(None) } else { Some(Some(text.to_string())) }
        }
        Some(_) => return Err("`expression` must be a string or null".into()),
    };
    if let Some(Some(text)) = &expression_change {
        let layer = find_layer(&project, layer_id)?;
        let prop = layer.props.prop(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
        crate::expression::validate_expression_for_property(&project, COMP_ITEM, layer, prop, at, text)?;
    }
    let layer = find_layer_mut(&mut project, layer_id)?;
    let prop = layer.props.prop_mut(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
    match expression_change {
        Some(None) => prop.expr = None,
        Some(Some(text)) => prop.expr = Some(effectcraft_project::Expression { text, enabled: true }),
        None => {}
    }
    let Some(value) = params.get("value") else {
        if params.get("expression").is_none() {
            return Err("missing `value`".into());
        }
        let out = prop.value_at(at).to_json();
        *doc = store_doc(&project)?;
        return Ok(out);
    };
    let v = coerce(prop, value)?;
    if let Some(t) = time {
        if key || !prop.keys.is_empty() {
            if prop.keys.is_empty() && key {
                prop.set_animated(true, t);
            }
            prop.set_value_at(t, v);
        } else {
            prop.value = v;
        }
    } else {
        prop.value = v;
    }
    let out = prop.value_at(at).to_json();
    *doc = store_doc(&project)?;
    Ok(out)
}

/// Add or replace a keyframe on a layer property at `time` (seconds).
pub fn add_key(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let target = prop_target(params)?;
    let value = params.get("value").ok_or_else(|| "missing `value`".to_string())?;
    let t = time_of(params)?.ok_or_else(|| "missing `time`".to_string())?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    let prop = layer.props.prop_mut(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
    if prop.static_only {
        return Err(format!("property `{}` cannot be keyframed", prop.name));
    }
    let v = coerce(prop, value)?;
    let mut k = Keyframe::new(t, v);
    if prop.hold_only {
        k = k.hold();
    }
    effectcraft_keyframe::set_key(&mut prop.keys, k);
    let out = prop.value_at(t).to_json();
    *doc = store_doc(&project)?;
    Ok(json!({"keys": prop_keys_count(&project, layer_id, &target), "value": out}))
}

fn parse_ease_list(value: &Value, name: &str) -> Result<Vec<Ease>, String> {
    let entries = value.as_array().ok_or_else(|| format!("`{name}` must be an array of {{speed, influence}} objects"))?;
    entries
        .iter()
        .map(|entry| {
            let speed = entry.get("speed").and_then(Value::as_f64).filter(|speed| speed.is_finite()).unwrap_or(0.0);
            let influence = entry.get("influence").and_then(Value::as_f64).filter(|influence| influence.is_finite()).unwrap_or(1.0 / 6.0).clamp(0.0, 1.0);
            Ok(Ease { speed, influence })
        })
        .collect()
}

/// Paste copied keyframes onto a layer in one edit. Each entry names its property by `path` or
/// `uid`, has a tick `time` and `value`, and optionally carries `inInterp`, `outInterp`,
/// `inEase` and `outEase`.
pub fn paste_keys(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let entries = params.get("keys").and_then(Value::as_array).ok_or_else(|| "missing `keys` array".to_string())?;
    if entries.is_empty() {
        return Err("`keys` must contain at least one keyframe".into());
    }
    let layer = find_layer_mut(&mut project, layer_id)?;
    let mut pasted = 0usize;
    for entry in entries {
        let target = prop_target(entry)?;
        let prop = layer.props.prop_mut(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
        if prop.static_only {
            return Err(format!("property `{}` cannot be keyframed", prop.name));
        }
        let value = entry.get("value").ok_or_else(|| format!("key for `{target}` needs `value`"))?;
        let value = coerce(prop, value)?;
        let ticks = entry.get("time").and_then(Value::as_i64).ok_or_else(|| format!("key for `{target}` needs `time` in ticks"))?;
        let mut key = Keyframe::new(Tick(ticks), value);
        let parse_interp = |field: &str, current: Interp| -> Result<Interp, String> {
            let Some(label) = entry.get(field).and_then(Value::as_str) else { return Ok(current) };
            match label.to_ascii_lowercase().as_str() {
                "linear" => Ok(Interp::Linear),
                "hold" => Ok(Interp::Hold),
                "bezier" | "ease" | "easyease" => Ok(Interp::Bezier),
                other => Err(format!("unknown interpolation `{other}`")),
            }
        };
        key.in_interp = parse_interp("inInterp", key.in_interp)?;
        key.out_interp = parse_interp("outInterp", key.out_interp)?;
        if let Some(ease) = entry.get("inEase") {
            key.in_ease = parse_ease_list(ease, "inEase")?;
        }
        if let Some(ease) = entry.get("outEase") {
            key.out_ease = parse_ease_list(ease, "outEase")?;
        }
        effectcraft_keyframe::set_key(&mut prop.keys, key);
        pasted += 1;
    }
    *doc = store_doc(&project)?;
    Ok(json!({"pasted": pasted}))
}

/// Move several keyframes on a layer in one edit. Each entry has a property `uid`, a source
/// `fromTicks` and destination `toTicks`; every source key must exist.
pub fn move_keys(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let moves = params.get("moves").and_then(Value::as_array).ok_or_else(|| "missing `moves` array".to_string())?;
    if moves.is_empty() {
        return Err("`moves` must contain at least one keyframe".into());
    }
    let mut groups: std::collections::BTreeMap<u64, Vec<(i64, i64)>> = std::collections::BTreeMap::new();
    for entry in moves {
        let uid = entry.get("uid").and_then(Value::as_u64).ok_or_else(|| "each move needs property `uid`".to_string())?;
        let from = entry.get("fromTicks").and_then(Value::as_i64).ok_or_else(|| format!("move on property {uid} needs `fromTicks`"))?;
        let to = entry.get("toTicks").and_then(Value::as_i64).ok_or_else(|| format!("move on property {uid} needs `toTicks`"))?;
        if from < 0 || to < 0 {
            return Err("keyframe times must not be negative".into());
        }
        groups.entry(uid).or_default().push((from, to));
    }
    let layer = find_layer_mut(&mut project, layer_id)?;
    let mut moved = 0usize;
    for (uid, list) in groups {
        let prop = layer.props.find_mut(uid).ok_or_else(|| format!("no property uid {uid} on layer {layer_id}"))?;
        let mut keys = Vec::with_capacity(list.len());
        for (from, to) in list {
            let position = prop.keys.iter().position(|key| key.time.0 == from).ok_or_else(|| format!("no key at tick {from} on property {uid}"))?;
            let mut key = prop.keys.remove(position);
            key.time = Tick(to);
            keys.push(key);
            moved += 1;
        }
        for key in keys {
            effectcraft_keyframe::set_key(&mut prop.keys, key);
        }
    }
    *doc = store_doc(&project)?;
    Ok(json!({"moved": moved}))
}

/// Remove several keyframes on a layer in one edit (`keys`: `[{uid, timeTicks}]`).
pub fn remove_keys(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let entries = params.get("keys").and_then(Value::as_array).ok_or_else(|| "missing `keys` array".to_string())?;
    if entries.is_empty() {
        return Err("`keys` must contain at least one keyframe".into());
    }
    let mut groups: std::collections::BTreeMap<u64, Vec<i64>> = std::collections::BTreeMap::new();
    for entry in entries {
        let uid = entry.get("uid").and_then(Value::as_u64).ok_or_else(|| "each removed key needs property `uid`".to_string())?;
        let time = entry.get("timeTicks").and_then(Value::as_i64).ok_or_else(|| format!("removed key on property {uid} needs `timeTicks`"))?;
        groups.entry(uid).or_default().push(time);
    }
    let layer = find_layer_mut(&mut project, layer_id)?;
    let mut removed = 0usize;
    for (uid, times) in groups {
        let Some(prop) = layer.props.find_mut(uid) else { continue };
        let before = prop.keys.len();
        prop.keys.retain(|key| !times.contains(&key.time.0));
        removed += before - prop.keys.len();
    }
    if removed == 0 {
        return Err("no keyframe matched the selection".into());
    }
    *doc = store_doc(&project)?;
    Ok(json!({"removed": removed}))
}

fn prop_keys_count(project: &Project, layer_id: u64, target: &str) -> usize {
    project.comp(COMP_ITEM).and_then(|c| c.layer(LayerId(layer_id))).and_then(|l| l.props.prop(target)).map(|p| p.keys.len()).unwrap_or(0)
}

/// Remove a keyframe at `time` on a layer property.
pub fn remove_key(doc: &mut Value, layer_id: u64, params: &Value) -> Result<(), String> {
    let mut project = parse_doc(doc)?;
    let target = prop_target(params)?;
    let t = time_of(params)?.ok_or_else(|| "missing `time`".to_string())?;
    let layer = find_layer_mut(&mut project, layer_id)?;
    let prop = layer.props.prop_mut(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
    let before = prop.keys.len();
    prop.keys.retain(|k| k.time != t);
    if prop.keys.len() == before {
        return Err(format!("no key at that time on `{target}`"));
    }
    *doc = store_doc(&project)?;
    Ok(())
}

/// Move a keyframe on a layer property from `from` to `to`, keeping its value and easing.
pub fn move_key(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let target = prop_target(params)?;
    let from = match params.get("from").and_then(Value::as_f64) {
        Some(t) => Tick::from_seconds_f64(t),
        None => match params.get("fromTicks").and_then(Value::as_i64) {
            Some(t) => Tick(t),
            None => return Err("missing `from` (seconds)".into()),
        },
    };
    let to = match params.get("to").and_then(Value::as_f64) {
        Some(t) => Tick::from_seconds_f64(t),
        None => match params.get("toTicks").and_then(Value::as_i64) {
            Some(t) => Tick(t),
            None => return Err("missing `to` (seconds)".into()),
        },
    };
    let layer = find_layer_mut(&mut project, layer_id)?;
    let prop = layer.props.prop_mut(&target).ok_or_else(|| format!("no property `{target}` on layer {layer_id}"))?;
    let Some(pos) = prop.keys.iter().position(|k| k.time == from) else {
        return Err(format!("no key at that time on `{target}`"));
    };
    let mut key = prop.keys.remove(pos);
    key.time = to;
    effectcraft_keyframe::set_key(&mut prop.keys, key);
    let count = prop.keys.len();
    *doc = store_doc(&project)?;
    Ok(json!({"keys": count, "time": to.0}))
}

/// The compositing comp's size (its document pixels).
pub fn comp_size(doc: &Value) -> Result<(u32, u32), String> {
    let project = parse_doc(doc)?;
    project.comp(COMP_ITEM).map(|c| (c.width, c.height)).ok_or_else(|| "compositing comp is missing".to_string())
}

fn prop_f64(project: &Project, layer: &Layer, path: &str, time: Tick, default: f64) -> f64 {
    let _ = project;
    layer.props.prop(path).map(|p| p.value_at(time).as_f64()).unwrap_or(default)
}

fn prop_vec3(layer: &Layer, path: &str, time: Tick, default: [f64; 3]) -> [f64; 3] {
    layer.props.prop(path).map(|p| p.value_at(time).as_vec3()).unwrap_or(default)
}

/// The selected layer's transform box in comp pixels at `time`: its box size, position, scale,
/// rotation and four corners (top-left, top-right, bottom-right, bottom-left), for on-canvas
/// handles and the HUD.
pub fn layer_box(doc: &Value, layer_id: u64, time: Tick) -> Result<Value, String> {
    let project = parse_doc(doc)?;
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let layer = find_layer(&project, layer_id)?;
    let (cw, ch) = (f64::from(comp.width), f64::from(comp.height));
    let mut size = match &layer.source {
        LayerSource::Solid { item } | LayerSource::Footage { item } | LayerSource::Comp { item } => {
            project.item(*item).and_then(|i| i.dimensions()).map(|(w, h)| (f64::from(w), f64::from(h))).unwrap_or((cw, ch))
        }
        LayerSource::Shape => {
            let mut s = [cw * 0.3, ch * 0.3];
            let mut found = false;
            layer.props.walk("", &mut |_, p| {
                if !found && p.match_id == "size" && matches!(p.value, KV::Vec2(_)) {
                    let v = p.value_at(time).as_vec2();
                    if v[0] > 0.0 && v[1] > 0.0 {
                        s = v;
                        found = true;
                    }
                }
            });
            (s[0], s[1])
        }
        LayerSource::Text => {
            let (mut w, mut h) = (cw * 0.4, ch * 0.1);
            if let Some(text) = layer.props.prop("text/sourceText").map(|p| p.value_at(time))
                && let Some(t) = text.as_text()
            {
                let size = t.size.max(1.0);
                let lines: Vec<&str> = t.text.split(['\r', '\n']).collect();
                let longest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(1) as f64;
                w = (longest * size * 0.58).max(size * 0.5);
                h = (lines.len().max(1) as f64 * size * 1.2).max(size);
            }
            (w, h)
        }
        _ => (cw * 0.4, ch * 0.4),
    };
    let _ = &mut size;
    let (w, h) = size;
    let anchor = prop_vec3(layer, "transform/anchor", time, [w / 2.0, h / 2.0, 0.0]);
    let position = prop_vec3(layer, "transform/position", time, [cw / 2.0, ch / 2.0, 0.0]);
    let scale = prop_vec3(layer, "transform/scale", time, [100.0, 100.0, 100.0]);
    let rotation = prop_f64(&project, layer, "transform/rotation", time, 0.0);
    let sx = scale[0] / 100.0;
    let sy = scale[1] / 100.0;
    let (sin, cos) = rotation.to_radians().sin_cos();
    let offset = [(w / 2.0 - anchor[0]) * sx, (h / 2.0 - anchor[1]) * sy];
    let center = [position[0] + offset[0] * cos - offset[1] * sin, position[1] + offset[0] * sin + offset[1] * cos];
    let hx = w * sx / 2.0;
    let hy = h * sy / 2.0;
    let corner = |x: f64, y: f64| -> [f64; 2] { [center[0] + x * cos - y * sin, center[1] + x * sin + y * cos] };
    let corners = [corner(-hx, -hy), corner(hx, -hy), corner(hx, hy), corner(-hx, hy)];
    Ok(json!({
        "center": center,
        "position": [position[0], position[1]],
        "anchor": [anchor[0], anchor[1]],
        "size": [w, h],
        "scale": [scale[0], scale[1]],
        "rotation": rotation,
        "corners": corners,
        "opacity": prop_f64(&project, layer, "transform/opacity", time, 100.0),
    }))
}

/// Update any of a layer's transform properties in one edit (`x`, `y`, `scaleX`, `scaleY`,
/// `rotation`, `opacity`).
pub fn set_transform(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let time = time_of(params)?.unwrap_or(Tick::ZERO);
    let layer = find_layer_mut(&mut project, layer_id)?;
    if (params.get("x").is_some() || params.get("y").is_some())
        && let Some(p) = layer.props.prop_mut("transform/position")
    {
        let mut v = p.value_at(time).as_vec3();
        if let Some(x) = params.get("x").and_then(Value::as_f64) {
            v[0] = x;
        }
        if let Some(y) = params.get("y").and_then(Value::as_f64) {
            v[1] = y;
        }
        p.set_value_at(time, KV::Vec3(v));
    }
    if (params.get("scaleX").is_some() || params.get("scaleY").is_some())
        && let Some(p) = layer.props.prop_mut("transform/scale")
    {
        let mut v = p.value_at(time).as_vec3();
        if let Some(x) = params.get("scaleX").and_then(Value::as_f64) {
            v[0] = x.max(0.01);
        }
        if let Some(y) = params.get("scaleY").and_then(Value::as_f64) {
            v[1] = y.max(0.01);
        }
        p.set_value_at(time, KV::Vec3(v));
    }
    if let Some(rot) = params.get("rotation").and_then(Value::as_f64)
        && let Some(p) = layer.props.prop_mut("transform/rotation")
    {
        p.set_value_at(time, KV::Scalar(rot));
    }
    if let Some(op) = params.get("opacity").and_then(Value::as_f64)
        && let Some(p) = layer.props.prop_mut("transform/opacity")
    {
        p.set_value_at(time, KV::Scalar(op.clamp(0.0, 100.0)));
    }
    *doc = store_doc(&project)?;
    layer_box(doc, layer_id, time)
}

/// Resize a compositing document to `width` × `height` comp pixels, scaling layer positions,
/// anchors and scale so the layout keeps its relative place when the sequence changes size.
pub fn sync_dimensions(doc: &mut Value, width: u32, height: u32) -> Result<bool, String> {
    let width = width.clamp(2, 30_000);
    let height = height.clamp(2, 30_000);
    let mut project = parse_doc(doc)?;
    let Some(comp) = project.comp(COMP_ITEM) else { return Ok(false) };
    let (old_w, old_h) = (comp.width, comp.height);
    if (old_w, old_h) == (width, height) {
        return Ok(false);
    }
    let (sx, sy) = (f64::from(width) / f64::from(old_w.max(1)), f64::from(height) / f64::from(old_h.max(1)));
    let mut solid_sizes: Vec<(ItemId, u32, u32)> = Vec::new();
    let solid_dims: std::collections::BTreeMap<ItemId, (u32, u32)> = project
        .items
        .iter()
        .filter_map(|(id, it)| match &it.kind {
            effectcraft_project::ItemKind::Solid(s) => Some((*id, (s.width, s.height))),
            _ => None,
        })
        .collect();
    if let Some(comp) = project.comp_mut(COMP_ITEM) {
        comp.width = width;
        comp.height = height;
        for layer in comp.layers.iter_mut() {
            // Solid and footage layers scale through their source dimensions; shape/text layers
            // through their transform scale.
            let scale_with_comp = !matches!(layer.source, LayerSource::Solid { .. } | LayerSource::Footage { .. } | LayerSource::Comp { .. });
            let mut props = vec![("transform/position", [sx, sy, 1.0]), ("transform/anchor", [sx, sy, 1.0])];
            if scale_with_comp {
                props.push(("transform/scale", [sx, sy, 1.0]));
            }
            for (path, axes) in props {
                if let Some(p) = layer.props.prop_mut(path) {
                    let map = |v: &KV| -> KV {
                        match v {
                            KV::Vec3(a) => KV::Vec3([a[0] * axes[0], a[1] * axes[1], a[2] * axes[2]]),
                            KV::Vec2(a) => KV::Vec2([a[0] * axes[0], a[1] * axes[1]]),
                            KV::Scalar(v) => KV::Scalar(v * axes[0]),
                            other => other.clone(),
                        }
                    };
                    p.value = map(&p.value);
                    for k in &mut p.keys {
                        k.value = map(&k.value);
                        k.spatial_in = [k.spatial_in[0] * axes[0], k.spatial_in[1] * axes[1], k.spatial_in[2]];
                        k.spatial_out = [k.spatial_out[0] * axes[0], k.spatial_out[1] * axes[1], k.spatial_out[2]];
                    }
                }
            }
            if let LayerSource::Solid { item } = layer.source
                && let Some(&(w, h)) = solid_dims.get(&item)
            {
                solid_sizes.push((item, ((f64::from(w) * sx).round() as u32).max(2), ((f64::from(h) * sy).round() as u32).max(2)));
            }
        }
    }
    for (item, w, h) in solid_sizes {
        if let Some(effectcraft_project::Item { kind: effectcraft_project::ItemKind::Solid(s), .. }) = project.item_mut(item) {
            s.width = w;
            s.height = h;
        }
    }
    if let Some(effectcraft_project::Item { kind: effectcraft_project::ItemKind::Footage(f), .. }) = project.item_mut(SOURCE_ITEM) {
        f.width = width;
        f.height = height;
    }
    *doc = store_doc(&project)?;
    Ok(true)
}

/// The EffectCraft effects catalogue for the Effects picker, grouped as EffectCraft groups them.
pub fn effects_catalog() -> Value {
    let effects: Vec<Value> = effectcraft_effects::all().into_iter().map(|s| json!({"id": s.id, "name": s.name, "category": s.category})).collect();
    json!({"categories": effectcraft_effects::categories(), "effects": effects})
}

/// A FilmCraft clip frame handed to the compositor (linear premultiplied RGBA f32).
pub struct BaseFrame<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [f32],
}

/// The composited frame (linear premultiplied RGBA f32, row-major).
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<f32>,
}

struct BaseFootage<'a> {
    image: Option<Arc<RasterImage>>,
    external: Option<&'a dyn ExternalSource>,
}

impl BaseFootage<'_> {
    fn external_frame(&self, item: ItemId, t: Tick, width: u32, height: u32) -> Option<Arc<RasterImage>> {
        let external = self.external?;
        if item.0 < EXTERNAL_ITEM_BASE {
            return None;
        }
        let filmcraft_id = item.0 & !EXTERNAL_ITEM_BASE;
        let frame = external.frame(filmcraft_id, t, width, height)?;
        let image = to_srgb_premul(frame.width, frame.height, &frame.pixels, frame.width, frame.height).ok()?;
        Some(Arc::new(image))
    }
    fn footage_frame(&self, footage: &Footage, t: Tick, width: u32, height: u32) -> Option<Arc<RasterImage>> {
        let external = self.external?;
        if footage.path.is_empty() {
            return None;
        }
        let frame = external.footage(&footage.path, t, width, height)?;
        let image = to_srgb_premul(frame.width, frame.height, &frame.pixels, frame.width, frame.height).ok()?;
        Some(Arc::new(image))
    }
}

impl FootageSource for BaseFootage<'_> {
    fn frame(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<RasterImage>> {
        if item == SOURCE_ITEM {
            self.image.clone()
        } else if item.0 >= EXTERNAL_ITEM_BASE {
            self.external_frame(item, t, footage.width, footage.height)
        } else {
            self.footage_frame(footage, t, footage.width, footage.height)
        }
    }
    fn frame_at_size(&self, item: ItemId, footage: &Footage, t: Tick, width: u32, height: u32) -> Option<Arc<RasterImage>> {
        if item == SOURCE_ITEM {
            self.image.clone()
        } else if item.0 >= EXTERNAL_ITEM_BASE {
            self.external_frame(item, t, width, height)
        } else {
            self.footage_frame(footage, t, width, height)
        }
    }
    fn recording(&self, reads: &effectcraft_render::reads::ReadLog, f: &mut dyn FnMut()) {
        reads.mark_incomplete();
        f()
    }
}

fn to_srgb_premul(width: u32, height: u32, px: &[f32], target_w: u32, target_h: u32) -> Result<RasterImage, String> {
    let count = (width as usize).saturating_mul(height as usize);
    if px.len() < count.saturating_mul(4) {
        return Err("base frame pixel buffer is smaller than its dimensions".into());
    }
    let mut img = RasterImage::new(width, height);
    for i in 0..count {
        let p = &px[i * 4..i * 4 + 4];
        let a = p[3].clamp(0.0, 1.0);
        let mut out = [0.0f32; 4];
        if a > 1e-6 {
            for k in 0..3 {
                let straight = (p[k] / a).max(0.0);
                out[k] = linear_to_srgb(straight.min(1.0)) * a;
            }
        }
        out[3] = a;
        img.data[i] = out;
    }
    if (width, height) == (target_w, target_h) { Ok(img) } else { Ok(resample(&img, target_w.max(1), target_h.max(1))) }
}

fn from_srgb_premul(img: &RasterImage) -> RenderedFrame {
    let mut pixels = Vec::with_capacity(img.data.len() * 4);
    for p in &img.data {
        let a = p[3].clamp(0.0, 1.0);
        if a > 1e-6 {
            for k in 0..3 {
                let straight = (p[k] / a).clamp(0.0, 1.0);
                pixels.push(srgb_to_linear(straight) * a);
            }
        } else {
            pixels.extend_from_slice(&[0.0, 0.0, 0.0]);
        }
        pixels.push(a);
    }
    RenderedFrame { width: img.width, height: img.height, pixels }
}

/// The viewer 3D views exposed by the compositing preview (mirrors EffectCraft's View3D without
/// exposing the vendored type across the engine boundary).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ViewPreset {
    ActiveCamera,
    Default,
    Front,
    Left,
    Top,
    Back,
    Right,
    Bottom,
    Custom1,
    Custom2,
    Custom3,
}

impl ViewPreset {
    pub const ALL: [ViewPreset; 11] = [
        ViewPreset::ActiveCamera,
        ViewPreset::Default,
        ViewPreset::Front,
        ViewPreset::Left,
        ViewPreset::Top,
        ViewPreset::Back,
        ViewPreset::Right,
        ViewPreset::Bottom,
        ViewPreset::Custom1,
        ViewPreset::Custom2,
        ViewPreset::Custom3,
    ];
    pub fn id(self) -> &'static str {
        match self {
            ViewPreset::ActiveCamera => "activeCamera",
            ViewPreset::Default => "default",
            ViewPreset::Front => "front",
            ViewPreset::Left => "left",
            ViewPreset::Top => "top",
            ViewPreset::Back => "back",
            ViewPreset::Right => "right",
            ViewPreset::Bottom => "bottom",
            ViewPreset::Custom1 => "custom1",
            ViewPreset::Custom2 => "custom2",
            ViewPreset::Custom3 => "custom3",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ViewPreset::ActiveCamera => "Active Camera",
            ViewPreset::Default => "Default",
            ViewPreset::Front => "Front",
            ViewPreset::Left => "Left",
            ViewPreset::Top => "Top",
            ViewPreset::Back => "Back",
            ViewPreset::Right => "Right",
            ViewPreset::Bottom => "Bottom",
            ViewPreset::Custom1 => "Custom View 1",
            ViewPreset::Custom2 => "Custom View 2",
            ViewPreset::Custom3 => "Custom View 3",
        }
    }
    pub fn from_id(text: &str) -> Option<ViewPreset> {
        let key: String = text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
        ViewPreset::ALL.into_iter().find(|v| {
            let label: String = v.label().chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
            v.id().eq_ignore_ascii_case(&key) || label == key
        })
    }
    fn view3d(self) -> effectcraft_render::three_d::View3D {
        match self {
            ViewPreset::ActiveCamera => effectcraft_render::three_d::View3D::ActiveCamera,
            ViewPreset::Default => effectcraft_render::three_d::View3D::Default,
            ViewPreset::Front => effectcraft_render::three_d::View3D::Front,
            ViewPreset::Left => effectcraft_render::three_d::View3D::Left,
            ViewPreset::Top => effectcraft_render::three_d::View3D::Top,
            ViewPreset::Back => effectcraft_render::three_d::View3D::Back,
            ViewPreset::Right => effectcraft_render::three_d::View3D::Right,
            ViewPreset::Bottom => effectcraft_render::three_d::View3D::Bottom,
            ViewPreset::Custom1 => effectcraft_render::three_d::View3D::Custom1,
            ViewPreset::Custom2 => effectcraft_render::three_d::View3D::Custom2,
            ViewPreset::Custom3 => effectcraft_render::three_d::View3D::Custom3,
        }
    }
}

/// A 3D view or camera override for one preview render.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewOverride {
    pub preset: ViewPreset,
    pub camera: Option<u64>,
}

fn exposed_control_info(control: &EgControl, comp: &Comp) -> Option<Value> {
    let EgKind::Property { layer, prop, .. } = &control.kind else { return None };
    let property = comp.layer(*layer)?.props.find(*prop)?;
    let control_type = essential::effective_type(control, property);
    Some(json!({
        "id": control.id,
        "name": control.name,
        "kind": "property",
        "layer": layer.0,
        "prop": prop,
        "controlType": control_type.map(|t| t.label()),
        "value": property.value.to_json(),
        "path": comp.layer(*layer)?.props.match_path_of(*prop),
    }))
}

/// The exposed controls (Essential Graphics) defined on a compositing document.
pub fn exposed_controls(doc: &Value) -> Result<Vec<Value>, String> {
    let project = parse_doc(doc)?;
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let Some(eg) = &comp.essential else { return Ok(Vec::new()) };
    Ok(eg.flat().iter().filter_map(|control| exposed_control_info(control, comp)).collect())
}

/// Expose a layer property in the composition's exposed controls (Essential Graphics).
pub fn add_exposed_control(doc: &mut Value, params: &Value) -> Result<Value, String> {
    let layer_id = params.get("layer").and_then(Value::as_u64).ok_or_else(|| "missing `layer`".to_string())?;
    let prop_uid = params.get("uid").or_else(|| params.get("prop")).and_then(Value::as_u64).ok_or_else(|| "missing `uid` (property uid)".to_string())?;
    let as_type = match params.get("asType").or_else(|| params.get("controlType")).and_then(Value::as_str) {
        Some(text) => Some(ControlType::parse(text).ok_or_else(|| format!("unknown control type `{text}`"))?),
        None => None,
    };
    let mut project = parse_doc(doc)?;
    let (natural_name, natural_type) = {
        let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
        let layer = comp.layer(LayerId(layer_id)).ok_or_else(|| format!("no compositing layer {layer_id}"))?;
        let property = layer.props.find(prop_uid).ok_or_else(|| format!("no property uid {prop_uid} on layer {layer_id}"))?;
        (property.name.clone(), essential::control_type(property))
    };
    if natural_type.is_none() {
        return Err("this property cannot be exposed as an exposed control".into());
    }
    if let Some(t) = as_type {
        let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
        let property = comp.layer(LayerId(layer_id)).and_then(|l| l.props.find(prop_uid)).ok_or_else(|| "property vanished".to_string())?;
        if !essential::can_show_as(property, t) {
            return Err(format!("property `{natural_name}` cannot be shown as a {} control", t.label()));
        }
    }
    let id = {
        let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
        let eg = comp.essential.get_or_insert_with(EssentialGraphics::default);
        if let Some(existing) = eg.control_for_as(LayerId(layer_id), prop_uid, as_type) {
            existing.id
        } else {
            let id = eg.flat().iter().map(|c| c.id).max().unwrap_or(0) + 1;
            let name = params.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).map(str::to_string).unwrap_or(natural_name);
            let control = EgControl { id, name, kind: EgKind::Property { layer: LayerId(layer_id), prop: prop_uid, links: Vec::new() }, as_type };
            eg.controls.push(control);
            id
        }
    };
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let info = comp.essential.as_ref().and_then(|eg| eg.find(id)).and_then(|c| exposed_control_info(c, comp)).unwrap_or(Value::Null);
    *doc = store_doc(&project)?;
    Ok(info)
}

/// Rename or remove an exposed control (`id` needed; `name` renames).
pub fn update_exposed_control(doc: &mut Value, params: &Value) -> Result<Value, String> {
    let id = params.get("id").and_then(Value::as_u64).ok_or_else(|| "missing `id` (exposed control id)".to_string())?;
    let mut project = parse_doc(doc)?;
    {
        let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
        let eg = comp.essential.as_mut().ok_or_else(|| "this composition has no exposed controls".to_string())?;
        let control = eg.find_mut(id).ok_or_else(|| format!("no exposed control {id}"))?;
        if let Some(name) = params.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()) {
            control.name = name.to_string();
        }
    }
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let info = comp.essential.as_ref().and_then(|eg| eg.find(id)).and_then(|c| exposed_control_info(c, comp)).unwrap_or(Value::Null);
    *doc = store_doc(&project)?;
    Ok(info)
}

/// Remove an exposed control; returns the removed id.
pub fn remove_exposed_control(doc: &mut Value, id: u64) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let comp = project.comp_mut(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let eg = comp.essential.as_mut().ok_or_else(|| "this composition has no exposed controls".to_string())?;
    eg.remove(id).ok_or_else(|| format!("no exposed control {id}"))?;
    *doc = store_doc(&project)?;
    Ok(json!({"removed": id}))
}

/// The motion trackers of a layer.
pub fn trackers(doc: &Value, layer_id: u64) -> Result<Vec<Value>, String> {
    let project = parse_doc(doc)?;
    let layer = find_layer(&project, layer_id)?;
    Ok(layer
        .trackers()
        .map(|(group, settings)| {
            let points: Vec<Value> = group
                .track_points()
                .map(|point| {
                    let pair = |key: &str| point.prop(key).map(|p| p.value.as_vec2()).unwrap_or([0.0, 0.0]);
                    let confidence = point.prop("confidence").map(|p| p.value.as_f64()).unwrap_or(0.0);
                    let keys = point.prop("featureCenter").map(|p| p.keys.len()).unwrap_or(0);
                    json!({
                        "uid": point.uid,
                        "name": point.name,
                        "featureCenter": pair("featureCenter"),
                        "featureSize": pair("featureSize"),
                        "searchOffset": pair("searchOffset"),
                        "searchSize": pair("searchSize"),
                        "confidence": confidence,
                        "keys": keys,
                    })
                })
                .collect();
            json!({
                "uid": group.uid,
                "name": group.name,
                "kind": settings.kind.id(),
                "kindLabel": settings.kind.label(),
                "rotation": settings.rotation,
                "scale": settings.scale,
                "target": settings.target.map(|l| l.0),
                "channel": settings.options.channel.label(),
                "threshold": settings.options.threshold,
                "points": points,
            })
        })
        .collect())
}

/// Add a motion tracker to a layer. `kind` is Transform, Stabilize, Affine, Perspective or Raw.
pub fn add_tracker(doc: &mut Value, layer_id: u64, params: &Value) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let (cw, ch) = project.comp(COMP_ITEM).map(|c| (f64::from(c.width), f64::from(c.height))).ok_or_else(|| "compositing comp is missing".to_string())?;
    let kind = match params.get("kind").and_then(Value::as_str) {
        Some(text) => TrackKind::from_name(text).ok_or_else(|| format!("unknown tracker kind `{text}`"))?,
        None => TrackKind::Transform,
    };
    let mut settings = TrackerSettings::new(kind);
    settings.rotation = params.get("rotation").and_then(Value::as_bool).unwrap_or(false);
    settings.scale = params.get("scale").and_then(Value::as_bool).unwrap_or(false);
    if let Some(target) = params.get("target").and_then(Value::as_u64) {
        let exists = project.comp(COMP_ITEM).is_some_and(|c| c.layer(LayerId(target)).is_some());
        if !exists {
            return Err(format!("no layer {target} to use as tracker target"));
        }
        settings.target = Some(LayerId(target));
    }
    let count = {
        let layer = find_layer(&project, layer_id)?;
        layer.trackers().count()
    };
    let name = params.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| format!("Tracker {}", count + 1));
    let point_count = settings.point_count();
    let points = tracking_tree::default_points(kind, point_count, [cw, ch]);
    let mut next = project.next_id.max(1);
    let mut ids = Ids(&mut next);
    let needs_root = find_layer(&project, layer_id)?.motion_trackers().is_none();
    let root = needs_root.then(|| tracking_tree::motion_trackers(&mut ids));
    let group = tracking_tree::tracker(&mut ids, &name, settings, &points);
    project.next_id = next;
    let layer = find_layer_mut(&mut project, layer_id)?;
    if let Some(root) = root {
        layer.props.children.insert(0, root.into());
    }
    let root = layer.props.sub_mut("motionTrackers").ok_or_else(|| "motionTrackers group vanished".to_string())?;
    root.children.push(group.into());
    let info = trackers(&store_doc(&project)?, layer_id)?.into_iter().find(|t| t["name"] == json!(name)).unwrap_or(Value::Null);
    *doc = store_doc(&project)?;
    Ok(info)
}

/// One preview frame handed to the tracker.
pub struct TrackerFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn tracker_images(frames: &[TrackerFrame]) -> Result<Vec<RasterImage>, String> {
    let mut out = Vec::with_capacity(frames.len());
    for frame in frames {
        let count = (frame.width as usize).saturating_mul(frame.height as usize);
        if frame.rgba.len() < count * 4 {
            return Err("tracker frame has fewer pixels than its size".into());
        }
        let mut image = RasterImage::new(frame.width, frame.height);
        for i in 0..count {
            let p = &frame.rgba[i * 4..i * 4 + 4];
            let r = f32::from(p[0]) / 255.0;
            let g = f32::from(p[1]) / 255.0;
            let b = f32::from(p[2]) / 255.0;
            let a = f32::from(p[3]) / 255.0;
            image.data[i] = [r, g, b, a];
        }
        out.push(image);
    }
    Ok(out)
}

/// Track one tracker's points through preview frames at the given times, writing Feature Center and
/// Confidence keyframes into the tracker's Track Point groups.
pub fn track_layer_frames(doc: &mut Value, layer_id: u64, tracker_uid: u64, frames: &[TrackerFrame], times: &[Tick]) -> Result<Value, String> {
    if frames.is_empty() || frames.len() != times.len() {
        return Err("tracking needs the same non-zero number of frames and times".into());
    }
    let mut project = parse_doc(doc)?;
    let (opts, specs) = {
        let layer = find_layer(&project, layer_id)?;
        let (group, settings) = layer.tracker(tracker_uid).ok_or_else(|| format!("no tracker {tracker_uid} on layer {layer_id}"))?;
        let mut specs = Vec::new();
        for point in group.track_points() {
            let pair = |key: &str| point.prop(key).map(|p| p.value.as_vec2()).unwrap_or([0.0, 0.0]);
            specs.push(effectcraft_track::PointSpec {
                center: pair("featureCenter"),
                feature_size: pair("featureSize"),
                search_offset: pair("searchOffset"),
                search_size: pair("searchSize"),
            });
        }
        (settings.options.clone(), specs)
    };
    if specs.is_empty() {
        return Err("this tracker has no track points".into());
    }
    let images = tracker_images(frames)?;
    let first = effectcraft_track::Frame::new(&images[0]);
    let mut tracker = effectcraft_track::Tracker::new(opts, &specs, &first);
    let mut per_point: Vec<Vec<(Tick, [f64; 2], f64)>> = specs.iter().map(|s| vec![(times[0], s.center, 100.0)]).collect();
    for (frame_index, image) in images.iter().enumerate().skip(1) {
        let frame = effectcraft_track::Frame::new(image);
        let results = tracker.step(&frame);
        for (index, result) in results.into_iter().enumerate() {
            if let Some(rows) = per_point.get_mut(index) {
                rows.push((times[frame_index], result.center, result.confidence));
            }
        }
    }
    let layer = find_layer_mut(&mut project, layer_id)?;
    let group = layer
        .props
        .sub_mut("motionTrackers")
        .and_then(|root| {
            root.children.iter_mut().find_map(|n| match n {
                effectcraft_project::Node::Group(g) if g.uid == tracker_uid => Some(g),
                _ => None,
            })
        })
        .ok_or_else(|| format!("tracker {tracker_uid} vanished"))?;
    let mut point_groups: Vec<&mut effectcraft_project::PropGroup> = group
        .children
        .iter_mut()
        .filter_map(|n| match n {
            effectcraft_project::Node::Group(g) if g.match_id == tracking_tree::TRACK_POINT => Some(g),
            _ => None,
        })
        .collect();
    for (index, rows) in per_point.iter().enumerate() {
        if let Some(point) = point_groups.get_mut(index) {
            if let Some(prop) = point.prop_mut("featureCenter") {
                prop.keys.clear();
                for &(time, center, _) in rows {
                    effectcraft_keyframe::set_key(&mut prop.keys, Keyframe::new(time, KV::Vec2(center)));
                }
            }
            if let Some(prop) = point.prop_mut("confidence") {
                prop.keys.clear();
                for &(time, _, confidence) in rows {
                    effectcraft_keyframe::set_key(&mut prop.keys, Keyframe::new(time, KV::Scalar(confidence)));
                }
            }
        }
    }
    let _ = group;
    *doc = store_doc(&project)?;
    Ok(json!({"frames": frames.len(), "points": specs.len()}))
}

fn layer_source_size(project: &Project, layer: &Layer) -> [f64; 2] {
    let comp = project.comp(COMP_ITEM);
    let (cw, ch) = comp.map(|c| (f64::from(c.width), f64::from(c.height))).unwrap_or((1920.0, 1080.0));
    match &layer.source {
        LayerSource::Solid { item } | LayerSource::Footage { item } | LayerSource::Comp { item } => {
            project.item(*item).and_then(|i| i.dimensions()).map(|(w, h)| [f64::from(w), f64::from(h)]).unwrap_or([cw, ch])
        }
        _ => [cw, ch],
    }
}

fn layer_transform_matrix(layer: &Layer) -> effectcraft_track::Homography {
    let anchor = layer.props.prop("transform/anchor").map(|p| p.value.as_vec3()).unwrap_or([0.0; 3]);
    let position = layer.props.prop("transform/position").map(|p| p.value.as_vec3()).unwrap_or([0.0; 3]);
    let rotation = layer.props.prop("transform/rotation").map(|p| p.value.as_f64()).unwrap_or(0.0);
    let scale = layer.props.prop("transform/scale").map(|p| p.value.as_vec3()).unwrap_or([100.0; 3]);
    let (sx, sy) = (scale[0] / 100.0, scale[1] / 100.0);
    let (sin, cos) = rotation.to_radians().sin_cos();
    let (a00, a01, a10, a11) = (cos * sx, -sin * sy, sin * sx, cos * sy);
    let tx = position[0] - (a00 * anchor[0] + a01 * anchor[1]);
    let ty = position[1] - (a10 * anchor[0] + a11 * anchor[1]);
    effectcraft_track::Homography([[a00, a01, tx], [a10, a11, ty], [0.0, 0.0, 1.0]])
}

fn has_corner_pin(layer: &Layer) -> bool {
    layer.props.sub("effects").is_some_and(|g| g.groups().any(|e| matches!(&e.kind, GroupKind::Effect { effect } if effect == "ec.distort.cornerpin")))
}

/// Apply a tracker's solved motion to a target layer: Position (and Rotation/Scale when the
/// tracker was created with those options) for Transform/Stabilize, or a keyed Corner Pin effect
/// for Parallel/Perspective corner-pin trackers.
pub fn apply_tracker(doc: &mut Value, layer_id: u64, tracker_uid: u64, target_layer_id: u64) -> Result<Value, String> {
    let mut project = parse_doc(doc)?;
    let (settings, samples) = {
        let layer = find_layer(&project, layer_id)?;
        let (group, settings) = layer.tracker(tracker_uid).ok_or_else(|| format!("no tracker {tracker_uid} on layer {layer_id}"))?;
        let points: Vec<Vec<(Tick, [f64; 2])>> = group
            .track_points()
            .map(|point| -> Vec<(Tick, [f64; 2])> {
                point
                    .prop("featureCenter")
                    .map(|p| {
                        p.keys
                            .iter()
                            .filter_map(|k| match &k.value {
                                KV::Vec2(v) => Some((k.time, *v)),
                                _ => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .filter(|rows| !rows.is_empty())
            .collect();
        if points.is_empty() {
            return Err("this tracker has no tracked keys; run compositing.tracker.track first".into());
        }
        let len = points.iter().map(Vec::len).min().unwrap_or(0);
        let samples: Vec<Vec<(Tick, [f64; 2])>> = points
            .into_iter()
            .map(|mut rows| {
                rows.truncate(len);
                rows
            })
            .collect();
        (settings.clone(), samples)
    };
    if samples.is_empty() || samples[0].is_empty() {
        return Err("this tracker has no tracked keys; run compositing.tracker.track first".into());
    }
    let kind = settings.kind;
    let times: Vec<Tick> = samples[0].iter().map(|r| r.0).collect();
    let src: Vec<[f64; 2]> = samples.iter().map(|r| r[0].1).collect();
    let frames: Vec<Vec<[f64; 2]>> = (0..times.len()).map(|i| samples.iter().map(|r| r[i].1).collect()).collect();
    let corner_kind = matches!(kind, TrackKind::Affine | TrackKind::Perspective);
    let wants_shape = settings.rotation || settings.scale;
    if (kind == TrackKind::Affine && src.len() < 3) || (kind == TrackKind::Perspective && src.len() < 4) {
        return Err(format!("{} tracking needs {} tracked points", kind.label(), if kind == TrackKind::Affine { 3 } else { 4 }));
    }
    if !corner_kind && wants_shape && src.len() < 2 {
        return Err("rotation/scale tracking needs at least 2 tracked points".into());
    }
    let use_shape = !corner_kind && wants_shape && src.len() >= 2;
    let model = if kind == TrackKind::Affine {
        effectcraft_track::fit::Model::Affine
    } else if kind == TrackKind::Perspective {
        effectcraft_track::fit::Model::Homography
    } else if use_shape {
        effectcraft_track::fit::Model::Similarity
    } else {
        effectcraft_track::fit::Model::Translation
    };
    let invert = kind == TrackKind::Stabilize;
    let mut transforms = Vec::with_capacity(times.len());
    for dst in &frames {
        let mut h =
            effectcraft_track::fit::least_squares(model, &src, dst).ok_or_else(|| "could not solve the tracker motion from the tracked points".to_string())?;
        if invert {
            h = h.inverse().ok_or_else(|| "the tracked motion cannot be inverted for stabilization".to_string())?;
        }
        transforms.push(h);
    }
    if corner_kind {
        let (w, h) = {
            let target = find_layer(&project, target_layer_id)?;
            let [w, h] = layer_source_size(&project, target);
            (w, h)
        };
        let layer_t = {
            let target = find_layer(&project, target_layer_id)?;
            layer_transform_matrix(target)
        };
        let layer_inv = layer_t.inverse().ok_or_else(|| "target layer transform is singular".to_string())?;
        let corners = [[0.0, 0.0], [w, 0.0], [0.0, h], [w, h]];
        let corner_props = ["ul", "ur", "ll", "lr"];
        let pins: Vec<[KV; 4]> = transforms
            .iter()
            .map(|h| {
                let g = layer_inv.then_after(&h.then_after(&layer_t));
                corners.map(|c| {
                    let pin = g.apply(c);
                    KV::Vec2([pin[0], pin[1]])
                })
            })
            .collect();
        let spec = effectcraft_effects::lookup("ec.distort.cornerpin").ok_or_else(|| "Corner Pin effect is unavailable".to_string())?;
        let needs_effect = {
            let target = find_layer(&project, target_layer_id)?;
            !has_corner_pin(target)
        };
        let new_group = if needs_effect {
            let mut next = project.next_id.max(1);
            let group = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [w, h]);
            project.next_id = next;
            Some(group)
        } else {
            None
        };
        let target = find_layer_mut(&mut project, target_layer_id)?;
        if let Some(group) = new_group {
            let effects = target.props.sub_mut("effects").ok_or_else(|| "target layer cannot carry effects".to_string())?;
            effects.children.push(group.into());
        }
        let fx = target
            .props
            .sub_mut("effects")
            .and_then(|g| {
                g.children.iter_mut().find_map(|n| match n {
                    effectcraft_project::Node::Group(g) if matches!(&g.kind, GroupKind::Effect { effect } if effect == "ec.distort.cornerpin") => Some(g),
                    _ => None,
                })
            })
            .ok_or_else(|| "Corner Pin effect vanished".to_string())?;
        let count = times.len();
        for (ci, key) in corner_props.iter().enumerate() {
            let prop = fx.prop_mut(key).ok_or_else(|| format!("Corner Pin property `{key}` is missing"))?;
            prop.keys.clear();
            for (i, time) in times.iter().enumerate() {
                effectcraft_keyframe::set_key(&mut prop.keys, Keyframe::new(*time, pins[i][ci].clone()));
            }
        }
        *doc = store_doc(&project)?;
        return Ok(json!({
            "layer": target_layer_id,
            "kind": kind.id(),
            "effect": "ec.distort.cornerpin",
            "corners": 4,
            "keys": count,
        }));
    }
    let target = find_layer_mut(&mut project, target_layer_id)?;
    let base_pos = target.props.prop("transform/position").map(|p| p.value.as_vec3()).unwrap_or([0.0; 3]);
    let base_rot = target.props.prop("transform/rotation").map(|p| p.value.as_f64()).unwrap_or(0.0);
    let base_scale = target.props.prop("transform/scale").map(|p| p.value.as_vec3()).unwrap_or([100.0; 3]);
    let mut positions = Vec::with_capacity(times.len());
    let mut rotations = Vec::with_capacity(times.len());
    let mut scales = Vec::with_capacity(times.len());
    let mut prev_rotation = 0.0;
    for h in &transforms {
        let p = h.apply([base_pos[0], base_pos[1]]);
        positions.push(KV::Vec3([p[0], p[1], base_pos[2]]));
        if use_shape {
            let angle = h.0[1][0].atan2(h.0[0][0]).to_degrees();
            let unwrapped = effectcraft_track::unwrap_degrees(prev_rotation, angle);
            prev_rotation = unwrapped;
            rotations.push(KV::Scalar(base_rot + unwrapped));
            let ratio = h.0[0][0].hypot(h.0[1][0]).clamp(0.01, 100.0);
            scales.push(KV::Vec3([base_scale[0] * ratio, base_scale[1] * ratio, base_scale[2]]));
        }
    }
    let mut count = 0usize;
    if settings.position
        && let Some(position) = target.props.prop_mut("transform/position")
    {
        position.keys.clear();
        for (time, value) in times.iter().zip(&positions) {
            effectcraft_keyframe::set_key(&mut position.keys, Keyframe::new(*time, value.clone()));
        }
        count = count.max(position.keys.len());
    }
    if use_shape
        && settings.rotation
        && let Some(rotation) = target.props.prop_mut("transform/rotation")
    {
        rotation.keys.clear();
        for (time, value) in times.iter().zip(&rotations) {
            effectcraft_keyframe::set_key(&mut rotation.keys, Keyframe::new(*time, value.clone()));
        }
        count = count.max(rotation.keys.len());
    }
    if use_shape
        && settings.scale
        && let Some(scale) = target.props.prop_mut("transform/scale")
    {
        scale.keys.clear();
        for (time, value) in times.iter().zip(&scales) {
            effectcraft_keyframe::set_key(&mut scale.keys, Keyframe::new(*time, value.clone()));
        }
        count = count.max(scale.keys.len());
    }
    *doc = store_doc(&project)?;
    Ok(json!({
        "layer": target_layer_id,
        "kind": kind.id(),
        "keys": count,
        "position": settings.position,
        "rotation": use_shape && settings.rotation,
        "scale": use_shape && settings.scale,
    }))
}

/// Render a clip's compositing document at comp-local time `time` and output `scale`, with the
/// clip's own picture as the `Source` layer. `None` base renders the document over transparency
/// (a compositing-only preview).
pub fn render(doc: &Value, time: Tick, scale: f64, base: Option<BaseFrame<'_>>) -> Result<RenderedFrame, String> {
    let project = parse_doc(doc)?;
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let scale = if scale.is_finite() && scale > 0.0 { scale.clamp(1.0 / 64.0, 1.0) } else { 1.0 };
    let out_w = ((f64::from(comp.width) * scale).round() as u32).max(1);
    let out_h = ((f64::from(comp.height) * scale).round() as u32).max(1);
    render_project(&project, out_w, out_h, time, base, None, None)
}

/// Render a clip's compositing document to a `width` × `height` output (for example the
/// sequence's current frame size, even after the sequence was resized after the document was
/// created). The composition is scaled to cover the output, then resampled when the aspect
/// differs.
pub fn render_to(doc: &Value, time: Tick, width: u32, height: u32, base: Option<BaseFrame<'_>>) -> Result<RenderedFrame, String> {
    render_to_with_view(doc, time, width, height, base, None)
}

/// [`render_to`] with a 3D view or camera layer override for previews.
pub fn render_to_with_view(
    doc: &Value,
    time: Tick,
    width: u32,
    height: u32,
    base: Option<BaseFrame<'_>>,
    view: Option<ViewOverride>,
) -> Result<RenderedFrame, String> {
    render_to_with_sources(doc, time, width, height, base, view, None)
}

/// [`render_to_with_view`] with a host resolver for nested composition/media layers.
pub fn render_to_with_sources(
    doc: &Value,
    time: Tick,
    width: u32,
    height: u32,
    base: Option<BaseFrame<'_>>,
    view: Option<ViewOverride>,
    external: Option<&dyn ExternalSource>,
) -> Result<RenderedFrame, String> {
    let project = parse_doc(doc)?;
    let out_w = width.max(1);
    let out_h = height.max(1);
    render_project(&project, out_w, out_h, time, base, view, external)
}

fn render_project(
    project: &Project,
    out_w: u32,
    out_h: u32,
    time: Tick,
    base: Option<BaseFrame<'_>>,
    view: Option<ViewOverride>,
    external: Option<&dyn ExternalSource>,
) -> Result<RenderedFrame, String> {
    let comp = project.comp(COMP_ITEM).ok_or_else(|| "compositing comp is missing".to_string())?;
    let scale = if comp.width > 0 { f64::from(out_w) / f64::from(comp.width) } else { 1.0 };
    let scale = if scale.is_finite() && scale > 0.0 { scale.clamp(1.0 / 64.0, 8.0) } else { 1.0 };
    let tw = ((f64::from(comp.width) * scale).round() as u32).max(1);
    let th = ((f64::from(comp.height) * scale).round() as u32).max(1);
    let base_image = match base {
        Some(b) => Some(Arc::new(to_srgb_premul(b.width, b.height, b.pixels, tw, th)?)),
        None => None,
    };
    let footage = BaseFootage { image: base_image, external };
    let mut opts = RenderOpts { scale, motion_blur: true, guides: false, draft: false, backend: Backend::Cpu, ..Default::default() };
    if let Some(view) = view {
        if view.preset == ViewPreset::ActiveCamera {
            opts.camera = view.camera.map(LayerId).filter(|id| comp.layer(*id).is_some_and(|l| l.is_camera()));
        } else {
            opts.view = Some(effectcraft_render::three_d::default_view_cam(view.preset.view3d(), f64::from(comp.width), f64::from(comp.height)).state());
        }
    }
    let expressions = expression::SimpleExpressions;
    let mut renderer = Renderer::new(project, &footage, opts);
    renderer.expr = Some(&expressions);
    let mut image = renderer.comp_frame(COMP_ITEM, time);
    if (image.width, image.height) != (out_w, out_h) {
        image = resample(&image, out_w, out_h);
    }
    Ok(from_srgb_premul(&image))
}

/// Test and preview helper: render to sRGB RGBA8 over black.
pub fn render_rgba8(doc: &Value, time: Tick, scale: f64, base: Option<BaseFrame<'_>>) -> Result<(u32, u32, Vec<u8>), String> {
    let frame = render(doc, time, scale, base)?;
    Ok(frame_to_rgba8(frame))
}

/// [`render_to`] as sRGB RGBA8 over black.
pub fn render_to_rgba8(doc: &Value, time: Tick, width: u32, height: u32, base: Option<BaseFrame<'_>>) -> Result<(u32, u32, Vec<u8>), String> {
    let frame = render_to(doc, time, width, height, base)?;
    Ok(frame_to_rgba8(frame))
}

/// [`render_to_with_view`] as sRGB RGBA8 over black.
pub fn render_to_rgba8_with_view(
    doc: &Value,
    time: Tick,
    width: u32,
    height: u32,
    base: Option<BaseFrame<'_>>,
    view: Option<ViewOverride>,
) -> Result<(u32, u32, Vec<u8>), String> {
    let frame = render_to_with_view(doc, time, width, height, base, view)?;
    Ok(frame_to_rgba8(frame))
}

/// [`render_to_with_sources`] as sRGB RGBA8 over black.
pub fn render_to_rgba8_with_sources(
    doc: &Value,
    time: Tick,
    width: u32,
    height: u32,
    base: Option<BaseFrame<'_>>,
    view: Option<ViewOverride>,
    external: Option<&dyn ExternalSource>,
) -> Result<(u32, u32, Vec<u8>), String> {
    let frame = render_to_with_sources(doc, time, width, height, base, view, external)?;
    Ok(frame_to_rgba8(frame))
}

fn frame_to_rgba8(frame: RenderedFrame) -> (u32, u32, Vec<u8>) {
    let mut out = Vec::with_capacity(frame.pixels.len());
    for p in frame.pixels.as_chunks::<4>().0 {
        let a = p[3].clamp(0.0, 1.0);
        for k in 0..3 {
            let straight = if a > 1e-6 { (p[k] / a).clamp(0.0, 1.0) } else { 0.0 };
            out.push((linear_to_srgb(straight) * 255.0).round().clamp(0.0, 255.0) as u8);
        }
        out.push((a * 255.0).round().clamp(0.0, 255.0) as u8);
    }
    (frame.width, frame.height, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate() -> filmcraft_time::FrameRate {
        filmcraft_time::FrameRate::new(30, 1)
    }

    #[test]
    fn default_document_renders_the_clip_source_and_added_layers() {
        let mut doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let base = [0.0f32, 0.0, 1.0, 1.0].repeat(64 * 36); // blue
        let before = render(&doc, Tick::ZERO, 1.0, Some(BaseFrame { width: 64, height: 36, pixels: &base })).unwrap();
        let c = ((18 * 64 + 32) * 4) as usize;
        assert!(before.pixels[c + 2] > 0.8 && before.pixels[c] < 0.1, "base layer is visible: {:?}", &before.pixels[c..c + 4]);
        // A red half-size solid on top covers the centre.
        let layer = add_layer(&mut doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap();
        let lid = layer["id"].as_u64().unwrap();
        let after = render(&doc, Tick::ZERO, 1.0, Some(BaseFrame { width: 64, height: 36, pixels: &base })).unwrap();
        assert!(after.pixels[c] > 0.8 && after.pixels[c + 2] < 0.1, "solid covers the centre: {:?}", &after.pixels[c..c + 4]);
        let corner = 0usize;
        assert!(after.pixels[corner + 2] > 0.8, "the base shows outside the solid");
        // Effects and keyframes on the solid: opacity 100 -> 0 at 1 s, evaluated at 0.5 s.
        let props = properties(&doc, lid).unwrap();
        assert!(props.iter().any(|p| p["path"] == "transform/opacity"));
        add_key(&mut doc, lid, &json!({"path": "transform/opacity", "time": 0.0, "value": 100.0})).unwrap();
        add_key(&mut doc, lid, &json!({"path": "transform/opacity", "time": 1.0, "value": 0.0})).unwrap();
        let mid = render(&doc, Tick::from_seconds_f64(0.5), 1.0, Some(BaseFrame { width: 64, height: 36, pixels: &base })).unwrap();
        let red = mid.pixels[c];
        assert!(red > 0.1 && red < 0.8 && mid.pixels[c + 2] > 0.1, "half opacity blends red over blue: {:?}", &mid.pixels[c..c + 4]);
        // Blur effect instantiates on the solid layer.
        let fx = add_effect(&mut doc, lid, "Gaussian Blur").unwrap();
        assert_eq!(fx["id"], "ec.blur.gaussian");
        // A standalone composition duration update moves layers that span the whole old duration.
        assert!(set_duration(&mut doc, Tick::from_seconds_f64(4.0)).unwrap());
        let later = render(&doc, Tick::from_seconds_f64(3.0), 1.0, Some(BaseFrame { width: 64, height: 36, pixels: &base })).unwrap();
        assert!(later.pixels[c + 2] > 0.8, "the background still renders after extending the duration");
        assert!(!set_duration(&mut doc, Tick::from_seconds_f64(4.0)).unwrap());
        let props = properties(&doc, lid).unwrap();
        assert!(props.iter().any(|p| p["path"].as_str().is_some_and(|p| p.contains("blurriness"))));
    }

    #[test]
    fn text_shape_and_adjustment_layers_render_and_can_be_removed() {
        let mut doc = default_document(96, 54, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let base = [0.0f32, 0.0, 0.0, 1.0].repeat(96 * 54);
        let text = add_layer(&mut doc, "text", &json!({"text": "Hi", "color": [1.0, 1.0, 1.0, 1.0]})).unwrap();
        let text_out = render(&doc, Tick::ZERO, 1.0, Some(BaseFrame { width: 96, height: 54, pixels: &base })).unwrap();
        assert!(text_out.pixels.as_chunks::<4>().0.iter().any(|p| p[0] > 0.4 && p[1] > 0.4 && p[2] > 0.4), "text draws bright pixels");
        remove_layer(&mut doc, text["id"].as_u64().unwrap()).unwrap();
        let shape = add_layer(&mut doc, "shape", &json!({"color": [0.0, 1.0, 0.0, 1.0]})).unwrap();
        let shape_out = render_rgba8(&doc, Tick::ZERO, 1.0, Some(BaseFrame { width: 96, height: 54, pixels: &base })).unwrap();
        assert!(shape_out.2.as_chunks::<4>().0.iter().any(|p| p[1] > 180 && p[0] < 60), "green shape draws");
        remove_layer(&mut doc, shape["id"].as_u64().unwrap()).unwrap();
        let adj = add_layer(&mut doc, "adjustment", &json!({})).unwrap();
        add_effect(&mut doc, adj["id"].as_u64().unwrap(), "Invert").unwrap();
        let inv = render(&doc, Tick::ZERO, 1.0, Some(BaseFrame { width: 96, height: 54, pixels: &base })).unwrap();
        let c = ((27 * 96 + 48) * 4) as usize;
        assert!(
            inv.pixels[c] > 0.8 && inv.pixels[c + 2] > 0.8 && inv.pixels[c + 1] > 0.8,
            "invert adjustment turns black base white: {:?}",
            &inv.pixels[c..c + 4]
        );
    }
    #[test]
    fn transform_helpers_move_keys_and_resize_a_document() {
        let mut doc = default_document(100, 50, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let layer = add_layer(&mut doc, "solid", &json!({"size": 0.5})).unwrap();
        let lid = layer["id"].as_u64().unwrap();
        let box0 = layer_box(&doc, lid, Tick::ZERO).unwrap();
        assert_eq!(box0["size"], json!([50.0, 25.0]));
        assert_eq!(box0["center"], json!([50.0, 25.0]));
        let moved = set_transform(&mut doc, lid, &json!({"x": 70.0, "y": 30.0, "scaleX": 200.0, "scaleY": 100.0, "rotation": 90.0})).unwrap();
        assert_eq!(moved["position"], json!([70.0, 30.0]));
        assert_eq!(moved["scale"], json!([200.0, 100.0]));
        assert_eq!(moved["rotation"], json!(90.0));
        // Keyframes move between times keeping their value.
        add_key(&mut doc, lid, &json!({"path": "transform/opacity", "time": 0.0, "value": 100.0})).unwrap();
        add_key(&mut doc, lid, &json!({"path": "transform/opacity", "time": 1.0, "value": 0.0})).unwrap();
        move_key(&mut doc, lid, &json!({"path": "transform/opacity", "from": 1.0, "to": 1.5})).unwrap();
        let props = properties(&doc, lid).unwrap();
        let opacity = props.iter().find(|p| p["path"] == "transform/opacity").unwrap();
        let times: Vec<i64> = opacity["keyframes"].as_array().unwrap().iter().map(|k| k["time"].as_i64().unwrap()).collect();
        assert!(times.contains(&Tick::from_seconds_f64(1.5).0), "{times:?}");
        // Resizing the comp scales layer positions and sizes, and render_to honours the requested output.
        assert!(sync_dimensions(&mut doc, 200, 100).unwrap());
        let resized = layer_box(&doc, lid, Tick::ZERO).unwrap();
        assert_eq!(resized["position"], json!([140.0, 60.0]));
        assert_eq!(resized["scale"], json!([200.0, 100.0]));
        assert_eq!(resized["size"], json!([100.0, 50.0]));
        // The output is the requested size even when the document has another size.
        let base = [0.0f32, 0.0, 0.0, 1.0].repeat(200 * 100);
        let out = render_to(&doc, Tick::ZERO, 80, 40, Some(BaseFrame { width: 200, height: 100, pixels: &base })).unwrap();
        assert_eq!((out.width, out.height), (80, 40));
    }

    #[test]
    fn masks_clip_a_layer_and_can_be_edited() {
        let mut doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let solid = add_layer(&mut doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        let mask = add_mask(&mut doc, solid, &json!({"kind": "rectangle", "center": [32.0, 18.0], "size": [20.0, 10.0], "mode": "Add"})).unwrap();
        let uid = mask["uid"].as_u64().unwrap();
        let frame = render(&doc, Tick::ZERO, 1.0, None).unwrap();
        let center = ((18 * 64 + 32) * 4) as usize;
        let corner = 0usize;
        assert!(
            frame.pixels[center] > 0.8 && frame.pixels[center + 3] > 0.8,
            "the mask keeps the solid inside the rectangle: {:?}",
            &frame.pixels[center..center + 4]
        );
        assert!(frame.pixels[corner + 3] < 0.1, "the solid is clipped outside the mask: {:?}", &frame.pixels[corner..corner + 4]);
        update_mask(&mut doc, solid, uid, &json!({"mode": "Subtract", "inverted": true})).unwrap();
        let frame = render(&doc, Tick::ZERO, 1.0, None).unwrap();
        assert!(frame.pixels[center + 3] > 0.8, "inverting a subtract mask leaves the solid inside the rectangle");
        assert!(frame.pixels[corner + 3] < 0.1, "and clips it outside");
        remove_mask(&mut doc, solid, uid).unwrap();
        let frame = render(&doc, Tick::ZERO, 1.0, None).unwrap();
        assert!(frame.pixels[corner + 3] > 0.8, "without the mask the solid covers the full frame");
    }

    #[test]
    fn keyframe_sides_and_mask_tangents_and_variable_feather_are_editable() {
        let mut doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let solid = add_layer(&mut doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        add_key(&mut doc, solid, &json!({"path": "transform/opacity", "time": 0.0, "value": 100.0})).unwrap();
        add_key(&mut doc, solid, &json!({"path": "transform/opacity", "time": 1.0, "value": 0.0})).unwrap();
        let side =
            set_key_interpolation(&mut doc, solid, &json!({"path": "transform/opacity", "time": 0.0, "interpolation": "bezier", "side": "out"})).unwrap();
        assert_eq!(side["inInterp"], json!("Linear"));
        assert_eq!(side["outInterp"], json!("Bezier"));
        let eased = set_key_ease(&mut doc, solid, &json!({"path": "transform/opacity", "time": 0.0, "side": "out", "speed": 50.0, "influence": 0.75})).unwrap();
        assert_eq!(eased["outEase"][0]["speed"], json!(50.0));
        assert_eq!(eased["outEase"][0]["influence"], json!(0.75));
        let both = set_key_ease(&mut doc, solid, &json!({"path": "transform/opacity", "time": 0.0, "side": "in", "speed": -12.0, "influence": 0.2})).unwrap();
        assert_eq!(both["inEase"][0]["speed"], json!(-12.0));
        let props = properties(&doc, solid).unwrap();
        let key = props.iter().find(|p| p["path"] == "transform/opacity").unwrap()["keyframes"][0].clone();
        assert_eq!(key["inEase"][0]["influence"], json!(0.2));
        assert_eq!(key["outEase"][0]["speed"], json!(50.0));
        assert!(set_key_ease(&mut doc, solid, &json!({"path": "transform/opacity", "time": 0.0, "influence": 2.0})).is_err());

        let mut curved_doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let shape = add_layer(&mut curved_doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        let mask = add_mask(
            &mut curved_doc,
            shape,
            &json!({
                "kind": "path",
                "vertices": [[10.0, 10.0], [54.0, 10.0], [32.0, 32.0]],
                "outTangents": [[0.0, 0.0], [20.0, 18.0], [0.0, 0.0]],
            }),
        )
        .unwrap();
        let uid = mask["uid"].as_u64().unwrap();
        assert_eq!(mask["outTangents"], json!([[0.0, 0.0], [20.0, 18.0], [0.0, 0.0]]));
        let curved = render(&curved_doc, Tick::ZERO, 1.0, None).unwrap();
        let mut flat_doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let flat_shape = add_layer(&mut flat_doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        add_mask(&mut flat_doc, flat_shape, &json!({"kind": "path", "vertices": [[10.0, 10.0], [54.0, 10.0], [32.0, 32.0]]})).unwrap();
        let flat = render(&flat_doc, Tick::ZERO, 1.0, None).unwrap();
        assert_ne!(curved.pixels, flat.pixels, "Bezier tangents change the rendered mask shape");
        let feathered = update_mask(&mut curved_doc, shape, uid, &json!({"featherPoints": [{"segment": 0, "t": 0.5, "radius": 8.0, "tension": 0.0}]})).unwrap();
        assert_eq!(feathered["featherPoints"].as_array().map(Vec::len), Some(1));
        let with_feather = render(&curved_doc, Tick::ZERO, 1.0, None).unwrap();
        assert_ne!(curved.pixels, with_feather.pixels, "a variable feather point changes the rendered mask edge");
        assert!(update_mask(&mut curved_doc, shape, uid, &json!({"inTangents": [[0.0, 0.0]]})).is_err());
        assert!(update_mask(&mut curved_doc, shape, uid, &json!({"featherPoints": [{"segment": 9, "t": 0.5, "radius": 4.0}]})).is_err());
    }

    #[test]
    fn nested_composition_and_media_layers_resolve_through_the_host() {
        struct RedHost {
            calls: std::sync::atomic::AtomicUsize,
        }
        impl ExternalSource for RedHost {
            fn frame(&self, item: u64, _time: Tick, width: u32, height: u32) -> Option<ExternalFrame> {
                if item != 42 {
                    return None;
                }
                self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let count = (width as usize) * (height as usize);
                let mut pixels = Vec::with_capacity(count * 4);
                for _ in 0..count {
                    pixels.extend_from_slice(&[1.0, 0.0, 0.0, 1.0]);
                }
                Some(ExternalFrame { width, height, pixels })
            }
        }
        let mut doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let layer = add_external_layer(&mut doc, &json!({"sourceItem": 42, "kind": "media", "name": "Red Plate", "width": 64, "height": 36})).unwrap();
        assert_eq!(layer["kind"], json!("media"));
        assert_eq!(layer["sourceItem"], json!(42));
        assert_eq!(external_items(&doc).unwrap(), vec![42]);
        let host = RedHost { calls: std::sync::atomic::AtomicUsize::new(0) };
        let frame = render_to_rgba8_with_sources(&doc, Tick::ZERO, 64, 36, None, None, Some(&host)).unwrap();
        let c = ((18 * 64 + 32) * 4) as usize;
        assert!(frame.2[c] > 200 && frame.2[c + 1] < 40 && frame.2[c + 2] < 40, "external layer draws red: {:?}", &frame.2[c..c + 4]);
        assert!(host.calls.load(std::sync::atomic::Ordering::Relaxed) > 0, "the host resolver was asked for the item");
        remove_layer(&mut doc, layer["id"].as_u64().unwrap()).unwrap();
        assert!(external_items(&doc).unwrap().is_empty(), "removing the layer drops the external reference");
    }

    #[test]
    fn three_d_layers_render_through_cameras_and_view_overrides() {
        let mut doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let solid = add_layer(&mut doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 0.6})).unwrap()["id"].as_u64().unwrap();
        update_layer(&mut doc, solid, &json!({"threeD": true})).unwrap();
        set_property(&mut doc, solid, &json!({"path": "transform/rotationY", "value": 60.0})).unwrap();
        let active = render_to_with_view(&doc, Tick::ZERO, 64, 36, None, None).unwrap();
        let front = render_to_with_view(&doc, Tick::ZERO, 64, 36, None, Some(ViewOverride { preset: ViewPreset::Front, camera: None })).unwrap();
        assert_eq!((front.width, front.height), (64, 36));
        assert_ne!(active.pixels, front.pixels, "the 3D view override changes the projected layer");
        add_layer(&mut doc, "camera", &json!({})).unwrap();
        add_layer(&mut doc, "light", &json!({"lightKind": "Ambient"})).unwrap();
        let camera = layers(&doc).unwrap().into_iter().find(|l| l["kind"] == json!("camera")).and_then(|l| l["id"].as_u64()).unwrap();
        let through =
            render_to_with_view(&doc, Tick::ZERO, 64, 36, None, Some(ViewOverride { preset: ViewPreset::ActiveCamera, camera: Some(camera) })).unwrap();
        assert_eq!((through.width, through.height), (64, 36));
    }

    #[test]
    fn expression_completions_cover_variables_functions_and_references() {
        let layers = vec!["Cards".to_string()];
        let exposed = vec!["Fade Amount".to_string()];
        let paths = vec!["effects/1/Gaussian Blur/Blurriness".to_string()];
        let (range, items) = complete_expression("si", 2, &layers, &exposed, &paths).unwrap();
        assert_eq!(range, 0..2);
        assert!(items.iter().any(|item| item.label == "sin" && item.insert == "sin(" && item.is_function));
        let (range, items) = complete_expression("value + la", 10, &layers, &exposed, &paths).unwrap();
        assert_eq!(range, 8..10);
        assert!(items.iter().any(|item| item.label == "layer" && item.insert == "layer("));
        assert!(items.iter().any(|item| item.label == "layerProperty"));
        assert!(complete_expression("", 0, &layers, &exposed, &paths).is_none(), "no candidates without a prefix");
        let text = "layer('Ca";
        let (range, items) = complete_expression(text, text.len(), &layers, &exposed, &paths).unwrap();
        assert_eq!(range, 7..9);
        assert_eq!(items.iter().map(|item| (item.label.as_str(), item.insert.as_str())).collect::<Vec<_>>(), vec![("Cards", "Cards")]);
        let text = "layer(\"Cards\", \"transform/o";
        let (_, items) = complete_expression(text, text.len(), &layers, &exposed, &paths).unwrap();
        assert!(items.iter().any(|item| item.label == "transform/opacity" && item.insert == "transform/opacity"));
        let text = "layer(\"Cards\", \"effects/";
        let (_, items) = complete_expression(text, text.len(), &layers, &exposed, &paths).unwrap();
        assert!(items.iter().any(|item| item.label == "effects/1/Gaussian Blur/Blurriness"));
        let text = "exposed(\"Fa";
        let (_, items) = complete_expression(text, text.len(), &layers, &exposed, &paths).unwrap();
        assert_eq!(items.iter().map(|item| item.label.as_str()).collect::<Vec<_>>(), vec!["Fade Amount"]);
        assert!(complete_expression("\"plain", 6, &layers, &exposed, &paths).is_none(), "plain strings offer no completion");
    }

    #[test]
    fn expressions_evaluate_arithmetic_time_value_functions_and_render() {
        use effectcraft_keyframe::Value as KV;
        assert!(validate_expression("value * 2 + time", 1.5, 0.0, &KV::Scalar(10.0)).is_ok());
        assert!(validate_expression("clamp(sin(time * pi) * 100, -50, 50) + abs(value)", 0.25, 0.0, &KV::Scalar(-10.0)).is_ok());
        assert!(validate_expression("pow(value, 2) + max(1, 2) + min(3, 4) + lerp(0, 10, 0.5)", 0.0, 0.0, &KV::Scalar(2.0)).is_ok());
        assert!(validate_expression("vec(value[0] + 1, value[1] * 2)", 0.0, 0.0, &KV::Vec2([3.0, 4.0])).is_ok(), "vector indexing and component maths");
        assert!(validate_expression("value * 2", 0.0, 0.0, &KV::Vec2([3.0, 4.0])).is_ok(), "vector value scales component-wise");
        assert!(validate_expression("vec2(3, 4) * 2 + normalize(vec2(3, 4)) * 0", 0.0, 0.0, &KV::Vec2([0.0, 0.0])).is_ok());
        assert!(
            validate_expression(
                "value + length(vec2(3, 4)) * 0 + dot(vec2(1, 2), vec2(3, 4)) * 0 + distance(vec2(0, 0), vec2(3, 4)) * 0",
                0.0,
                0.0,
                &KV::Vec2([1.0, 2.0])
            )
            .is_ok()
        );
        assert!(validate_expression("rgb(1, 0.5, 0.25)", 0.0, 0.0, &KV::Color([0.0; 4])).is_ok(), "rgb values fill a color property with opaque alpha");
        assert!(validate_expression("rgba(1, 0.5, 0.25, 0.5)", 0.0, 0.0, &KV::Color([0.0; 4])).is_ok());
        assert!(validate_expression("hsv(120, 1, 1)", 0.0, 0.0, &KV::Color([0.0; 4])).is_ok());
        assert!(validate_expression("layer(\"Nope\", \"transform/opacity\")", 0.0, 0.0, &KV::Scalar(1.0)).is_err(), "references need project context");
        assert!(validate_expression("normalize(vec2(0, 0))", 0.0, 0.0, &KV::Vec2([1.0, 1.0])).is_err());
        assert!(validate_expression("1 / 0", 0.0, 0.0, &KV::Scalar(1.0)).is_err(), "non-finite results are refused");
        assert!(validate_expression("unknown + 1", 0.0, 0.0, &KV::Scalar(1.0)).is_err());
        assert!(validate_expression("value +", 0.0, 0.0, &KV::Scalar(1.0)).is_err());
        assert!(validate_expression("time * 2", 0.0, 0.0, &KV::Vec2([1.0, 2.0])).is_err(), "a scalar result cannot replace a vector property");

        let mut doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let solid = add_layer(&mut doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 0.5})).unwrap()["id"].as_u64().unwrap();
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "value": 50.0})).unwrap();
        let expected = render_rgba8(&doc, Tick::from_seconds_f64(0.5), 1.0, None).unwrap();
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "value": 0.0})).unwrap();
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "expression": "value + time * 100"})).unwrap();
        let props = properties(&doc, solid).unwrap();
        let opacity = props.iter().find(|p| p["path"] == "transform/opacity").unwrap();
        assert_eq!(opacity["expression"], json!("value + time * 100"));
        let evaluated = render_rgba8(&doc, Tick::from_seconds_f64(0.5), 1.0, None).unwrap();
        assert_eq!(evaluated.2, expected.2, "the expression result renders like the same static value");
        // Layer, exposed control and composition references resolve in the property context.
        let other = add_layer(&mut doc, "solid", &json!({"color": [0.0, 1.0, 0.0, 1.0], "size": 0.25})).unwrap()["id"].as_u64().unwrap();
        let other_name = layers(&doc).unwrap().into_iter().find(|l| l["id"] == json!(other)).unwrap()["name"].as_str().unwrap().to_string();
        let solid_name = layers(&doc).unwrap().into_iter().find(|l| l["id"] == json!(solid)).unwrap()["name"].as_str().unwrap().to_string();
        let other_uid = properties(&doc, other).unwrap().into_iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap();
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "value": 20.0})).unwrap();
        set_property(&mut doc, other, &json!({"path": "transform/opacity", "value": 30.0})).unwrap();
        set_property(&mut doc, other, &json!({"path": "transform/opacity", "expression": "value * 2"})).unwrap();
        add_exposed_control(&mut doc, &json!({"layer": other, "uid": other_uid, "name": "Base Fade"})).unwrap();
        let formula = format!("exposed(\"Base Fade\") + layer(\"{other_name}\", \"transform/opacity\") * 0 + compWidth * 0");
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "expression": formula})).unwrap();
        let props = properties(&doc, solid).unwrap();
        assert_eq!(props.iter().find(|p| p["path"] == "transform/opacity").unwrap()["expression"], json!(formula));
        let with_refs = render_rgba8(&doc, Tick::from_seconds_f64(0.5), 1.0, None).unwrap();
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "expression": null})).unwrap();
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "value": 60.0})).unwrap();
        assert_eq!(
            with_refs.2,
            render_rgba8(&doc, Tick::from_seconds_f64(0.5), 1.0, None).unwrap().2,
            "referenced layer and exposed expressions evaluate recursively"
        );
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "value": 20.0})).unwrap();
        assert!(
            set_property(&mut doc, solid, &json!({"path": "transform/opacity", "expression": "layer(\"thisLayer\", \"transform/opacity\")"})).is_err(),
            "a property cannot reference itself"
        );
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "expression": format!("layer(\"{other_name}\", \"transform/opacity\")")})).unwrap();
        assert!(
            set_property(&mut doc, other, &json!({"path": "transform/opacity", "expression": format!("layer(\"{solid_name}\", \"transform/opacity\")")}))
                .is_err(),
            "a reference cycle through an existing expression is refused"
        );
        set_property(&mut doc, solid, &json!({"path": "transform/opacity", "expression": null})).unwrap();
        assert!(properties(&doc, solid).unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap()["expression"].is_null());
    }

    #[test]
    fn mask_path_keyframes_can_be_read_and_written_for_tracking() {
        let mut doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let solid = add_layer(&mut doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        let mask = add_mask(
            &mut doc,
            solid,
            &json!({
                "kind": "path",
                "vertices": [[10.0, 10.0], [50.0, 10.0], [30.0, 30.0]],
                "featherPoints": [{"segment": 0, "t": 0.5, "radius": 4.0, "tension": 0.0}],
            }),
        )
        .unwrap();
        let uid = mask["uid"].as_u64().unwrap();
        let start = mask_path_at(&doc, solid, uid, Tick::from_seconds_f64(0.5)).unwrap();
        assert_eq!(start["vertices"].as_array().map(Vec::len), Some(3));
        let mut moved = start.clone();
        moved["vertices"] = json!([[20.0, 12.0], [60.0, 12.0], [40.0, 32.0]]);
        set_mask_path_key(&mut doc, solid, uid, Tick::from_seconds_f64(1.0), &moved).unwrap();
        let listed = masks(&doc, solid).unwrap();
        assert_eq!(listed[0]["pathKeys"], json!(1));
        let at_one = mask_path_at(&doc, solid, uid, Tick::from_seconds_f64(1.0)).unwrap();
        assert_eq!(at_one["vertices"], json!([[20.0, 12.0], [60.0, 12.0], [40.0, 32.0]]));
        assert_eq!(at_one["featherPoints"].as_array().map(Vec::len), Some(1), "feather points travel with tracked keys");
    }

    #[test]
    fn pasted_keyframes_keep_interpolation_and_eases() {
        let mut doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let solid = add_layer(&mut doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        let pasted = paste_keys(
            &mut doc,
            solid,
            &json!({"keys": [
                {"path": "transform/opacity", "time": 0, "value": 100.0, "inInterp": "Linear", "outInterp": "Bezier", "outEase": [{"speed": 0.0, "influence": 0.5}]},
                {"path": "transform/opacity", "time": filmcraft_time::TICKS_PER_SECOND, "value": 0.0, "inInterp": "Bezier", "inEase": [{"speed": 0.0, "influence": 0.5}]},
            ]}),
        )
        .unwrap();
        assert_eq!(pasted["pasted"], json!(2));
        let props = properties(&doc, solid).unwrap();
        let opacity = props.iter().find(|p| p["path"] == "transform/opacity").unwrap();
        let keys = opacity["keyframes"].as_array().unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0]["outEase"][0]["influence"], json!(0.5));
        assert_eq!(keys[1]["inInterp"], json!("Bezier"));
        assert!(paste_keys(&mut doc, solid, &json!({"keys": [{"path": "transform/opacity", "time": 0}]})).is_err(), "missing values are refused");
        assert!(paste_keys(&mut doc, solid, &json!({"keys": [{"path": "nope", "time": 0, "value": 5.0}]})).is_err());
        assert!(paste_keys(&mut doc, solid, &json!({"keys": []})).is_err());
    }

    #[test]
    fn moved_and_removed_keyframes_apply_as_batches() {
        let mut doc = default_document(64, 36, rate(), Tick::from_seconds_f64(2.0)).unwrap();
        let solid = add_layer(&mut doc, "solid", &json!({"color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap()["id"].as_u64().unwrap();
        let opacity_uid = properties(&doc, solid).unwrap().into_iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap();
        paste_keys(
            &mut doc,
            solid,
            &json!({"keys": [
                {"path": "transform/opacity", "time": 0, "value": 100.0},
                {"path": "transform/opacity", "time": 508_032_000_000i64, "value": 0.0},
            ]}),
        )
        .unwrap();
        let moved = move_keys(
            &mut doc,
            solid,
            &json!({"moves": [
                {"uid": opacity_uid, "fromTicks": 0, "toTicks": 127_008_000_000i64},
                {"uid": opacity_uid, "fromTicks": 508_032_000_000i64, "toTicks": 635_040_000_000i64},
            ]}),
        )
        .unwrap();
        assert_eq!(moved["moved"], json!(2));
        let props = properties(&doc, solid).unwrap();
        let times: Vec<i64> = props.iter().find(|p| p["uid"] == json!(opacity_uid)).unwrap()["keyframes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|key| key["time"].as_i64().unwrap())
            .collect();
        assert_eq!(times, vec![127_008_000_000, 635_040_000_000]);
        let removed = remove_keys(&mut doc, solid, &json!({"keys": [{"uid": opacity_uid, "timeTicks": 127_008_000_000i64}]})).unwrap();
        assert_eq!(removed["removed"], json!(1));
        assert_eq!(properties(&doc, solid).unwrap().iter().find(|p| p["uid"] == json!(opacity_uid)).unwrap()["keyframes"].as_array().map(Vec::len), Some(1));
        assert!(
            move_keys(&mut doc, solid, &json!({"moves": [{"uid": opacity_uid, "fromTicks": 0, "toTicks": 1}]})).is_err(),
            "missing source keys are refused"
        );
        assert!(remove_keys(&mut doc, solid, &json!({"keys": [{"uid": opacity_uid, "timeTicks": 0}]})).is_err(), "no matching keys is an error");
    }
}
