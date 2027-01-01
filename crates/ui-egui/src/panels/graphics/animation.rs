//! Animation section of the Properties / Essential Graphics canvas (Text Animation on text layers,
//! Layer Animation on shape layers): built-in and user-saved animation presets (based on a built-in
//! or made of free keyframe tracks), duration, delay, direction and easing, and the keyframe
//! builder (including Hold keys on Source Text, boolean and choice parameters, curve lists
//! such as a shape's Path Points, mask paths on layer masks and, in a video clip's Properties,
//! mask paths of clip video effects such as Opacity), all applied as editable keyframes.
//!
//! Automation ids: `graphics.section.TextAnimation`, `graphics.animation.preset`,
//! `graphics.animation.duration`, `graphics.animation.delay`, `graphics.animation.direction`,
//! `graphics.animation.easing`, `graphics.animation.apply`, `graphics.animation.clear`,
//! `graphics.animation.presetName`, `graphics.animation.savePreset`,
//! `graphics.animation.deletePreset`; keyframe builder: `graphics.section.TextAnimationBuilder`,
//! `graphics.animation.builder.parameter`, `graphics.animation.builder.easing`,
//! `graphics.animation.builder.placement`, `graphics.animation.builder.keyTime.<i>`,
//! `graphics.animation.builder.keyValue.<i>[.x|.y|.r|.g|.b|.a]` (text, on/off and option select
//! for Source Text, boolean and choice parameters), curve keys:
//! `graphics.animation.builder.keyValue.<i>.point.<j>.x|.y`,
//! `graphics.animation.builder.keyValue.<i>.point.<j>.remove` and
//! `graphics.animation.builder.keyValue.<i>.addPoint`; mask path keys:
//! `graphics.animation.builder.keyValue.<i>.closed`,
//! `graphics.animation.builder.keyValue.<i>.vertex.<j>.x|.y|.remove` and
//! `.vertex.<j>.in.x|.in.y|.out.x|.out.y` for Bézier tangents and
//! `graphics.animation.builder.keyValue.<i>.addVertex`; `graphics.animation.builder.removeKey.<i>`,
//! `graphics.animation.builder.addKey`,
//! `graphics.animation.builder.addTrack`, `graphics.animation.builder.removeTrack.<i>`,
//! `graphics.animation.builder.editTrack.<i>`, `graphics.animation.builder.keyCurve.<i>`,
//! `graphics.animation.builder.duration`, `graphics.animation.builder.loadPreset`,
//! `graphics.animation.builder.savePreset`.

use craft::behavior::EditEvent;
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::Row;
use craft::ui::pickers::Select;
use craft::ui::style::TypeRole;
use craft::ui::text::{NumberField, TextField};
use filmcraft_engine::graphic_animations::{
    self, AnimationKeyValue, AnimationPresetEntry, AnimationValueKind, CustomAnimationKey, CustomAnimationTrack, LayerAnimationParameter, mask_path_index,
};
use filmcraft_project::graphic::{SHAPE_LAYER, TEXT_LAYER};
use filmcraft_project::{ClipId, EffectInstance, MaskPath, ParamValue, TrackItem};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::graphics_templates::{AnimationBuilderKey, AnimationBuilderTrack, AnimationBuilderValue, AnimationBuilderVertex};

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

fn value_field(ui: &mut egui::Ui, label: &str, value: &mut f64, range: std::ops::RangeInclusive<f64>, decimals: u8, key: &str) {
    let out = NumberField::new(label.to_string(), Bind::given(Some(*value)))
        .range(range)
        .scrub_step(0.05)
        .fixed_decimals(decimals.into())
        .automation_key(key)
        .show(ui);
    for event in &out.events {
        if let EditEvent::Commit { after: Some(after), .. } | EditEvent::Set { after: Some(after), .. } = event
            && after.is_finite()
        {
            *value = *after;
        }
    }
}

fn text_field(ui: &mut egui::Ui, label: &str, value: &mut String, key: &str) {
    let mut text = value.clone();
    let out = TextField::new(label.to_string(), Bind::bound(&mut text)).automation_key(key).show(ui);
    for event in &out.events {
        if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
            text = after.clone();
        }
    }
    *value = text;
}

fn easing_entries() -> Vec<Entry<String>> {
    [("linear", tl!("Linear")), ("easeIn", tl!("Ease In")), ("easeOut", tl!("Ease Out")), ("easeInOut", tl!("Ease In-Out"))]
        .into_iter()
        .map(|(value, label)| Entry::new(value.to_string(), label.to_string()).key(value))
        .collect()
}

fn entry_of<'a>(presets: &'a [AnimationPresetEntry], id: &str) -> Option<&'a AnimationPresetEntry> {
    presets.iter().find(|preset| preset.id == id)
}

fn parameter_label(params: &[LayerAnimationParameter], id: &str) -> String {
    if let Some(index) = mask_path_index(id) {
        return tlf!("Mask {index} Path", index = index + 1);
    }
    params.iter().find(|param| param.id == id).map_or_else(|| id.to_string(), |param| translated(param.label))
}

fn default_mask_path() -> MaskPath {
    MaskPath::rect(0.0, 0.0, 400.0, 300.0)
}

fn builder_vertices_from_mask(path: &MaskPath) -> Vec<AnimationBuilderVertex> {
    let zero = |v: filmcraft_geom::Vec2| v.x == 0.0 && v.y == 0.0;
    path.vertices
        .iter()
        .map(|v| AnimationBuilderVertex {
            p: [v.p.x, v.p.y],
            t_in: (!zero(v.t_in)).then_some([v.t_in.x, v.t_in.y]),
            t_out: (!zero(v.t_out)).then_some([v.t_out.x, v.t_out.y]),
        })
        .collect()
}

fn is_hold_only(kind: AnimationValueKind) -> bool {
    matches!(kind, AnimationValueKind::Bool | AnimationValueKind::Choice(_))
}

fn default_curve_points() -> Vec<[f64; 2]> {
    vec![[-100.0, -100.0], [100.0, -100.0], [100.0, 100.0], [-100.0, 100.0]]
}

fn default_builder_value(param: &LayerAnimationParameter) -> AnimationBuilderValue {
    match param.kind {
        AnimationValueKind::Float => AnimationBuilderValue::Float {
            value: match &param.default {
                ParamValue::Float(v) => *v,
                _ => 0.0,
            },
        },
        AnimationValueKind::Point => match &param.default {
            ParamValue::Vec2(v) => AnimationBuilderValue::Point { x: v.x, y: v.y },
            _ => AnimationBuilderValue::Point { x: 0.0, y: 0.0 },
        },
        AnimationValueKind::Color => match &param.default {
            ParamValue::Color(c) => AnimationBuilderValue::Color { color: *c },
            _ => AnimationBuilderValue::Color { color: [1.0, 1.0, 1.0, 1.0] },
        },
        AnimationValueKind::Text => AnimationBuilderValue::Text {
            value: match &param.default {
                ParamValue::Text(text) => text.clone(),
                _ => String::new(),
            },
        },
        AnimationValueKind::Bool => AnimationBuilderValue::Bool {
            value: match &param.default {
                ParamValue::Bool(value) => *value,
                _ => false,
            },
        },
        AnimationValueKind::Curve => AnimationBuilderValue::Curve {
            points: match &param.default {
                ParamValue::Curve(points) if points.len() >= 3 => points.iter().map(|p| [f64::from(p[0]), f64::from(p[1])]).collect(),
                _ => default_curve_points(),
            },
        },
        AnimationValueKind::Path => {
            let path = match &param.default {
                ParamValue::Path(path) if !path.vertices.is_empty() => path.clone(),
                _ => default_mask_path(),
            };
            AnimationBuilderValue::Path { closed: path.closed, vertices: builder_vertices_from_mask(&path) }
        }
        AnimationValueKind::Choice(options) => AnimationBuilderValue::Choice {
            value: match &param.default {
                ParamValue::Choice(index) => options.get(*index as usize).map(|option| (*option).to_string()).unwrap_or_default(),
                _ => options.first().map(|option| (*option).to_string()).unwrap_or_default(),
            },
        },
    }
}

fn seed_builder_keys(param: &LayerAnimationParameter) -> Vec<AnimationBuilderKey> {
    let value = default_builder_value(param);
    vec![AnimationBuilderKey { time: 0.0, value: value.clone(), easing: None }, AnimationBuilderKey { time: 1.0, value, easing: None }]
}

fn key_curve_entries() -> Vec<Entry<String>> {
    let mut entries = vec![Entry::new(String::new(), tl!("Track default").to_string()).key("")];
    entries.push(Entry::new("linear".into(), tl!("Linear").to_string()).key("linear"));
    entries.push(Entry::new("easeIn".into(), tl!("Ease In").to_string()).key("easeIn"));
    entries.push(Entry::new("easeOut".into(), tl!("Ease Out").to_string()).key("easeOut"));
    entries.push(Entry::new("easeInOut".into(), tl!("Ease In-Out").to_string()).key("easeInOut"));
    entries.push(Entry::new("hold".into(), tl!("Hold").to_string()).key("hold"));
    entries
}

fn animation_param_kind(id: &str) -> Option<AnimationValueKind> {
    if mask_path_index(id).is_some() {
        return Some(AnimationValueKind::Path);
    }
    graphic_animations::animatable_parameters(TEXT_LAYER)
        .into_iter()
        .chain(graphic_animations::animatable_parameters(SHAPE_LAYER))
        .find(|param| param.id == id)
        .map(|param| param.kind)
}

fn builder_key_from_engine(key: &CustomAnimationKey, kind: Option<AnimationValueKind>) -> AnimationBuilderKey {
    let value = match (&key.value, kind) {
        (AnimationKeyValue::Float(value), _) => AnimationBuilderValue::Float { value: *value },
        (AnimationKeyValue::Point([x, y]), _) => AnimationBuilderValue::Point { x: *x, y: *y },
        (AnimationKeyValue::Color(color), _) => AnimationBuilderValue::Color { color: [color[0] as f32, color[1] as f32, color[2] as f32, color[3] as f32] },
        (AnimationKeyValue::Text(text), Some(AnimationValueKind::Choice(_))) => AnimationBuilderValue::Choice { value: text.clone() },
        (AnimationKeyValue::Text(text), _) => AnimationBuilderValue::Text { value: text.clone() },
        (AnimationKeyValue::Bool(value), _) => AnimationBuilderValue::Bool { value: *value },
        (AnimationKeyValue::Curve(points), _) => AnimationBuilderValue::Curve { points: points.clone() },
        (AnimationKeyValue::Path(path), _) => AnimationBuilderValue::Path {
            closed: path.closed,
            vertices: path.vertices.iter().map(|v| AnimationBuilderVertex { p: v.p, t_in: v.t_in, t_out: v.t_out }).collect(),
        },
    };
    AnimationBuilderKey { time: key.time, value, easing: key.easing.clone() }
}

fn builder_track_from_engine(track: &CustomAnimationTrack, fallback_easing: &str) -> AnimationBuilderTrack {
    let kind = animation_param_kind(&track.parameter);
    AnimationBuilderTrack {
        parameter: track.parameter.clone(),
        easing: track.easing.clone().unwrap_or_else(|| fallback_easing.to_string()),
        keys: track.keys.iter().map(|key| builder_key_from_engine(key, kind)).collect(),
    }
}

fn builder_params(tracks: &[AnimationBuilderTrack], current: &str, mask_defaults: &[ParamValue]) -> Vec<LayerAnimationParameter> {
    let mut params = graphic_animations::animatable_parameters(TEXT_LAYER);
    let shape = graphic_animations::animatable_parameters(SHAPE_LAYER);
    let ids = tracks.iter().map(|track| track.parameter.as_str()).chain(std::iter::once(current));
    for id in ids {
        if !params.iter().any(|param| param.id == id)
            && let Some(found) = shape.iter().find(|param| param.id == id)
        {
            params.push(found.clone());
        }
    }
    let highest = tracks.iter().filter_map(|track| mask_path_index(&track.parameter)).chain(mask_path_index(current)).map(|index| index + 1).max().unwrap_or(0);
    params.extend(graphic_animations::mask_path_parameters(mask_defaults, highest));
    params
}

fn builder_key_json(key: &AnimationBuilderKey) -> Value {
    let value = match &key.value {
        AnimationBuilderValue::Float { value } => json!(value),
        AnimationBuilderValue::Point { x, y } => json!([x, y]),
        AnimationBuilderValue::Color { color } => json!(color),
        AnimationBuilderValue::Text { value } => json!(value),
        AnimationBuilderValue::Bool { value } => json!(value),
        AnimationBuilderValue::Choice { value } => json!(value),
        AnimationBuilderValue::Curve { points } => json!(points),
        AnimationBuilderValue::Path { closed, vertices } => json!({
            "closed": closed,
            "vertices": vertices.iter().map(|v| {
                let mut out = json!({"p": v.p});
                if let Some(t) = v.t_in { out["in"] = json!(t); }
                if let Some(t) = v.t_out { out["out"] = json!(t); }
                out
            }).collect::<Vec<_>>()
        }),
    };
    let mut out = json!({"time": key.time, "value": value});
    if let Some(easing) = &key.easing {
        out["easing"] = json!(easing);
    }
    out
}

fn builder_track_json(track: &AnimationBuilderTrack) -> Value {
    json!({
        "parameter": track.parameter,
        "easing": track.easing,
        "keys": track.keys.iter().map(builder_key_json).collect::<Vec<_>>(),
    })
}

fn builder_value_field(ui: &mut egui::Ui, index: usize, key: &mut AnimationBuilderKey, kind: AnimationValueKind) {
    match &mut key.value {
        AnimationBuilderValue::Float { value } => {
            value_field(ui, tl!("Value"), value, -1_000_000.0..=1_000_000.0, 2, &format!("graphics.animation.builder.keyValue.{index}"));
        }
        AnimationBuilderValue::Point { x, y } => {
            value_field(ui, tl!("X"), x, -1_000_000.0..=1_000_000.0, 1, &format!("graphics.animation.builder.keyValue.{index}.x"));
            value_field(ui, tl!("Y"), y, -1_000_000.0..=1_000_000.0, 1, &format!("graphics.animation.builder.keyValue.{index}.y"));
        }
        AnimationBuilderValue::Color { color } => {
            for (component, label) in ["R", "G", "B", "A"].into_iter().enumerate() {
                let mut value = color[component] as f64;
                value_field(ui, label, &mut value, 0.0..=1.0, 3, &format!("graphics.animation.builder.keyValue.{index}.{}", label.to_ascii_lowercase()));
                color[component] = value as f32;
            }
        }
        AnimationBuilderValue::Text { value } => {
            text_field(ui, tl!("Value"), value, &format!("graphics.animation.builder.keyValue.{index}"));
        }
        AnimationBuilderValue::Bool { value } => {
            let mut flag = if *value { "true" } else { "false" }.to_string();
            let entries =
                vec![Entry::new("true".to_string(), tl!("On").to_string()).key("true"), Entry::new("false".to_string(), tl!("Off").to_string()).key("false")];
            if select_field(ui, tl!("Value"), &mut flag, &entries, &format!("graphics.animation.builder.keyValue.{index}")) {
                *value = flag == "true";
            }
        }
        AnimationBuilderValue::Curve { points } => {
            let count = points.len();
            let mut remove = None;
            for (point, p) in points.iter_mut().enumerate() {
                let (mut x, mut y) = (p[0], p[1]);
                Row::new().show(ui, |ui, _| {
                    Text::new(format!("#{}", point + 1)).role(TypeRole::Body).show(ui);
                    value_field(ui, tl!("X"), &mut x, -1_000_000.0..=1_000_000.0, 1, &format!("graphics.animation.builder.keyValue.{index}.point.{point}.x"));
                    value_field(ui, tl!("Y"), &mut y, -1_000_000.0..=1_000_000.0, 1, &format!("graphics.animation.builder.keyValue.{index}.point.{point}.y"));
                    if Button::new(tl!("Remove").to_string())
                        .enabled(count > 3)
                        .automation_key(format!("graphics.animation.builder.keyValue.{index}.point.{point}.remove"))
                        .show(ui)
                        .clicked()
                    {
                        remove = Some(point);
                    }
                });
                p[0] = x;
                p[1] = y;
            }
            if let Some(point) = remove.filter(|_| count > 3) {
                points.remove(point);
            }
            let mut add = false;
            Row::new().show(ui, |ui, _| {
                add = Button::new(tl!("Add Point").to_string())
                    .enabled(count < 64)
                    .automation_key(format!("graphics.animation.builder.keyValue.{index}.addPoint"))
                    .show(ui)
                    .clicked();
            });
            if add && points.len() < 64 {
                let last = points.last().copied().unwrap_or([0.0, 0.0]);
                points.push(last);
            }
        }
        AnimationBuilderValue::Path { closed, vertices } => {
            let mut is_closed = *closed;
            let can_close = vertices.len() >= 3;
            Row::new().show(ui, |ui, _| {
                let shown = Checkbox::new(Bind::bound(&mut is_closed))
                    .label(tl!("Closed"))
                    .enabled(can_close)
                    .automation_key(format!("graphics.animation.builder.keyValue.{index}.closed"))
                    .show(ui);
                for event in &shown.events {
                    *closed = event.value().copied().unwrap_or(is_closed);
                }
            });
            let min = if *closed { 3 } else { 2 };
            let count = vertices.len();
            let mut remove_vertex = None;
            for (at, vertex) in vertices.iter_mut().enumerate() {
                let (mut x, mut y) = (vertex.p[0], vertex.p[1]);
                let [mut in_x, mut in_y] = vertex.t_in.unwrap_or([0.0, 0.0]);
                let [mut out_x, mut out_y] = vertex.t_out.unwrap_or([0.0, 0.0]);
                Row::new().show(ui, |ui, _| {
                    Text::new(format!("#{}", at + 1)).role(TypeRole::Body).show(ui);
                    value_field(ui, tl!("X"), &mut x, -1_000_000.0..=1_000_000.0, 1, &format!("graphics.animation.builder.keyValue.{index}.vertex.{at}.x"));
                    value_field(ui, tl!("Y"), &mut y, -1_000_000.0..=1_000_000.0, 1, &format!("graphics.animation.builder.keyValue.{index}.vertex.{at}.y"));
                    if Button::new(tl!("Remove").to_string())
                        .enabled(count > min)
                        .automation_key(format!("graphics.animation.builder.keyValue.{index}.vertex.{at}.remove"))
                        .show(ui)
                        .clicked()
                    {
                        remove_vertex = Some(at);
                    }
                });
                Row::new().show(ui, |ui, _| {
                    Text::new(tl!("In")).role(TypeRole::Body).show(ui);
                    value_field(
                        ui,
                        tl!("X"),
                        &mut in_x,
                        -1_000_000.0..=1_000_000.0,
                        1,
                        &format!("graphics.animation.builder.keyValue.{index}.vertex.{at}.in.x"),
                    );
                    value_field(
                        ui,
                        tl!("Y"),
                        &mut in_y,
                        -1_000_000.0..=1_000_000.0,
                        1,
                        &format!("graphics.animation.builder.keyValue.{index}.vertex.{at}.in.y"),
                    );
                    Text::new(tl!("Out")).role(TypeRole::Body).show(ui);
                    value_field(
                        ui,
                        tl!("X"),
                        &mut out_x,
                        -1_000_000.0..=1_000_000.0,
                        1,
                        &format!("graphics.animation.builder.keyValue.{index}.vertex.{at}.out.x"),
                    );
                    value_field(
                        ui,
                        tl!("Y"),
                        &mut out_y,
                        -1_000_000.0..=1_000_000.0,
                        1,
                        &format!("graphics.animation.builder.keyValue.{index}.vertex.{at}.out.y"),
                    );
                });
                vertex.p = [x, y];
                vertex.t_in = (in_x != 0.0 || in_y != 0.0).then_some([in_x, in_y]);
                vertex.t_out = (out_x != 0.0 || out_y != 0.0).then_some([out_x, out_y]);
            }
            if let Some(at) = remove_vertex.filter(|_| count > min) {
                vertices.remove(at);
            }
            let mut add_vertex = false;
            Row::new().show(ui, |ui, _| {
                add_vertex = Button::new(tl!("Add Vertex").to_string())
                    .enabled(count < 128)
                    .automation_key(format!("graphics.animation.builder.keyValue.{index}.addVertex"))
                    .show(ui)
                    .clicked();
            });
            if add_vertex && vertices.len() < 128 {
                let last = vertices.last().map(|v| v.p).unwrap_or([0.0, 0.0]);
                vertices.push(AnimationBuilderVertex { p: [(last[0] + 20.0).min(1_000_000.0), last[1]], t_in: None, t_out: None });
            }
        }
        AnimationBuilderValue::Choice { value } => {
            if let AnimationValueKind::Choice(options) = kind {
                if !options.contains(&value.as_str()) {
                    *value = options.first().copied().unwrap_or("").to_string();
                }
                let entries: Vec<Entry<String>> = options.iter().map(|option| Entry::new((*option).to_string(), translated(option)).key(*option)).collect();
                select_field(ui, tl!("Value"), value, &entries, &format!("graphics.animation.builder.keyValue.{index}"));
            }
        }
    }
}

fn builder_key_row(ui: &mut egui::Ui, index: usize, key: &mut AnimationBuilderKey, kind: AnimationValueKind) -> bool {
    let mut remove = false;
    Row::new().show(ui, |ui, _| {
        number_field(ui, tl!("Time"), &mut key.time, 0.0..=3600.0, &format!("graphics.animation.builder.keyTime.{index}"));
        if !matches!(kind, AnimationValueKind::Curve | AnimationValueKind::Path) {
            builder_value_field(ui, index, key, kind);
        }
        if !is_hold_only(kind) {
            let mut curve = key.easing.clone().unwrap_or_default();
            if select_field(ui, tl!("Curve"), &mut curve, &key_curve_entries(), &format!("graphics.animation.builder.keyCurve.{index}")) {
                key.easing = if curve.is_empty() { None } else { Some(curve) };
            }
        }
        remove = Button::new(tl!("Remove").to_string()).automation_key(format!("graphics.animation.builder.removeKey.{index}")).show(ui).clicked();
    });
    if matches!(kind, AnimationValueKind::Curve | AnimationValueKind::Path) {
        builder_value_field(ui, index, key, kind);
    }
    remove
}

struct BuilderSave {
    tracks: Vec<AnimationBuilderTrack>,
    keys: Vec<AnimationBuilderKey>,
    parameter: String,
    easing: String,
    placement: String,
    duration: f64,
}

fn save_builder_preset(app: &mut FilmcraftApp, draft: BuilderSave, preset_name: &str, delay: f64) {
    let mut all = draft.tracks;
    if draft.keys.len() >= 2 {
        all.push(AnimationBuilderTrack { parameter: draft.parameter, easing: draft.easing.clone(), keys: draft.keys });
    }
    let tracks_json: Vec<Value> = all.iter().map(builder_track_json).collect();
    let mut params = json!({
        "name": preset_name.trim(), "tracks": tracks_json,
        "delay": delay, "placement": draft.placement, "easing": draft.easing,
    });
    if draft.duration > 0.0 {
        params["duration"] = json!(draft.duration);
    }
    match app.session.execute("graphics.animation.savePreset", params) {
        Ok(value) => {
            if let Some(id) = value["preset"]["id"].as_str() {
                app.ui.gfx_templates.animation_preset = id.to_string();
                app.ui.gfx_templates.animation_mask_preset = id.to_string();
            }
            let builder = &mut app.ui.gfx_templates;
            builder.animation_preset_name.clear();
            builder.animation_builder_tracks.clear();
            builder.animation_builder_keys.clear();
            builder.animation_builder_duration = 0.0;
            builder.animation_duration = 0.0;
            builder.animation_easing = draft.easing;
            app.ui.status = tl!("Animation preset saved").to_string();
        }
        Err(error) => app.ui.status = error.to_string(),
    }
}

fn load_preset_into_builder(app: &mut FilmcraftApp, entry: &AnimationPresetEntry) {
    let tracks: Vec<AnimationBuilderTrack> = entry.tracks.iter().map(|track| builder_track_from_engine(track, &entry.default_easing)).collect();
    let status = {
        let builder = &mut app.ui.gfx_templates;
        builder.animation_builder_parameter = entry.parameters.first().cloned().unwrap_or_else(|| "opacity".to_string());
        builder.animation_builder_easing = entry.default_easing.clone();
        builder.animation_builder_placement = entry.placement.name().to_string();
        builder.animation_builder_duration = entry.default_duration;
        builder.animation_builder_keys.clear();
        builder.animation_builder_tracks = tracks;
        builder.animation_preset_name = entry.name.clone();
        builder.animation_delay = entry.default_delay;
        builder.animation_duration = 0.0;
        builder.animation_easing = entry.default_easing.clone();
        tl!("Preset loaded into builder").to_string()
    };
    app.ui.status = status;
}

fn animation_builder_ui(app: &mut FilmcraftApp, ui: &mut egui::Ui, params: Vec<LayerAnimationParameter>) {
    let mut parameter = app.ui.gfx_templates.animation_builder_parameter.clone();
    if params.is_empty() {
        return;
    }
    let section_key = "gfx:Text Animation Keyframe Builder".to_string();
    let mut open = crate::panels::graphics_templates::section_open(app, &section_key);
    if !params.iter().any(|param| param.id == parameter) {
        parameter = params[0].id.to_string();
    }
    let mut easing = app.ui.gfx_templates.animation_builder_easing.clone();
    if easing.is_empty() {
        easing = "easeInOut".into();
    }
    let mut placement = app.ui.gfx_templates.animation_builder_placement.clone();
    if placement.is_empty() {
        placement = "start".into();
    }
    let mut duration = app.ui.gfx_templates.animation_builder_duration.max(0.0);
    let mut keys = app.ui.gfx_templates.animation_builder_keys.clone();
    let mut tracks = app.ui.gfx_templates.animation_builder_tracks.clone();
    let preset_name = app.ui.gfx_templates.animation_preset_name.clone();
    let delay = app.ui.gfx_templates.animation_delay.max(0.0);
    let mut save = false;

    crate::panels::graphics::property_section(tl!("Keyframe Builder").to_string())
        .automation_key("graphics.section.TextAnimationBuilder")
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            crate::panels::graphics::section_rows(ui, |ui| {
                let param_entries: Vec<Entry<String>> =
                    params.iter().map(|param| Entry::new(param.id.to_string(), translated(param.label)).key(param.id)).collect();
                if select_field(ui, tl!("Parameter"), &mut parameter, &param_entries, "graphics.animation.builder.parameter")
                    && let Some(param) = params.iter().find(|param| param.id == parameter)
                {
                    keys = seed_builder_keys(param);
                }
                let Some(current_param) = params.iter().find(|param| param.id == parameter) else { return };
                if !is_hold_only(current_param.kind) {
                    select_field(ui, tl!("Track Curve"), &mut easing, &easing_entries(), "graphics.animation.builder.easing");
                }
                let placements: Vec<Entry<String>> = [("start", tl!("Start")), ("end", tl!("End"))]
                    .into_iter()
                    .map(|(value, label)| Entry::new(value.to_string(), label.to_string()).key(value))
                    .collect();
                select_field(ui, tl!("Placement"), &mut placement, &placements, "graphics.animation.builder.placement");
                number_field(ui, tl!("Preset Duration"), &mut duration, 0.0..=3600.0, "graphics.animation.builder.duration");
                Text::new(tl!("0 = end of last keyframe")).role(TypeRole::Body).shade(Shade::Muted).show(ui);
                let mut remove_key = None;
                for (index, key) in keys.iter_mut().enumerate() {
                    if builder_key_row(ui, index, key, current_param.kind) {
                        remove_key = Some(index);
                    }
                }
                if let Some(index) = remove_key {
                    keys.remove(index);
                }
                let mut add_track = false;
                Row::new().show(ui, |ui, _| {
                    if Button::new(tl!("Add Keyframe").to_string()).automation_key("graphics.animation.builder.addKey").show(ui).clicked() {
                        let time = keys.last().map_or(0.0, |key| key.time + 1.0);
                        if duration > 0.0 && time > duration {
                            duration = time;
                        }
                        keys.push(AnimationBuilderKey { time, value: default_builder_value(current_param), easing: None });
                    }
                    add_track = Button::new(tl!("Add Track").to_string())
                        .enabled(keys.len() >= 2)
                        .automation_key("graphics.animation.builder.addTrack")
                        .show(ui)
                        .clicked();
                });
                if add_track {
                    let committed = std::mem::take(&mut keys);
                    tracks.push(AnimationBuilderTrack { parameter: parameter.clone(), easing: easing.clone(), keys: committed });
                }
                let mut edit_track = None;
                let mut remove_track = None;
                for (index, track) in tracks.iter().enumerate() {
                    Row::new().show(ui, |ui, _| {
                        let full_kind = params.iter().find(|param| param.id == track.parameter).map(|param| param.kind);
                        let easing_name = if full_kind.is_some_and(is_hold_only) { "Hold" } else { track.easing.as_str() };
                        let summary = format!("{} · {} · {}", parameter_label(&params, &track.parameter), translated(easing_name), track.keys.len());
                        Text::new(summary).role(TypeRole::Body).show(ui);
                        if Button::new(tl!("Edit Track").to_string()).automation_key(format!("graphics.animation.builder.editTrack.{index}")).show(ui).clicked()
                        {
                            edit_track = Some(index);
                        }
                        if Button::new(tl!("Remove").to_string()).automation_key(format!("graphics.animation.builder.removeTrack.{index}")).show(ui).clicked() {
                            remove_track = Some(index);
                        }
                    });
                }
                if let Some(index) = edit_track {
                    let track = tracks.remove(index);
                    parameter = track.parameter;
                    easing = track.easing;
                    keys = track.keys;
                } else if let Some(index) = remove_track {
                    tracks.remove(index);
                }
                let has_tracks = !tracks.is_empty() || keys.len() >= 2;
                save = Button::new(tl!("Save Keyframe Preset").to_string())
                    .enabled(has_tracks && !preset_name.trim().is_empty())
                    .automation_key("graphics.animation.builder.savePreset")
                    .show(ui)
                    .clicked();
            });
        });
    crate::panels::graphics_templates::section_sync(app, section_key, open);

    app.ui.gfx_templates.animation_builder_parameter = parameter.clone();
    app.ui.gfx_templates.animation_builder_easing = easing.clone();
    app.ui.gfx_templates.animation_builder_placement = placement.clone();
    app.ui.gfx_templates.animation_builder_duration = duration;
    app.ui.gfx_templates.animation_builder_keys = keys.clone();
    app.ui.gfx_templates.animation_builder_tracks = tracks.clone();
    if save {
        let draft = BuilderSave { tracks, keys, parameter, easing, placement, duration };
        save_builder_preset(app, draft, &preset_name, delay);
    }
}

pub(crate) fn animation_section(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, layer: usize, effect: &EffectInstance) {
    let shape = effect.effect == SHAPE_LAYER;
    if !shape && effect.effect != TEXT_LAYER {
        return;
    }
    let mask_defaults: Vec<ParamValue> = effect.masks.iter().map(|mask| mask.path.value.clone()).collect();
    let key = "gfx:Text Animation".to_string();
    let mut open = crate::panels::graphics_templates::section_open(app, &key);
    let presets: Vec<AnimationPresetEntry> =
        graphic_animations::preset_entries(&app.session).into_iter().filter(|preset| !shape || !preset.text_only).collect();
    let layer_params = graphic_animations::animatable_parameters(&effect.effect);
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
    let mut load = false;

    let title = if shape { tl!("Layer Animation") } else { tl!("Text Animation") };
    crate::panels::graphics::property_section(title.to_string()).automation_key("graphics.section.TextAnimation").open(Bind::bound(&mut open)).show(
        ui,
        |ui, _| {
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
                let description = if current.keyframed {
                    let names: Vec<String> = current.parameters.iter().map(|id| parameter_label(&layer_params, id)).collect();
                    format!("{} · {}", tl!("Custom keyframe preset"), names.join(", "))
                } else if current.custom {
                    format!("{} · {}", tl!("Custom preset"), translated(&current.description))
                } else {
                    translated(&current.description)
                };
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
                select_field(ui, tl!("Easing"), &mut easing, &easing_entries(), "graphics.animation.easing");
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
                        .enabled(!preset_name.trim().is_empty() && !current.keyframed)
                        .automation_key("graphics.animation.savePreset")
                        .show(ui)
                        .clicked();
                    delete = Button::new(tl!("Delete Preset").to_string())
                        .enabled(current.custom)
                        .automation_key("graphics.animation.deletePreset")
                        .show(ui)
                        .clicked();
                    load = Button::new(tl!("Load into Builder").to_string())
                        .enabled(current.custom && current.keyframed)
                        .automation_key("graphics.animation.builder.loadPreset")
                        .show(ui)
                        .clicked();
                });
            });
        },
    );
    crate::panels::graphics_templates::section_sync(app, key, open);

    app.ui.gfx_templates.animation_preset = selected.clone();
    app.ui.gfx_templates.animation_duration = duration;
    app.ui.gfx_templates.animation_delay = delay;
    app.ui.gfx_templates.animation_direction = direction.clone();
    app.ui.gfx_templates.animation_easing = easing.clone();
    app.ui.gfx_templates.animation_preset_name = preset_name.clone();
    let current_entry = entry_of(&presets, &selected).cloned();
    let needs_direction = current_entry.as_ref().is_some_and(|preset| preset.needs_direction);
    let keyframed = current_entry.as_ref().is_some_and(|preset| preset.keyframed);
    if apply {
        let mut params = json!({
            "clip": clip.0, "layer": layer, "preset": selected,
            "duration": duration, "delay": delay,
        });
        let keep_track_curves = keyframed && current_entry.as_ref().is_some_and(|preset| preset.default_easing == easing);
        if !keep_track_curves {
            params["easing"] = json!(easing);
        }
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
    if load && let Some(entry) = current_entry.as_ref().filter(|entry| entry.keyframed) {
        load_preset_into_builder(app, entry);
    }
    let params = builder_params(&app.ui.gfx_templates.animation_builder_tracks, &app.ui.gfx_templates.animation_builder_parameter, &mask_defaults);
    animation_builder_ui(app, ui, params);
}

/// Parameters of the clip-effect keyframe builder: the masks of `effect` present now, plus any
/// higher mask index already loaded in a track so a saved preset can still be edited.
fn clip_builder_params(tracks: &[AnimationBuilderTrack], current: &str, effect: &EffectInstance) -> Vec<LayerAnimationParameter> {
    let defaults: Vec<ParamValue> = effect.masks.iter().map(|mask| mask.path.value.clone()).collect();
    let highest = tracks.iter().filter_map(|track| mask_path_index(&track.parameter)).chain(mask_path_index(current)).map(|index| index + 1).max().unwrap_or(0);
    graphic_animations::mask_path_parameters(&defaults, effect.masks.len().max(highest).max(1))
}

/// State of one frame of the clip-effect mask animation controls.
struct ClipMaskDraft {
    selected_effect: usize,
    selected_preset: String,
    duration: f64,
    delay: f64,
    easing: String,
    apply: bool,
    clear: bool,
    load: bool,
}

fn clip_mask_presets(app: &FilmcraftApp) -> Vec<AnimationPresetEntry> {
    graphic_animations::preset_entries(&app.session)
        .into_iter()
        .filter(|preset| preset.keyframed && !preset.tracks.is_empty() && preset.tracks.iter().all(|track| mask_path_index(&track.parameter).is_some()))
        .collect()
}

fn clip_mask_preset_rows(ui: &mut egui::Ui, presets: &[AnimationPresetEntry], draft: &mut ClipMaskDraft) {
    if presets.is_empty() {
        Text::new(tl!("No mask animation presets")).role(TypeRole::Body).shade(Shade::Muted).show(ui);
        return;
    }
    let entries: Vec<Entry<String>> =
        presets.iter().map(|preset| Entry::new(preset.id.clone(), format!("{} · {}", preset.name, tl!("Custom"))).key(preset.id.clone())).collect();
    select_field(ui, tl!("Preset"), &mut draft.selected_preset, &entries, "properties.maskAnimation.preset");
    let Some(current) = entry_of(presets, &draft.selected_preset) else { return };
    number_field(ui, tl!("Duration"), &mut draft.duration, 0.05..=60.0, "properties.maskAnimation.duration");
    number_field(ui, tl!("Delay"), &mut draft.delay, 0.0..=60.0, "properties.maskAnimation.delay");
    select_field(ui, tl!("Easing"), &mut draft.easing, &easing_entries(), "properties.maskAnimation.easing");
    let names: Vec<String> = current.parameters.iter().map(|id| parameter_label(&[], id)).collect();
    Text::new(names.join(", ")).role(TypeRole::Body).shade(Shade::Muted).show(ui);
}

fn clip_mask_action_row(ui: &mut egui::Ui, presets: &[AnimationPresetEntry], draft: &mut ClipMaskDraft) {
    let has_preset = entry_of(presets, &draft.selected_preset).is_some();
    let custom_preset = entry_of(presets, &draft.selected_preset).is_some_and(|preset| preset.custom);
    Row::new().show(ui, |ui, _| {
        draft.apply = Button::new(tl!("Apply Animation").to_string())
            .variant(craft::theme::Variant::PRIMARY)
            .enabled(has_preset)
            .automation_key("properties.maskAnimation.apply")
            .show(ui)
            .clicked();
        draft.clear = Button::new(tl!("Clear Animation").to_string()).automation_key("properties.maskAnimation.clear").show(ui).clicked();
        draft.load =
            Button::new(tl!("Load into Builder").to_string()).enabled(custom_preset).automation_key("graphics.animation.builder.loadPreset").show(ui).clicked();
    });
}

fn apply_clip_mask_animation(app: &mut FilmcraftApp, clip: ClipId, preset: &AnimationPresetEntry, draft: &ClipMaskDraft) {
    let mut params = json!({
        "clip": clip.0, "effect": draft.selected_effect, "preset": draft.selected_preset,
        "duration": draft.duration, "delay": draft.delay,
    });
    let keep_track_curves = preset.keyframed && preset.default_easing == draft.easing;
    if !keep_track_curves {
        params["easing"] = json!(draft.easing);
    }
    match app.session.execute("graphics.animation.apply", params) {
        Ok(value) => {
            let name = value["name"].as_str().map(translated).unwrap_or_else(|| draft.selected_preset.clone());
            app.ui.status = tlf!("Applied animation {name}", name = name);
        }
        Err(error) => app.ui.status = error.to_string(),
    }
}

fn run_clip_mask_actions(app: &mut FilmcraftApp, clip: ClipId, draft: &ClipMaskDraft, current: Option<&AnimationPresetEntry>) {
    if draft.apply
        && let Some(preset) = current
    {
        apply_clip_mask_animation(app, clip, preset, draft);
    }
    if draft.clear {
        match app.session.execute("graphics.animation.clear", json!({"clip": clip.0, "effect": draft.selected_effect})) {
            Ok(_) => app.ui.status = tl!("Animation cleared").to_string(),
            Err(error) => app.ui.status = error.to_string(),
        }
    }
    if draft.load
        && let Some(preset) = current.filter(|preset| preset.custom)
    {
        load_preset_into_builder(app, preset);
    }
}

/// Mask animation of a clip's video effects in the Properties inspector: choose a maskable effect
/// (Opacity, a video effect) and a keyframe mask preset, apply or clear it, and edit mask path
/// tracks in the keyframe builder. The generic `graphics.animation.*` commands do the work.
pub(crate) fn clip_animation_section(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem) {
    let effects: Vec<(usize, &EffectInstance)> = it.effects.iter().enumerate().filter(|(_, effect)| crate::panels::masks::maskable(effect)).collect();
    if effects.is_empty() {
        return;
    }
    let stored_effect = app.ui.gfx_templates.animation_builder_effect.parse::<usize>().ok();
    let selected_effect = stored_effect.filter(|index| effects.iter().any(|(i, _)| i == index)).unwrap_or(effects[0].0);
    let effect_entries: Vec<Entry<String>> = effects
        .iter()
        .map(|(index, effect)| {
            let name = effect.def().map_or_else(|| effect.effect.clone(), |def| translated(def.name));
            Entry::new(index.to_string(), name).key(index.to_string())
        })
        .collect();
    let presets = clip_mask_presets(app);
    let mut selected_preset = app.ui.gfx_templates.animation_mask_preset.clone();
    if !presets.iter().any(|preset| preset.id == selected_preset) {
        selected_preset = presets.first().map(|preset| preset.id.clone()).unwrap_or_default();
    }
    let default = entry_of(&presets, &selected_preset).or_else(|| presets.first());
    let mut draft = ClipMaskDraft {
        selected_effect,
        selected_preset,
        duration: if app.ui.gfx_templates.animation_duration > 0.0 {
            app.ui.gfx_templates.animation_duration
        } else {
            default.map_or(0.6, |preset| preset.default_duration)
        },
        delay: app.ui.gfx_templates.animation_delay.max(0.0),
        easing: if app.ui.gfx_templates.animation_easing.is_empty() { "easeInOut".to_string() } else { app.ui.gfx_templates.animation_easing.clone() },
        apply: false,
        clear: false,
        load: false,
    };
    if entry_of(&presets, &draft.selected_preset).is_none()
        && let Some(first) = presets.first()
    {
        draft.duration = first.default_duration;
        draft.delay = first.default_delay;
        draft.easing = first.default_easing.clone();
    }
    let mut effect_value = draft.selected_effect.to_string();
    let section_key = "props:Mask Animation".to_string();
    let mut open = crate::panels::graphics_templates::section_open(app, &section_key);
    crate::panels::graphics::property_section(tl!("Mask Animation").to_string())
        .automation_key("graphics.section.MaskAnimation")
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            crate::panels::graphics::section_rows(ui, |ui| {
                if select_field(ui, tl!("Effect"), &mut effect_value, &effect_entries, "graphics.animation.builder.effect")
                    && let Ok(index) = effect_value.parse::<usize>()
                {
                    draft.selected_effect = index;
                }
                if !it.effects.get(draft.selected_effect).is_some_and(|effect| !effect.masks.is_empty()) {
                    Text::new(tl!("Add a mask to this effect in Effect Controls to animate its path")).role(TypeRole::Body).shade(Shade::Muted).show(ui);
                    return;
                }
                clip_mask_preset_rows(ui, &presets, &mut draft);
                clip_mask_action_row(ui, &presets, &mut draft);
            });
        });
    crate::panels::graphics_templates::section_sync(app, section_key, open);
    app.ui.gfx_templates.animation_builder_effect = draft.selected_effect.to_string();
    app.ui.gfx_templates.animation_mask_preset = draft.selected_preset.clone();
    app.ui.gfx_templates.animation_duration = draft.duration;
    app.ui.gfx_templates.animation_delay = draft.delay;
    app.ui.gfx_templates.animation_easing = draft.easing.clone();
    let Some(target_effect) = it.effects.get(draft.selected_effect).cloned() else { return };
    let current = entry_of(&presets, &draft.selected_preset).cloned();
    run_clip_mask_actions(app, clip, &draft, current.as_ref());
    if !target_effect.masks.is_empty() {
        let params = clip_builder_params(&app.ui.gfx_templates.animation_builder_tracks, &app.ui.gfx_templates.animation_builder_parameter, &target_effect);
        animation_builder_ui(app, ui, params);
    }
}
