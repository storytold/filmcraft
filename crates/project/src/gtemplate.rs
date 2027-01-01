//! Graphics templates (`.fcgt`): FilmCraft's own format for reusable graphics with editable
//! properties, the counterpart of motion graphics templates in other editors.
//!
//! A template file is UTF-8 JSON ([`GraphicsTemplate`]):
//!
//! ```json
//! {
//!   "format": "filmcraft.graphicsTemplate",
//!   "version": 2,
//!   "id": "user:my-lower-third",
//!   "name": "My Lower Third",
//!   "category": "Lower Thirds",
//!   "description": "", "author": "", "license": "", "tags": [],
//!   "canvas": [1920, 1080],
//!   "duration": 1270080000000,
//!   "layers": [ /* graphic_text / graphic_shape effect instances, as in a project file */ ],
//!   "graphic": { /* roll, intro / outro (GraphicMeta) */ },
//!   "controls": [ {
//!     "id": "name", "name": "Name", "kind": "text", "layer": 1, "param": "text",
//!     "group": "Text", "default": "Alex Morgan"
//!   } ],
//!   "presets": [ { "id": "midnight", "name": "Midnight", "values": { "slab_color": "#111827" } } ],
//!   "resources": { "fonts": [ { "family": "…", "style": "…", "license": "OFL-1.1", "data": "<base64>" } ] }
//! }
//! ```
//!
//! - `version` is the format version; readers refuse newer versions. Version 1 files (without
//!   groups, choices, defaults and presets) are read and upgraded.
//! - Layers are referenced by their [`LayerExtra::uid`](crate::graphic_design::LayerExtra); every
//!   layer of a template has one.
//! - `controls` are the properties a user of the template edits (Essential Graphics ▸ Edit):
//!   text, colour, slider (with `min` / `max`), checkbox, font, position or choice (with
//!   `options`), each bound to one layer parameter (`enabled` = the layer's visibility). Controls
//!   with the same `group` are shown together under a collapsible heading; `default` is the value
//!   Reset restores.
//! - `presets` are named sets of control values (variants such as Light or Dark); applying one
//!   sets those controls in one undo step.
//! - `resources.fonts` optionally embeds font files (base64) that the template needs; installing
//!   the template registers them. Only embed fonts whose licence allows redistribution.
//!
//! FilmCraft never reads Adobe `.mogrt` files (or any other application's template format);
//! [`GraphicsTemplate::from_bytes`] rejects ZIP archives with a message saying so.
//!
//! The built-in templates ([`builtin_templates`]) are original designs made for FilmCraft in code
//! (no image, font or template files), under the project licence.

use std::collections::{BTreeMap, HashMap, HashSet};

use filmcraft_geom::Vec2;
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::effect::EffectInstance;
use crate::graphic::{self, new_shape_layer, new_text_layer};
use crate::graphic_design::{GraphicMeta, LayerExtra, Pin, PinTarget, Roll, RollMode};
use crate::keyframe::{Interpolation, Keyframe, Param, ParamValue};

pub const TEMPLATE_FORMAT: &str = "filmcraft.graphicsTemplate";
pub const TEMPLATE_VERSION: u32 = 2;
pub const TEMPLATE_EXTENSION: &str = "fcgt";

/// Kind of an editable template property.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ControlKind {
    #[default]
    Text,
    Color,
    Slider,
    Checkbox,
    Font,
    Position,
    Choice,
}

impl ControlKind {
    pub const ALL: [ControlKind; 7] =
        [ControlKind::Text, ControlKind::Color, ControlKind::Slider, ControlKind::Checkbox, ControlKind::Font, ControlKind::Position, ControlKind::Choice];
    pub fn name(self) -> &'static str {
        match self {
            ControlKind::Text => "text",
            ControlKind::Color => "color",
            ControlKind::Slider => "slider",
            ControlKind::Checkbox => "checkbox",
            ControlKind::Font => "font",
            ControlKind::Position => "position",
            ControlKind::Choice => "choice",
        }
    }
    pub fn from_name(s: &str) -> Option<ControlKind> {
        let s = s.to_ascii_lowercase();
        let s = if s == "colour" { "color".to_string() } else { s };
        ControlKind::ALL.into_iter().find(|k| k.name() == s)
    }
    /// The kind that edits parameter `param` of a layer.
    pub fn for_param(param: &str) -> ControlKind {
        match param {
            "text" | "name" => ControlKind::Text,
            "font" | "font_style" => ControlKind::Font,
            "position" | "anchor" => ControlKind::Position,
            "enabled" => ControlKind::Checkbox,
            p if p.ends_with("_color") => ControlKind::Color,
            p => match crate::find_effect(graphic::TEXT_LAYER)
                .and_then(|d| d.param(p))
                .or_else(|| crate::find_effect(graphic::SHAPE_LAYER).and_then(|d| d.param(p)))
            {
                Some(d) => match &d.default {
                    ParamValue::Bool(_) => ControlKind::Checkbox,
                    ParamValue::Color(_) => ControlKind::Color,
                    ParamValue::Vec2(_) => ControlKind::Position,
                    ParamValue::Text(_) => ControlKind::Text,
                    ParamValue::Choice(_) => ControlKind::Choice,
                    _ => ControlKind::Slider,
                },
                None => ControlKind::Slider,
            },
        }
    }
}

/// One option of a `choice` control: the layer value (`ParamValue::Choice`) and its label.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlOption {
    pub value: u32,
    pub label: String,
}

/// One editable property of a template (Essential Graphics ▸ Edit).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplateControl {
    /// Stable id (`[a-z0-9_-]`), unique in the template.
    pub id: String,
    /// Label shown to the user.
    pub name: String,
    pub kind: ControlKind,
    /// The layer (by uid) and parameter id it edits (`enabled` = layer visibility).
    pub layer: u64,
    pub param: String,
    /// Slider range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// Optional collapsible heading in Essential Graphics ▸ Edit; controls with the same group
    /// name are shown together.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Options of a `choice` control.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ControlOption>,
    /// Value Reset restores (as accepted by `graphics.template.set` for this control).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
}

/// A named set of control values (for example a Light or Dark variant of a template).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplatePreset {
    /// Stable id, unique in the template.
    pub id: String,
    /// Label shown to the user.
    pub name: String,
    /// Control id or name → value, as `graphics.template.set` accepts.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, Value>,
}

/// The template a placed graphic came from (kept on the clip, `GraphicMeta::template`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TemplateLink {
    pub id: String,
    pub name: String,
    pub controls: Vec<TemplateControl>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<TemplatePreset>,
    /// Id of the preset last applied, cleared when a control is edited by hand or reset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
}

/// A font embedded in a template.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontResource {
    pub family: String,
    pub style: String,
    /// SPDX id of the font's licence (must allow redistribution).
    pub license: String,
    /// Original file name (informational).
    pub file: String,
    /// The font file, base64.
    pub data: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Resources {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fonts: Vec<FontResource>,
}

impl Resources {
    pub fn is_empty(&self) -> bool {
        self.fonts.is_empty()
    }
}

/// A graphics template (`.fcgt`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphicsTemplate {
    pub format: String,
    pub version: u32,
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub author: String,
    pub license: String,
    pub tags: Vec<String>,
    /// Frame size the template was designed for.
    pub canvas: [u32; 2],
    /// Default clip duration.
    pub duration: Tick,
    pub layers: Vec<EffectInstance>,
    /// Roll / responsive time settings (`template` is not stored here).
    pub graphic: GraphicMeta,
    pub controls: Vec<TemplateControl>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<TemplatePreset>,
    #[serde(skip_serializing_if = "Resources::is_empty")]
    pub resources: Resources,
}

impl Default for GraphicsTemplate {
    fn default() -> Self {
        GraphicsTemplate {
            format: TEMPLATE_FORMAT.into(),
            version: TEMPLATE_VERSION,
            id: String::new(),
            name: String::new(),
            category: "My Templates".into(),
            description: String::new(),
            author: String::new(),
            license: String::new(),
            tags: Vec::new(),
            canvas: [1920, 1080],
            duration: Tick(5 * TICKS_PER_SECOND),
            layers: Vec::new(),
            graphic: GraphicMeta::default(),
            controls: Vec::new(),
            presets: Vec::new(),
            resources: Resources::default(),
        }
    }
}

/// Problems reading or validating a template.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum TemplateError {
    #[error(
        "this file is a ZIP archive (an Adobe .mogrt or another application's package?): FilmCraft does not read motion graphics templates from other applications, only its own .fcgt graphics templates"
    )]
    ForeignPackage,
    #[error("not a FilmCraft graphics template: {0}")]
    NotTemplate(String),
    #[error("this graphics template was made by a newer FilmCraft (format version {0}; this build reads up to {TEMPLATE_VERSION})")]
    TooNew(u32),
    #[error("invalid graphics template: {0}")]
    Invalid(String),
}

/// Lower-case slug of a name (`My Lower Third` → `my-lower-third`), retaining Unicode letters and digits.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() {
            s.extend(c.to_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() { "template".into() } else { s }
}

impl GraphicsTemplate {
    /// Serialize (pretty JSON).
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Read a template file. ZIP archives (such as `.mogrt` packages) are refused without being
    /// inspected.
    pub fn from_bytes(bytes: &[u8]) -> Result<GraphicsTemplate, TemplateError> {
        if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
            return Err(TemplateError::ForeignPackage);
        }
        let text =
            std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).map_err(|_| TemplateError::NotTemplate("not UTF-8 text".into()))?;
        let v: serde_json::Value = serde_json::from_str(text).map_err(|e| TemplateError::NotTemplate(e.to_string()))?;
        if v.get("format").and_then(|f| f.as_str()) != Some(TEMPLATE_FORMAT) {
            return Err(TemplateError::NotTemplate(format!("`format` is not \"{TEMPLATE_FORMAT}\"")));
        }
        let ver = v.get("version").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        if ver > TEMPLATE_VERSION {
            return Err(TemplateError::TooNew(ver));
        }
        if ver == 0 {
            return Err(TemplateError::Invalid("missing `version`".into()));
        }
        let t: GraphicsTemplate = serde_json::from_value(v).map_err(|e| TemplateError::Invalid(e.to_string()))?;
        t.validate()?;
        // Version 1 files lack entries added in later versions; write them as the current version.
        let mut t = t;
        t.version = TEMPLATE_VERSION;
        Ok(t)
    }

    /// Check the template's structure: layers are graphic layers with unique uids, controls
    /// point at existing layers and parameters, ids are unique, choice options exist, defaults
    /// and preset values fit their controls.
    pub fn validate(&self) -> Result<(), TemplateError> {
        let bad = |m: String| Err(TemplateError::Invalid(m));
        if self.name.trim().is_empty() {
            return bad("the template has no name".into());
        }
        if self.layers.is_empty() {
            return bad("the template has no layers".into());
        }
        if self.canvas[0] == 0 || self.canvas[1] == 0 || self.canvas[0] > 16384 || self.canvas[1] > 16384 {
            return bad(format!("bad canvas size {:?}", self.canvas));
        }
        let mut layers = HashMap::with_capacity(self.layers.len());
        for (i, l) in self.layers.iter().enumerate() {
            if !graphic::is_layer(l) {
                return bad(format!("layer {i} is `{}`, not a graphic layer", l.effect));
            }
            let uid = layer_uid(l);
            if uid == 0 || layers.insert(uid, l).is_some() {
                return bad(format!("layer {i} has no unique uid"));
            }
        }
        let mut ids = HashSet::with_capacity(self.controls.len());
        for c in &self.controls {
            if c.id.is_empty() || !ids.insert(c.id.as_str()) {
                return bad(format!("control `{}` has no unique id", c.name));
            }
            let Some(l) = layers.get(&c.layer) else {
                return bad(format!("control `{}` points at a missing layer", c.name));
            };
            if c.param != "enabled" && !l.params.contains_key(&c.param) {
                return bad(format!("control `{}`: the layer has no parameter `{}`", c.name, c.param));
            }
            if let Some(group) = &c.group
                && group.trim().is_empty()
            {
                return bad(format!("control `{}` has an empty group name", c.name));
            }
            if c.min.is_some_and(|x| !x.is_finite()) || c.max.is_some_and(|x| !x.is_finite()) {
                return bad(format!("control `{}` has a non-finite range", c.name));
            }
            if let (Some(min), Some(max)) = (c.min, c.max)
                && min > max
            {
                return bad(format!("control `{}` has min above max", c.name));
            }
            if c.kind == ControlKind::Choice {
                if c.options.is_empty() {
                    return bad(format!("choice control `{}` has no options", c.name));
                }
                if c.param == "enabled"
                    || !matches!(crate::find_effect(&l.effect).and_then(|d| d.param(&c.param)).map(|d| &d.kind), Some(crate::ParamKind::Choice(_)))
                {
                    return bad(format!("choice control `{}`: `{}` is not a choice parameter", c.name, c.param));
                }
                let option_count = match crate::find_effect(&l.effect).and_then(|d| d.param(&c.param)).map(|d| &d.kind) {
                    Some(crate::ParamKind::Choice(opts)) => opts.len() as u32,
                    _ => 0,
                };
                let mut values = HashSet::with_capacity(c.options.len());
                for o in &c.options {
                    if o.value >= option_count {
                        return bad(format!("choice control `{}`: option value {} is out of range", c.name, o.value));
                    }
                    if o.label.trim().is_empty() {
                        return bad(format!("choice control `{}`: an option has no label", c.name));
                    }
                    if !values.insert(o.value) {
                        return bad(format!("choice control `{}`: duplicate option value {}", c.name, o.value));
                    }
                }
            } else if !c.options.is_empty() {
                return bad(format!("control `{}`: only choice controls have options", c.name));
            }
            if let Some(value) = &c.default
                && !control_accepts(c, value)
            {
                return bad(format!("control `{}`: invalid default value", c.name));
            }
        }
        let mut preset_ids = HashSet::with_capacity(self.presets.len());
        for p in &self.presets {
            if p.id.trim().is_empty() || !preset_ids.insert(p.id.as_str()) {
                return bad(format!("preset `{}` has no unique id", p.name));
            }
            if p.name.trim().is_empty() {
                return bad(format!("preset `{}` has no name", p.id));
            }
            if p.values.is_empty() {
                return bad(format!("preset `{}` has no values", p.name));
            }
            let mut used = HashSet::with_capacity(p.values.len());
            for (key, value) in &p.values {
                let Some(c) = find_control(&self.controls, key) else {
                    return bad(format!("preset `{}`: the template has no property `{key}`", p.name));
                };
                if !used.insert(c.id.as_str()) {
                    return bad(format!("preset `{}`: property `{}` is set twice", p.name, c.id));
                }
                if !control_accepts(c, value) {
                    return bad(format!("preset `{}`: invalid value for property `{}`", p.name, c.id));
                }
            }
        }
        for f in &self.resources.fonts {
            if base64_decode(&f.data).is_none() {
                return bad(format!("font `{}` is not valid base64", f.family));
            }
        }
        Ok(())
    }

    /// The layers and settings for a graphic clip on a `canvas`-sized frame. When the frame size
    /// differs from the template's, the layers are scaled uniformly (fit) and centred, and pin
    /// distances scale with them. Both scale axes, including keyframes, are fitted even when
    /// Uniform Scale is off. The result links back to the template.
    pub fn instantiate(&self, canvas: (u32, u32)) -> (Vec<EffectInstance>, GraphicMeta) {
        let (w, h) = (canvas.0 as f64, canvas.1 as f64);
        let (tw, th) = (self.canvas[0] as f64, self.canvas[1] as f64);
        let s = (w / tw).min(h / th);
        let off = Vec2::new((w - tw * s) / 2.0, (h - th * s) / 2.0);
        let mut layers = self.layers.clone();
        if (s - 1.0).abs() > 1e-9 || off.x.abs() > 1e-9 || off.y.abs() > 1e-9 {
            for l in &mut layers {
                // Imported layers can omit parameters and rely on definition defaults. Make
                // both scale axes explicit before fitting so those defaults are scaled too.
                if let Some(def) = l.def() {
                    for key in ["scale", "scale_width"] {
                        if let Some(param) = def.param(key) {
                            l.params.entry(key.to_string()).or_insert_with(|| Param::new(param.default.clone()));
                        }
                    }
                }
                if let Some(p) = l.params.get_mut("position") {
                    p.map_values(|v| match v {
                        ParamValue::Vec2(q) if !q.x.is_nan() => ParamValue::Vec2(Vec2::new(q.x * s + off.x, q.y * s + off.y)),
                        o => o,
                    });
                }
                for key in ["scale", "scale_width"] {
                    if let Some(p) = l.params.get_mut(key) {
                        p.map_values(|v| match v {
                            ParamValue::Float(x) => ParamValue::Float(x * s),
                            o => o,
                        });
                    }
                }
                if let Some(pin) = l.layer.as_mut().and_then(|x| x.pin.as_mut()) {
                    pin.offsets.iter_mut().for_each(|o| *o *= s);
                }
            }
        }
        let mut meta = self.graphic.clone();
        meta.template =
            Some(TemplateLink { id: self.id.clone(), name: self.name.clone(), controls: self.controls.clone(), presets: self.presets.clone(), preset: None });
        (layers, meta)
    }
}

/// Find a control by id, or by name (case-insensitive), as `graphics.template.set` does.
pub fn find_control<'a>(controls: &'a [TemplateControl], key: &str) -> Option<&'a TemplateControl> {
    controls.iter().find(|c| c.id == key).or_else(|| controls.iter().find(|c| c.name.eq_ignore_ascii_case(key)))
}

impl TemplateControl {
    /// For a `choice` control, resolve a JSON value (an option's value or its label) to the
    /// layer's choice value.
    pub fn choice_value(&self, v: &Value) -> Option<u32> {
        match v {
            Value::Number(_) => {
                let n = u32::try_from(v.as_u64()?).ok()?;
                self.options.iter().any(|o| o.value == n).then_some(n)
            }
            Value::String(s) => {
                let s = s.trim();
                self.options
                    .iter()
                    .find(|o| o.label.eq_ignore_ascii_case(s))
                    .map(|o| o.value)
                    .or_else(|| s.parse::<u32>().ok().filter(|n| self.options.iter().any(|o| o.value == *n)))
            }
            _ => None,
        }
    }
}

/// Whether `v` is a value a control accepts (the shape `graphics.template.set` or a preset uses).
pub fn control_accepts(c: &TemplateControl, v: &Value) -> bool {
    match c.kind {
        ControlKind::Text => v.is_string(),
        ControlKind::Color => match v {
            Value::String(s) => filmcraft_color::parse_hex(s).is_some(),
            Value::Array(a) if a.len() == 3 || a.len() == 4 => a.iter().all(|x| x.as_f64().is_some_and(f64::is_finite)),
            _ => false,
        },
        ControlKind::Slider => v.as_f64().is_some_and(f64::is_finite),
        ControlKind::Checkbox => v.is_boolean(),
        ControlKind::Font => match v {
            Value::String(_) => true,
            Value::Object(o) => {
                o.get("family").is_some_and(Value::is_string) && o.get("style").is_none_or(Value::is_string) && o.keys().all(|k| k == "family" || k == "style")
            }
            _ => false,
        },
        ControlKind::Position => match v {
            Value::Array(a) if a.len() == 2 => a.iter().all(|x| x.as_f64().is_some_and(f64::is_finite)),
            _ => false,
        },
        ControlKind::Choice => c.choice_value(v).is_some(),
    }
}

/// A layer's uid (0 = none).
pub fn layer_uid(e: &EffectInstance) -> u64 {
    e.layer.as_ref().map_or(0, |x| x.uid)
}

/// Give every layer without a uid a fresh one (unique among `layers`).
pub fn ensure_uids(layers: &mut [EffectInstance]) -> bool {
    graphic::ensure_layer_uids(layers)
}

// ------------------------------------------------------------------------------------------------
// base64 (RFC 4648, standard alphabet, padded)
// ------------------------------------------------------------------------------------------------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                out.push(B64[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    // Strict standard base64: four characters per group, padding only at the very end (one or
    // two `=`), and no data after it. A stray `=` used to stop the decoder early and return a
    // truncated payload, which for a packed analysis reads as a valid shorter path.
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return None;
    }
    let pad = clean.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 || clean[..clean.len() - pad].contains(&b'=') {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0;
    for b in &clean[..clean.len() - pad] {
        let v = B64.iter().position(|&x| x == *b)? as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

// ------------------------------------------------------------------------------------------------
// Built-in templates (original designs)
// ------------------------------------------------------------------------------------------------

fn set(e: &mut EffectInstance, id: &str, v: ParamValue) {
    e.params.insert(id.to_string(), Param::new(v));
}

fn rgb(hex: u32) -> ParamValue {
    let c = |s: u32| ((hex >> s) & 0xff) as f32 / 255.0;
    ParamValue::Color([c(16), c(8), c(0), 1.0])
}

fn text(uid: u64, name: &str, s: &str, pos: (f64, f64), size: f64, style: &str) -> EffectInstance {
    let mut e = new_text_layer(s, Vec2::new(pos.0, pos.1), size);
    set(&mut e, "name", ParamValue::Text(name.into()));
    set(&mut e, "font", ParamValue::Text("Inter".into()));
    set(&mut e, "font_style", ParamValue::Text(style.into()));
    e.layer = Some(Box::new(LayerExtra { uid, ..Default::default() }));
    e
}

fn shape(uid: u64, name: &str, kind: u32, pos: (f64, f64), size: (f64, f64), color: u32) -> EffectInstance {
    let mut e = new_shape_layer(kind, Vec2::new(pos.0, pos.1), Vec2::new(size.0, size.1), vec![]);
    set(&mut e, "name", ParamValue::Text(name.into()));
    set(&mut e, "fill_color", rgb(color));
    e.layer = Some(Box::new(LayerExtra { uid, ..Default::default() }));
    e
}

fn pin(e: &mut EffectInstance, to: u64, edges: [bool; 4], offsets: [f64; 4]) {
    let p =
        Pin { to: if to == 0 { PinTarget::Frame } else { PinTarget::Layer(to) }, left: edges[0], top: edges[1], right: edges[2], bottom: edges[3], offsets };
    e.layer.get_or_insert_with(Default::default).pin = Some(p);
}

/// Write an entrance animation on a layer parameter. Times are seconds from the clip start; with
/// `ease` the first key eases out (slow start) and the last eases in (slow arrival).
fn key_animation(e: &mut EffectInstance, id: &str, points: &[(f64, ParamValue)], ease: bool) {
    let mut keys: Vec<Keyframe> = points.iter().map(|(seconds, value)| Keyframe::new(Tick::from_seconds_f64(*seconds), value.clone())).collect();
    if ease && keys.len() >= 2 {
        keys[0].interp = Interpolation::EaseOut;
        if let Some(last) = keys.last_mut() {
            last.interp = Interpolation::EaseIn;
        }
    }
    if let Some(param) = e.params.get_mut(id) {
        param.keyframes = keys;
    }
}

fn ctl(id: &str, name: &str, layer: u64, param: &str) -> TemplateControl {
    TemplateControl {
        id: id.into(),
        name: name.into(),
        kind: ControlKind::for_param(param),
        layer,
        param: param.into(),
        min: None,
        max: None,
        ..Default::default()
    }
}

fn slider(id: &str, name: &str, layer: u64, param: &str, min: f64, max: f64) -> TemplateControl {
    TemplateControl { min: Some(min), max: Some(max), ..ctl(id, name, layer, param) }
}

fn choice(id: &str, name: &str, layer: u64, param: &str, options: &[(u32, &str)]) -> TemplateControl {
    TemplateControl {
        kind: ControlKind::Choice,
        options: options.iter().map(|&(value, label)| ControlOption { value, label: label.into() }).collect(),
        ..ctl(id, name, layer, param)
    }
}

fn grouped(mut control: TemplateControl, group: &str) -> TemplateControl {
    control.group = Some(group.into());
    control
}

fn with_default(mut control: TemplateControl, value: Value) -> TemplateControl {
    control.default = Some(value);
    control
}

fn preset(id: &str, name: &str, values: &[(&str, Value)]) -> TemplatePreset {
    TemplatePreset { id: id.into(), name: name.into(), values: values.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect() }
}

fn builtin(
    id: &str,
    name: &str,
    category: &str,
    description: &str,
    seconds: i64,
    layers: Vec<EffectInstance>,
    controls: Vec<TemplateControl>,
) -> GraphicsTemplate {
    GraphicsTemplate {
        id: format!("builtin:{id}"),
        name: name.into(),
        category: category.into(),
        description: description.into(),
        author: "FilmCraft contributors".into(),
        license: "MIT OR Apache-2.0".into(),
        tags: vec![category.to_ascii_lowercase()],
        duration: Tick(seconds * TICKS_PER_SECOND),
        layers,
        controls,
        ..Default::default()
    }
}

/// The built-in templates: original FilmCraft designs (lower thirds, titles, end credits,
/// callouts, a ticker), defined here in code. Designed at 1920×1080 with the bundled Inter font.
pub fn builtin_templates() -> Vec<GraphicsTemplate> {
    let mut v = Vec::new();

    // Lower third: a slab that grows with the name, a small accent square and a role line.
    {
        let mut slab = shape(1, "Slab", 0, (400.0, 900.0), (560.0, 150.0), 0x1d4ed8);
        set(&mut slab, "opacity", ParamValue::Float(92.0));
        pin(&mut slab, 2, [true, false, true, false], [-40.0, 0.0, 48.0, 0.0]);
        let mut accent = shape(4, "Accent", 0, (130.0, 900.0), (12.0, 150.0), 0xfacc15);
        pin(&mut accent, 1, [true, false, false, false], [-12.0, 0.0, 0.0, 0.0]);
        let mut name = text(2, "Name", "Alex Morgan", (160.0, 895.0), 62.0, "SemiBold");
        set(&mut name, "fill_color", rgb(0xffffff));
        let mut role = text(3, "Role", "Field Producer", (162.0, 950.0), 36.0, "Regular");
        set(&mut role, "fill_color", rgb(0xdbeafe));
        let mut lower_third = builtin(
            "lower-third-slab",
            "Lower Third – Slab",
            "Lower Thirds",
            "Name and role on a coloured slab that widens with the name.",
            6,
            vec![slab, accent, name, role],
            vec![
                grouped(with_default(ctl("name", "Name", 2, "text"), json!("Alex Morgan")), "Text"),
                grouped(with_default(ctl("role", "Role", 3, "text"), json!("Field Producer")), "Text"),
                grouped(with_default(ctl("show_role", "Show Role", 3, "enabled"), json!(true)), "Text"),
                grouped(with_default(ctl("font", "Font", 2, "font"), json!({"family": "Inter", "style": "SemiBold"})), "Text"),
                grouped(
                    with_default(choice("name_align", "Name Alignment", 2, "align", &[(0, "Left"), (1, "Center"), (2, "Right"), (3, "Justify")]), json!(0)),
                    "Text",
                ),
                grouped(with_default(ctl("slab_color", "Slab Color", 1, "fill_color"), json!("#1d4ed8")), "Colors"),
                grouped(with_default(ctl("accent_color", "Accent Color", 4, "fill_color"), json!("#facc15")), "Colors"),
                grouped(with_default(ctl("text_color", "Name Color", 2, "fill_color"), json!("#ffffff")), "Colors"),
            ],
        );
        lower_third.presets = vec![
            preset("midnight", "Midnight", &[("slab_color", json!("#111827")), ("accent_color", json!("#38bdf8")), ("text_color", json!("#f8fafc"))]),
            preset("ocean", "Ocean", &[("slab_color", json!("#075985")), ("accent_color", json!("#fde68a")), ("text_color", json!("#ffffff"))]),
            preset("forest", "Forest", &[("slab_color", json!("#14532d")), ("accent_color", json!("#a7f3d0")), ("text_color", json!("#f0fdf4"))]),
        ];
        v.push(lower_third);
    }
    // Lower third: name with a rule underneath that stretches to the name's width.
    {
        let mut name = text(1, "Name", "Sam Rivera", (140.0, 900.0), 58.0, "Bold");
        let shadow = |e: &mut EffectInstance| {
            set(e, "shadow", ParamValue::Bool(true));
            set(e, "shadow_distance", ParamValue::Float(3.0));
            set(e, "shadow_blur", ParamValue::Float(12.0));
            set(e, "shadow_opacity", ParamValue::Float(60.0));
        };
        shadow(&mut name);
        let mut rule = shape(2, "Rule", 0, (300.0, 920.0), (320.0, 5.0), 0x22d3ee);
        pin(&mut rule, 1, [true, false, true, false], [0.0, 0.0, 0.0, 0.0]);
        let mut role = text(3, "Role", "Lead Engineer", (140.0, 966.0), 34.0, "Medium");
        set(&mut role, "tracking", ParamValue::Float(40.0));
        shadow(&mut role);
        v.push(builtin(
            "lower-third-rule",
            "Lower Third – Rule",
            "Lower Thirds",
            "Name over a thin rule that always matches the name's width.",
            6,
            vec![name, rule, role],
            vec![
                ctl("name", "Name", 1, "text"),
                ctl("role", "Role", 3, "text"),
                ctl("rule_color", "Rule Color", 2, "fill_color"),
                ctl("font", "Font", 1, "font"),
                slider("name_size", "Name Size", 1, "size", 24.0, 140.0),
            ],
        ));
    }
    // A single text layer for a plain title.
    {
        let mut title = text(1, "Title", "Title", (960.0, 540.0), 156.0, "Regular");
        set(&mut title, "align", ParamValue::Choice(1));
        v.push(builtin(
            "title-basic",
            "Title – Basic",
            "Titles",
            "A centered title with a single editable text layer.",
            5,
            vec![title],
            vec![
                ctl("title", "Title", 1, "text"),
                ctl("font", "Font", 1, "font"),
                slider("title_size", "Title Size", 1, "size", 24.0, 240.0),
                ctl("text_color", "Text Color", 1, "fill_color"),
            ],
        ));
    }
    // Centred title with a subtitle and a short rule between them.
    {
        let mut title = text(1, "Title", "THE LONG WAY HOME", (960.0, 520.0), 112.0, "Bold");
        set(&mut title, "align", ParamValue::Choice(1));
        set(&mut title, "tracking", ParamValue::Float(60.0));
        let mut rule = shape(2, "Rule", 0, (960.0, 556.0), (220.0, 4.0), 0xf97316);
        set(&mut rule, "opacity", ParamValue::Float(90.0));
        let mut sub = text(3, "Subtitle", "a story in three parts", (960.0, 628.0), 44.0, "Italic");
        set(&mut sub, "align", ParamValue::Choice(1));
        set(&mut sub, "fill_color", rgb(0xe5e7eb));
        v.push(builtin(
            "title-centered",
            "Title – Centered",
            "Titles",
            "Large centred title, accent rule and subtitle.",
            5,
            vec![title, rule, sub],
            vec![
                ctl("title", "Title", 1, "text"),
                ctl("subtitle", "Subtitle", 3, "text"),
                slider("title_size", "Title Size", 1, "size", 40.0, 240.0),
                ctl("title_color", "Title Color", 1, "fill_color"),
                ctl("accent", "Accent Color", 2, "fill_color"),
                ctl("font", "Font", 1, "font"),
            ],
        ));
    }
    // Title in a box (text background) with a soft shadow.
    {
        let mut title = text(1, "Title", "Chapter One", (960.0, 560.0), 96.0, "SemiBold");
        set(&mut title, "align", ParamValue::Choice(1));
        set(&mut title, "fill_color", rgb(0x111827));
        set(&mut title, "background", ParamValue::Bool(true));
        set(&mut title, "background_color", rgb(0xfef3c7));
        set(&mut title, "background_opacity", ParamValue::Float(100.0));
        set(&mut title, "background_size", ParamValue::Float(36.0));
        set(&mut title, "background_radius", ParamValue::Float(10.0));
        set(&mut title, "shadow", ParamValue::Bool(true));
        set(&mut title, "shadow_distance", ParamValue::Float(8.0));
        set(&mut title, "shadow_blur", ParamValue::Float(30.0));
        set(&mut title, "shadow_opacity", ParamValue::Float(45.0));
        v.push(builtin(
            "title-boxed",
            "Title – Boxed",
            "Titles",
            "A title on a rounded card with a soft shadow.",
            5,
            vec![title],
            vec![
                ctl("title", "Title", 1, "text"),
                ctl("text_color", "Text Color", 1, "fill_color"),
                ctl("box_color", "Box Color", 1, "background_color"),
                slider("box_opacity", "Box Opacity", 1, "background_opacity", 0.0, 100.0),
                ctl("position", "Position", 1, "position"),
            ],
        ));
    }
    // End credits that roll from below the frame to above it.
    {
        let mut heading = text(1, "Heading", "CREDITS", (960.0, 160.0), 72.0, "Bold");
        set(&mut heading, "align", ParamValue::Choice(1));
        set(&mut heading, "tracking", ParamValue::Float(120.0));
        let body = "Directed by\nJordan Lee\n\nWritten by\nPriya Natarajan\n\nEdited by\nMarco Bianchi\n\nMusic by\nHana Kobayashi\n\nMade with FilmCraft";
        let mut credits = text(2, "Credits", body, (960.0, 300.0), 46.0, "Regular");
        set(&mut credits, "align", ParamValue::Choice(1));
        set(&mut credits, "leading", ParamValue::Float(10.0));
        let mut t = builtin(
            "end-credits-roll",
            "End Credits – Roll",
            "End Credits",
            "Centred credits that roll up from below the frame and leave at the top.",
            12,
            vec![heading, credits],
            vec![
                ctl("heading", "Heading", 1, "text"),
                ctl("credits", "Credits", 2, "text"),
                ctl("font", "Font", 2, "font"),
                ctl("color", "Text Color", 2, "fill_color"),
            ],
        );
        t.graphic.roll = Roll { mode: RollMode::Roll, start_off_screen: true, end_off_screen: true, ..Default::default() };
        v.push(t);
    }
    // Callout: a label on a box with a pointer that follows it.
    {
        let mut label = text(1, "Label", "Look here", (1260.0, 380.0), 48.0, "SemiBold");
        set(&mut label, "fill_color", rgb(0xffffff));
        set(&mut label, "background", ParamValue::Bool(true));
        set(&mut label, "background_color", rgb(0xdc2626));
        set(&mut label, "background_opacity", ParamValue::Float(100.0));
        set(&mut label, "background_size", ParamValue::Float(18.0));
        set(&mut label, "background_radius", ParamValue::Float(6.0));
        let mut dot = shape(2, "Pointer", 1, (1200.0, 470.0), (34.0, 34.0), 0xdc2626);
        set(&mut dot, "stroke", ParamValue::Bool(true));
        set(&mut dot, "stroke_color", rgb(0xffffff));
        set(&mut dot, "stroke_width", ParamValue::Float(5.0));
        pin(&mut dot, 1, [true, true, false, false], [-60.0, 55.0, 0.0, 0.0]);
        v.push(builtin(
            "callout-pointer",
            "Callout – Pointer",
            "Callouts",
            "A boxed label with a round pointer; move the label and the pointer follows.",
            4,
            vec![dot, label],
            vec![
                ctl("label", "Label", 1, "text"),
                ctl("color", "Color", 1, "background_color"),
                ctl("pointer", "Pointer Color", 2, "fill_color"),
                ctl("position", "Position", 1, "position"),
            ],
        ));
    }
    // Callout: a pill-shaped tag around its text, with a status dot.
    {
        let mut tag = shape(1, "Tag", 0, (300.0, 140.0), (300.0, 70.0), 0x0f172a);
        set(&mut tag, "corner_radius", ParamValue::Float(35.0));
        set(&mut tag, "opacity", ParamValue::Float(88.0));
        pin(&mut tag, 2, [true; 4], [-70.0, -18.0, 30.0, 18.0]);
        let mut dot = shape(3, "Dot", 1, (190.0, 140.0), (22.0, 22.0), 0x22c55e);
        pin(&mut dot, 2, [true, false, false, false], [-44.0, 0.0, 0.0, 0.0]);
        let mut label = text(2, "Text", "LIVE", (220.0, 155.0), 40.0, "Bold");
        set(&mut label, "tracking", ParamValue::Float(80.0));
        let mut callout = builtin(
            "callout-tag",
            "Callout – Tag",
            "Callouts",
            "A rounded tag that fits its text, with a status dot.",
            4,
            vec![tag, dot, label],
            vec![
                grouped(with_default(ctl("text", "Text", 2, "text"), json!("LIVE")), "Text"),
                grouped(with_default(ctl("tag_color", "Tag Color", 1, "fill_color"), json!("#0f172a")), "Style"),
                grouped(with_default(ctl("dot_color", "Dot Color", 3, "fill_color"), json!("#22c55e")), "Style"),
                grouped(with_default(ctl("show_dot", "Show Dot", 3, "enabled"), json!(true)), "Style"),
                grouped(with_default(choice("dot_shape", "Dot Shape", 3, "shape", &[(1, "Ellipse"), (0, "Rectangle"), (2, "Polygon")]), json!(1)), "Style"),
            ],
        );
        callout.presets = vec![
            preset("live", "Live", &[("tag_color", json!("#0f172a")), ("dot_color", json!("#22c55e"))]),
            preset("alert", "Alert", &[("tag_color", json!("#7f1d1d")), ("dot_color", json!("#ef4444"))]),
            preset("info", "Info", &[("tag_color", json!("#1e3a8a")), ("dot_color", json!("#38bdf8"))]),
        ];
        v.push(callout);
    }
    // Ticker: a crawl from right to left.
    {
        let mut line = text(
            1,
            "Ticker",
            "Breaking: the river festival moves to Saturday  •  Roads close at 6 pm  •  Shuttle buses run every 15 minutes",
            (40.0, 1010.0),
            44.0,
            "Medium",
        );
        set(&mut line, "background", ParamValue::Bool(true));
        set(&mut line, "background_color", rgb(0x111827));
        set(&mut line, "background_opacity", ParamValue::Float(85.0));
        set(&mut line, "background_size", ParamValue::Float(14.0));
        let mut t = builtin(
            "ticker-crawl",
            "Ticker – Crawl",
            "Lower Thirds",
            "A news-style line that crawls in from the right and leaves at the left.",
            15,
            vec![line],
            vec![ctl("text", "Text", 1, "text"), ctl("text_color", "Text Color", 1, "fill_color"), ctl("bar_color", "Bar Color", 1, "background_color")],
        );
        t.graphic.roll = Roll { mode: RollMode::CrawlLeft, start_off_screen: true, end_off_screen: true, ..Default::default() };
        v.push(t);
    }
    // Animated lower third: panel and text slide in, the accent bar follows, the role trails.
    {
        let mut panel = shape(1, "Panel", 0, (460.0, 900.0), (620.0, 150.0), 0x111827);
        set(&mut panel, "corner_radius", ParamValue::Float(8.0));
        key_animation(&mut panel, "opacity", &[(0.20, ParamValue::Float(0.0)), (0.65, ParamValue::Float(92.0))], true);
        key_animation(&mut panel, "position", &[(0.20, ParamValue::Vec2(Vec2::new(340.0, 900.0))), (0.65, ParamValue::Vec2(Vec2::new(460.0, 900.0)))], true);
        let mut bar = shape(2, "Accent", 0, (190.0, 900.0), (12.0, 150.0), 0xf59e0b);
        key_animation(&mut bar, "opacity", &[(0.10, ParamValue::Float(0.0)), (0.35, ParamValue::Float(100.0))], true);
        key_animation(&mut bar, "position", &[(0.10, ParamValue::Vec2(Vec2::new(160.0, 900.0))), (0.45, ParamValue::Vec2(Vec2::new(190.0, 900.0)))], true);
        let mut name = text(3, "Name", "Jordan Blake", (224.0, 895.0), 62.0, "SemiBold");
        set(&mut name, "fill_color", rgb(0xffffff));
        key_animation(&mut name, "opacity", &[(0.30, ParamValue::Float(0.0)), (0.72, ParamValue::Float(100.0))], true);
        key_animation(&mut name, "position", &[(0.30, ParamValue::Vec2(Vec2::new(180.0, 895.0))), (0.75, ParamValue::Vec2(Vec2::new(224.0, 895.0)))], true);
        let mut role = text(4, "Role", "Executive Producer", (226.0, 950.0), 34.0, "Regular");
        set(&mut role, "fill_color", rgb(0xcbd5e1));
        key_animation(&mut role, "opacity", &[(0.48, ParamValue::Float(0.0)), (0.90, ParamValue::Float(100.0))], true);
        key_animation(&mut role, "position", &[(0.48, ParamValue::Vec2(Vec2::new(196.0, 950.0))), (0.92, ParamValue::Vec2(Vec2::new(226.0, 950.0)))], true);
        let mut lower_third = builtin(
            "lower-third-reveal",
            "Lower Third – Reveal",
            "Lower Thirds",
            "A lower third that slides in with a drawing accent bar and a delayed role line.",
            5,
            vec![panel, bar, name, role],
            vec![
                grouped(with_default(ctl("name", "Name", 3, "text"), json!("Jordan Blake")), "Text"),
                grouped(with_default(ctl("role", "Role", 4, "text"), json!("Executive Producer")), "Text"),
                grouped(with_default(ctl("show_role", "Show Role", 4, "enabled"), json!(true)), "Text"),
                grouped(with_default(ctl("font", "Font", 3, "font"), json!({"family": "Inter", "style": "SemiBold"})), "Text"),
                grouped(with_default(ctl("slab_color", "Slab Color", 1, "fill_color"), json!("#111827")), "Colors"),
                grouped(with_default(ctl("accent_color", "Accent Color", 2, "fill_color"), json!("#f59e0b")), "Colors"),
                grouped(with_default(ctl("name_color", "Name Color", 3, "fill_color"), json!("#ffffff")), "Colors"),
                grouped(with_default(ctl("role_color", "Role Color", 4, "fill_color"), json!("#cbd5e1")), "Colors"),
            ],
        );
        lower_third.presets = vec![
            preset(
                "midnight",
                "Midnight",
                &[("slab_color", json!("#111827")), ("accent_color", json!("#38bdf8")), ("name_color", json!("#f8fafc")), ("role_color", json!("#cbd5e1"))],
            ),
            preset(
                "ocean",
                "Ocean",
                &[("slab_color", json!("#075985")), ("accent_color", json!("#fde68a")), ("name_color", json!("#ffffff")), ("role_color", json!("#e0f2fe"))],
            ),
            preset(
                "forest",
                "Forest",
                &[("slab_color", json!("#14532d")), ("accent_color", json!("#a7f3d0")), ("name_color", json!("#f0fdf4")), ("role_color", json!("#dcfce7"))],
            ),
        ];
        v.push(lower_third);
    }
    // Animated title: the title rises and scales in, the accent rule draws, the subtitle follows.
    {
        let mut title = text(1, "Title", "THE LONG WAY HOME", (960.0, 520.0), 112.0, "Bold");
        set(&mut title, "align", ParamValue::Choice(1));
        set(&mut title, "tracking", ParamValue::Float(60.0));
        key_animation(&mut title, "opacity", &[(0.05, ParamValue::Float(0.0)), (0.70, ParamValue::Float(100.0))], true);
        key_animation(&mut title, "scale", &[(0.05, ParamValue::Float(88.0)), (0.80, ParamValue::Float(100.0))], true);
        key_animation(&mut title, "position", &[(0.05, ParamValue::Vec2(Vec2::new(960.0, 544.0))), (0.80, ParamValue::Vec2(Vec2::new(960.0, 520.0)))], true);
        let mut rule = shape(2, "Rule", 0, (960.0, 556.0), (220.0, 4.0), 0xf59e0b);
        set(&mut rule, "uniform_scale", ParamValue::Bool(false));
        key_animation(&mut rule, "opacity", &[(0.30, ParamValue::Float(0.0)), (0.52, ParamValue::Float(90.0))], true);
        key_animation(&mut rule, "scale_width", &[(0.30, ParamValue::Float(0.0)), (0.85, ParamValue::Float(100.0))], true);
        let mut sub = text(3, "Subtitle", "a story in three parts", (960.0, 628.0), 44.0, "Italic");
        set(&mut sub, "align", ParamValue::Choice(1));
        set(&mut sub, "fill_color", rgb(0xe5e7eb));
        key_animation(&mut sub, "opacity", &[(0.55, ParamValue::Float(0.0)), (0.95, ParamValue::Float(100.0))], true);
        key_animation(&mut sub, "position", &[(0.55, ParamValue::Vec2(Vec2::new(960.0, 644.0))), (0.95, ParamValue::Vec2(Vec2::new(960.0, 628.0)))], true);
        v.push(builtin(
            "title-reveal",
            "Title – Reveal",
            "Titles",
            "A centred title that rises and scales in while the accent rule draws and the subtitle follows.",
            5,
            vec![title, rule, sub],
            vec![
                grouped(with_default(ctl("title", "Title", 1, "text"), json!("THE LONG WAY HOME")), "Text"),
                grouped(with_default(ctl("subtitle", "Subtitle", 3, "text"), json!("a story in three parts")), "Text"),
                grouped(with_default(ctl("font", "Font", 1, "font"), json!({"family": "Inter", "style": "Bold"})), "Text"),
                grouped(with_default(slider("title_size", "Title Size", 1, "size", 40.0, 240.0), json!(112)), "Text"),
                grouped(with_default(ctl("title_color", "Title Color", 1, "fill_color"), json!("#ffffff")), "Colors"),
                grouped(with_default(ctl("subtitle_color", "Subtitle Color", 3, "fill_color"), json!("#e5e7eb")), "Colors"),
                grouped(with_default(ctl("accent", "Accent Color", 2, "fill_color"), json!("#f59e0b")), "Colors"),
            ],
        ));
    }
    // Animated callout: the pointer pops, then the label follows with a soft overshoot.
    {
        let mut dot = shape(1, "Pointer", 1, (1200.0, 470.0), (34.0, 34.0), 0xdc2626);
        set(&mut dot, "stroke", ParamValue::Bool(true));
        set(&mut dot, "stroke_color", rgb(0xffffff));
        set(&mut dot, "stroke_width", ParamValue::Float(5.0));
        key_animation(&mut dot, "opacity", &[(0.10, ParamValue::Float(0.0)), (0.32, ParamValue::Float(100.0))], true);
        key_animation(&mut dot, "scale", &[(0.10, ParamValue::Float(40.0)), (0.40, ParamValue::Float(112.0)), (0.52, ParamValue::Float(100.0))], true);
        let mut label = text(2, "Label", "Look here", (1260.0, 380.0), 48.0, "SemiBold");
        set(&mut label, "fill_color", rgb(0xffffff));
        set(&mut label, "background", ParamValue::Bool(true));
        set(&mut label, "background_color", rgb(0xdc2626));
        set(&mut label, "background_opacity", ParamValue::Float(100.0));
        set(&mut label, "background_size", ParamValue::Float(18.0));
        set(&mut label, "background_radius", ParamValue::Float(6.0));
        key_animation(&mut label, "opacity", &[(0.25, ParamValue::Float(0.0)), (0.62, ParamValue::Float(100.0))], true);
        key_animation(&mut label, "scale", &[(0.25, ParamValue::Float(82.0)), (0.54, ParamValue::Float(105.0)), (0.64, ParamValue::Float(100.0))], true);
        let mut callout = builtin(
            "callout-pop",
            "Callout – Pop",
            "Callouts",
            "A callout label and pointer that pop in one after the other.",
            4,
            vec![dot, label],
            vec![
                grouped(with_default(ctl("label", "Label", 2, "text"), json!("Look here")), "Text"),
                grouped(with_default(slider("label_size", "Label Size", 2, "size", 24.0, 96.0), json!(48)), "Text"),
                grouped(with_default(ctl("tag_color", "Tag Color", 2, "background_color"), json!("#dc2626")), "Style"),
                grouped(with_default(ctl("pointer_color", "Pointer Color", 1, "fill_color"), json!("#dc2626")), "Style"),
                grouped(with_default(ctl("position", "Position", 2, "position"), json!([1260, 380])), "Layout"),
            ],
        );
        callout.presets = vec![
            preset("live", "Live", &[("tag_color", json!("#0f172a")), ("pointer_color", json!("#0f172a"))]),
            preset("alert", "Alert", &[("tag_color", json!("#7f1d1d")), ("pointer_color", json!("#7f1d1d"))]),
            preset("info", "Info", &[("tag_color", json!("#1e3a8a")), ("pointer_color", json!("#1e3a8a"))]),
        ];
        v.push(callout);
    }
    // Animated counter: a caption, a drawing accent rule and a percentage that counts to 100%.
    {
        let mut caption = text(1, "Caption", "FUNDED", (960.0, 430.0), 40.0, "Bold");
        set(&mut caption, "align", ParamValue::Choice(1));
        set(&mut caption, "tracking", ParamValue::Float(160.0));
        set(&mut caption, "fill_color", rgb(0x93c5fd));
        let mut rule = shape(2, "Rule", 0, (960.0, 468.0), (180.0, 5.0), 0xf59e0b);
        set(&mut rule, "uniform_scale", ParamValue::Bool(false));
        key_animation(&mut rule, "opacity", &[(0.0, ParamValue::Float(0.0)), (0.5, ParamValue::Float(90.0))], true);
        key_animation(&mut rule, "scale_width", &[(0.0, ParamValue::Float(0.0)), (0.8, ParamValue::Float(100.0))], true);
        let mut counter = text(3, "Counter", "0%", (960.0, 620.0), 190.0, "Bold");
        set(&mut counter, "align", ParamValue::Choice(1));
        set(&mut counter, "fill_color", rgb(0xffffff));
        let steps = 60i64;
        let count_span = Tick(2 * TICKS_PER_SECOND);
        let keys: Vec<Keyframe> = (0..=steps)
            .map(|step| {
                let time = Tick((count_span.0 as i128 * step as i128 / steps as i128) as i64);
                let mut key = Keyframe::new(time, ParamValue::Text(format!("{}%", 100 * step / steps)));
                key.interp = Interpolation::Hold;
                key
            })
            .collect();
        if let Some(param) = counter.params.get_mut("text") {
            param.value = ParamValue::Text("100%".into());
            param.keyframes = keys;
        }
        let mut t = builtin(
            "counter-count-up",
            "Counter – Count Up",
            "Counters",
            "A caption and a percentage that counts from 0% to 100% over two seconds.",
            5,
            vec![caption, rule, counter],
            vec![
                grouped(with_default(ctl("caption", "Caption", 1, "text"), json!("FUNDED")), "Text"),
                grouped(with_default(ctl("font", "Font", 3, "font"), json!({"family": "Inter", "style": "Bold"})), "Text"),
                grouped(with_default(slider("caption_size", "Caption Size", 1, "size", 20.0, 80.0), json!(40)), "Text"),
                grouped(with_default(slider("counter_size", "Counter Size", 3, "size", 80.0, 320.0), json!(190)), "Text"),
                grouped(with_default(ctl("caption_color", "Caption Color", 1, "fill_color"), json!("#93c5fd")), "Colors"),
                grouped(with_default(ctl("counter_color", "Counter Color", 3, "fill_color"), json!("#ffffff")), "Colors"),
                grouped(with_default(ctl("accent_color", "Accent Color", 2, "fill_color"), json!("#f59e0b")), "Colors"),
                grouped(with_default(ctl("position", "Position", 3, "position"), json!([960, 620])), "Layout"),
            ],
        );
        t.presets = vec![
            preset("midnight", "Midnight", &[("caption_color", json!("#93c5fd")), ("counter_color", json!("#ffffff")), ("accent_color", json!("#f59e0b"))]),
            preset("ocean", "Ocean", &[("caption_color", json!("#bae6fd")), ("counter_color", json!("#f0f9ff")), ("accent_color", json!("#38bdf8"))]),
            preset("forest", "Forest", &[("caption_color", json!("#bbf7d0")), ("counter_color", json!("#f0fdf4")), ("accent_color", json!("#34d399"))]),
        ];
        v.push(t);
    }
    // Neon title: a glowing title with a pulsating halo and a delayed subtitle.
    {
        let mut title = text(1, "Title", "NEON NIGHTS", (960.0, 540.0), 140.0, "Bold");
        set(&mut title, "align", ParamValue::Choice(1));
        set(&mut title, "tracking", ParamValue::Float(40.0));
        set(&mut title, "fill_color", rgb(0xf0abfc));
        set(&mut title, "stroke", ParamValue::Bool(true));
        set(&mut title, "stroke_color", rgb(0xfdf4ff));
        set(&mut title, "stroke_width", ParamValue::Float(4.0));
        set(&mut title, "shadow", ParamValue::Bool(true));
        set(&mut title, "shadow_color", rgb(0xd946ef));
        set(&mut title, "shadow_angle", ParamValue::Float(0.0));
        set(&mut title, "shadow_distance", ParamValue::Float(0.0));
        set(&mut title, "shadow_size", ParamValue::Float(4.0));
        set(&mut title, "shadow_blur", ParamValue::Float(34.0));
        set(&mut title, "shadow_opacity", ParamValue::Float(70.0));
        key_animation(&mut title, "opacity", &[(0.05, ParamValue::Float(0.0)), (0.55, ParamValue::Float(100.0))], true);
        key_animation(&mut title, "scale", &[(0.05, ParamValue::Float(94.0)), (0.60, ParamValue::Float(100.0))], true);
        key_animation(&mut title, "position", &[(0.05, ParamValue::Vec2(Vec2::new(960.0, 560.0))), (0.60, ParamValue::Vec2(Vec2::new(960.0, 540.0)))], true);
        let pulse = [0.0, 0.6, 1.2, 1.8, 2.4, 3.0, 3.6, 4.2, 4.8, 5.0];
        let blur_keys: Vec<(f64, ParamValue)> = pulse
            .iter()
            .enumerate()
            .map(|(i, &t)| {
                (
                    t,
                    ParamValue::Float(if i % 2 == 0 {
                        34.0
                    } else if i % 4 == 1 {
                        66.0
                    } else {
                        60.0
                    }),
                )
            })
            .collect();
        let opacity_keys: Vec<(f64, ParamValue)> =
            pulse.iter().enumerate().map(|(i, &t)| (t, ParamValue::Float(if i % 2 == 0 { 70.0 } else { 100.0 }))).collect();
        key_animation(&mut title, "shadow_blur", &blur_keys, false);
        key_animation(&mut title, "shadow_opacity", &opacity_keys, false);
        let mut sub = text(2, "Subtitle", "OPENING NIGHT", (960.0, 650.0), 40.0, "Bold");
        set(&mut sub, "align", ParamValue::Choice(1));
        set(&mut sub, "tracking", ParamValue::Float(300.0));
        set(&mut sub, "fill_color", rgb(0xf5d0fe));
        set(&mut sub, "shadow", ParamValue::Bool(true));
        set(&mut sub, "shadow_color", rgb(0xc084fc));
        set(&mut sub, "shadow_angle", ParamValue::Float(0.0));
        set(&mut sub, "shadow_distance", ParamValue::Float(0.0));
        set(&mut sub, "shadow_size", ParamValue::Float(0.0));
        set(&mut sub, "shadow_blur", ParamValue::Float(20.0));
        set(&mut sub, "shadow_opacity", ParamValue::Float(60.0));
        key_animation(&mut sub, "opacity", &[(0.35, ParamValue::Float(0.0)), (0.90, ParamValue::Float(100.0))], true);
        key_animation(&mut sub, "position", &[(0.35, ParamValue::Vec2(Vec2::new(960.0, 662.0))), (0.90, ParamValue::Vec2(Vec2::new(960.0, 650.0)))], true);
        let mut neon = builtin(
            "title-neon",
            "Title – Neon",
            "Titles",
            "A neon title with a pulsating halo and a delayed subtitle.",
            5,
            vec![title, sub],
            vec![
                grouped(with_default(ctl("title", "Title", 1, "text"), json!("NEON NIGHTS")), "Text"),
                grouped(with_default(ctl("subtitle", "Subtitle", 2, "text"), json!("OPENING NIGHT")), "Text"),
                grouped(with_default(ctl("font", "Font", 1, "font"), json!({"family": "Inter", "style": "Bold"})), "Text"),
                grouped(with_default(slider("title_size", "Title Size", 1, "size", 60.0, 240.0), json!(140)), "Text"),
                grouped(with_default(ctl("title_color", "Title Color", 1, "fill_color"), json!("#f0abfc")), "Colors"),
                grouped(with_default(ctl("glow_color", "Glow Color", 1, "shadow_color"), json!("#d946ef")), "Colors"),
                grouped(with_default(ctl("subtitle_color", "Subtitle Color", 2, "fill_color"), json!("#f5d0fe")), "Colors"),
                grouped(with_default(ctl("subtitle_glow_color", "Subtitle Glow Color", 2, "shadow_color"), json!("#c084fc")), "Colors"),
            ],
        );
        neon.presets = vec![
            preset(
                "magenta",
                "Magenta",
                &[
                    ("title_color", json!("#f0abfc")),
                    ("glow_color", json!("#d946ef")),
                    ("subtitle_color", json!("#f5d0fe")),
                    ("subtitle_glow_color", json!("#c084fc")),
                ],
            ),
            preset(
                "cyan",
                "Cyan",
                &[
                    ("title_color", json!("#67e8f9")),
                    ("glow_color", json!("#22d3ee")),
                    ("subtitle_color", json!("#cffafe")),
                    ("subtitle_glow_color", json!("#38bdf8")),
                ],
            ),
            preset(
                "amber",
                "Amber",
                &[
                    ("title_color", json!("#fde68a")),
                    ("glow_color", json!("#f59e0b")),
                    ("subtitle_color", json!("#fef3c7")),
                    ("subtitle_glow_color", json!("#fbbf24")),
                ],
            ),
        ];
        v.push(neon);
    }
    // Title over a blurred backdrop that drifts, breathes and sharpens into focus.
    {
        let mut backdrop = shape(1, "Backdrop", 0, (960.0, 560.0), (1180.0, 380.0), 0x1e293b);
        set(&mut backdrop, "corner_radius", ParamValue::Float(48.0));
        set(&mut backdrop, "opacity", ParamValue::Float(85.0));
        set(&mut backdrop, "blur", ParamValue::Float(24.0));
        key_animation(&mut backdrop, "opacity", &[(0.0, ParamValue::Float(0.0)), (0.7, ParamValue::Float(85.0))], true);
        key_animation(
            &mut backdrop,
            "scale",
            &[
                (0.0, ParamValue::Float(92.0)),
                (0.8, ParamValue::Float(100.0)),
                (2.5, ParamValue::Float(105.0)),
                (4.2, ParamValue::Float(100.0)),
                (5.0, ParamValue::Float(100.0)),
            ],
            true,
        );
        key_animation(
            &mut backdrop,
            "blur",
            &[
                (0.0, ParamValue::Float(40.0)),
                (0.8, ParamValue::Float(24.0)),
                (2.5, ParamValue::Float(48.0)),
                (4.2, ParamValue::Float(26.0)),
                (5.0, ParamValue::Float(32.0)),
            ],
            true,
        );
        key_animation(
            &mut backdrop,
            "position",
            &[
                (0.0, ParamValue::Vec2(Vec2::new(960.0, 580.0))),
                (0.8, ParamValue::Vec2(Vec2::new(960.0, 560.0))),
                (2.5, ParamValue::Vec2(Vec2::new(960.0, 552.0))),
                (4.2, ParamValue::Vec2(Vec2::new(960.0, 562.0))),
                (5.0, ParamValue::Vec2(Vec2::new(960.0, 560.0))),
            ],
            true,
        );
        let mut title = text(2, "Title", "CHAPTER TWO", (960.0, 545.0), 96.0, "Bold");
        set(&mut title, "align", ParamValue::Choice(1));
        set(&mut title, "tracking", ParamValue::Float(80.0));
        set(&mut title, "fill_color", rgb(0xffffff));
        key_animation(&mut title, "opacity", &[(0.25, ParamValue::Float(0.0)), (1.0, ParamValue::Float(100.0))], true);
        key_animation(&mut title, "scale", &[(0.25, ParamValue::Float(92.0)), (1.0, ParamValue::Float(100.0))], true);
        key_animation(&mut title, "blur", &[(0.25, ParamValue::Float(16.0)), (1.0, ParamValue::Float(0.0))], true);
        key_animation(&mut title, "position", &[(0.25, ParamValue::Vec2(Vec2::new(960.0, 565.0))), (1.0, ParamValue::Vec2(Vec2::new(960.0, 545.0)))], true);
        let mut sub = text(3, "Subtitle", "the story continues", (960.0, 635.0), 40.0, "Italic");
        set(&mut sub, "align", ParamValue::Choice(1));
        set(&mut sub, "fill_color", rgb(0xcbd5e1));
        key_animation(&mut sub, "opacity", &[(0.6, ParamValue::Float(0.0)), (1.25, ParamValue::Float(100.0))], true);
        key_animation(&mut sub, "position", &[(0.6, ParamValue::Vec2(Vec2::new(960.0, 648.0))), (1.25, ParamValue::Vec2(Vec2::new(960.0, 635.0)))], true);
        let mut t = builtin(
            "title-blur-backdrop",
            "Title – Blur Backdrop",
            "Titles",
            "A blurred, slowly breathing backdrop behind a title that sharpens into focus.",
            5,
            vec![backdrop, title, sub],
            vec![
                grouped(with_default(ctl("title", "Title", 2, "text"), json!("CHAPTER TWO")), "Text"),
                grouped(with_default(ctl("subtitle", "Subtitle", 3, "text"), json!("the story continues")), "Text"),
                grouped(with_default(ctl("font", "Font", 2, "font"), json!({"family": "Inter", "style": "Bold"})), "Text"),
                grouped(with_default(slider("title_size", "Title Size", 2, "size", 40.0, 200.0), json!(96)), "Text"),
                grouped(with_default(slider("subtitle_size", "Subtitle Size", 3, "size", 20.0, 80.0), json!(40)), "Text"),
                grouped(with_default(ctl("title_color", "Title Color", 2, "fill_color"), json!("#ffffff")), "Colors"),
                grouped(with_default(ctl("subtitle_color", "Subtitle Color", 3, "fill_color"), json!("#cbd5e1")), "Colors"),
                grouped(with_default(ctl("backdrop_color", "Backdrop Color", 1, "fill_color"), json!("#1e293b")), "Colors"),
            ],
        );
        t.presets = vec![
            preset("midnight", "Midnight", &[("backdrop_color", json!("#111827")), ("title_color", json!("#f8fafc")), ("subtitle_color", json!("#cbd5e1"))]),
            preset("ocean", "Ocean", &[("backdrop_color", json!("#0c4a6e")), ("title_color", json!("#f0f9ff")), ("subtitle_color", json!("#e0f2fe"))]),
            preset("forest", "Forest", &[("backdrop_color", json!("#14532d")), ("title_color", json!("#f0fdf4")), ("subtitle_color", json!("#dcfce7"))]),
        ];
        v.push(t);
    }
    // Kinetic title: every letter rises and scales into place in a cascade.
    {
        let mut title = text(1, "Title", "MOTION TITLE", (960.0, 530.0), 130.0, "Bold");
        set(&mut title, "align", ParamValue::Choice(1));
        set(&mut title, "tracking", ParamValue::Float(60.0));
        set(&mut title, "fill_color", rgb(0xffffff));
        set(&mut title, "glyph_anim", ParamValue::Choice(1));
        set(&mut title, "glyph_stagger", ParamValue::Float(45.0));
        key_animation(&mut title, "glyph_progress", &[(0.1, ParamValue::Float(0.0)), (1.5, ParamValue::Float(100.0))], true);
        let mut rule = shape(3, "Rule", 0, (960.0, 570.0), (200.0, 4.0), 0x38bdf8);
        set(&mut rule, "uniform_scale", ParamValue::Bool(false));
        key_animation(&mut rule, "opacity", &[(0.20, ParamValue::Float(0.0)), (0.55, ParamValue::Float(90.0))], true);
        key_animation(&mut rule, "scale_width", &[(0.20, ParamValue::Float(0.0)), (1.10, ParamValue::Float(100.0))], true);
        let mut sub = text(2, "Subtitle", "built letter by letter", (960.0, 630.0), 42.0, "Italic");
        set(&mut sub, "align", ParamValue::Choice(1));
        set(&mut sub, "fill_color", rgb(0xcbd5e1));
        key_animation(&mut sub, "opacity", &[(0.80, ParamValue::Float(0.0)), (1.50, ParamValue::Float(100.0))], true);
        key_animation(&mut sub, "position", &[(0.80, ParamValue::Vec2(Vec2::new(960.0, 642.0))), (1.50, ParamValue::Vec2(Vec2::new(960.0, 630.0)))], true);
        let mut t = builtin(
            "title-cascade",
            "Title – Cascade",
            "Titles",
            "Each letter rises and scales into place in a cascade behind a drawing accent rule.",
            5,
            vec![title, rule, sub],
            vec![
                grouped(with_default(ctl("title", "Title", 1, "text"), json!("MOTION TITLE")), "Text"),
                grouped(with_default(ctl("subtitle", "Subtitle", 2, "text"), json!("built letter by letter")), "Text"),
                grouped(with_default(ctl("font", "Font", 1, "font"), json!({"family": "Inter", "style": "Bold"})), "Text"),
                grouped(with_default(slider("title_size", "Title Size", 1, "size", 60.0, 240.0), json!(130)), "Text"),
                grouped(with_default(ctl("title_color", "Title Color", 1, "fill_color"), json!("#ffffff")), "Colors"),
                grouped(with_default(ctl("subtitle_color", "Subtitle Color", 2, "fill_color"), json!("#cbd5e1")), "Colors"),
                grouped(with_default(ctl("accent_color", "Accent Color", 3, "fill_color"), json!("#38bdf8")), "Colors"),
            ],
        );
        t.presets = vec![
            preset("midnight", "Midnight", &[("title_color", json!("#f8fafc")), ("subtitle_color", json!("#cbd5e1")), ("accent_color", json!("#38bdf8"))]),
            preset("ocean", "Ocean", &[("title_color", json!("#ffffff")), ("subtitle_color", json!("#e0f2fe")), ("accent_color", json!("#fde68a"))]),
            preset("forest", "Forest", &[("title_color", json!("#f0fdf4")), ("subtitle_color", json!("#dcfce7")), ("accent_color", json!("#a7f3d0"))]),
        ];
        v.push(t);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip() {
        for n in 0..20 {
            let data: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(base64_decode(&base64_encode(&data)).unwrap(), data);
        }
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"Ma"), "TWE=");
        assert!(base64_decode("@@@").is_none());
    }

    #[test]
    fn builtins_are_valid_and_round_trip() {
        let all = builtin_templates();
        assert!(all.len() >= 8);
        let mut ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
        for cat in ["Lower Thirds", "Titles", "End Credits", "Callouts", "Counters"] {
            assert!(all.iter().any(|t| t.category == cat), "{cat}");
        }
        for t in all {
            t.validate().unwrap_or_else(|e| panic!("{}: {e}", t.name));
            let back = GraphicsTemplate::from_bytes(t.to_json().as_bytes()).unwrap();
            assert_eq!(back, t);
        }
    }

    #[test]
    fn counter_builtin_counts_to_a_hundred_percent() {
        let t = builtin_templates().into_iter().find(|t| t.id == "builtin:counter-count-up").expect("counter built in");
        let counter = t
            .layers
            .iter()
            .find(|l| matches!(l.params.get("name").map(|p| &p.value), Some(ParamValue::Text(name)) if name == "Counter"))
            .expect("counter layer");
        let text_at = |time: Tick| match counter.params["text"].value_at(time) {
            ParamValue::Text(text) => text,
            other => panic!("text expected, got {other:?}"),
        };
        assert_eq!(text_at(Tick::ZERO), "0%");
        assert_eq!(text_at(Tick(TICKS_PER_SECOND / 2)), "25%");
        assert_eq!(text_at(Tick(TICKS_PER_SECOND)), "50%");
        assert_eq!(text_at(Tick(2 * TICKS_PER_SECOND)), "100%");
        assert_eq!(text_at(Tick(4 * TICKS_PER_SECOND)), "100%");
        assert!(counter.params["text"].keyframes.iter().all(|key| key.interp == Interpolation::Hold));
    }

    #[test]
    fn neon_and_blur_backdrop_builtins_animate_glow_and_blur() {
        let all = builtin_templates();
        let neon = all.iter().find(|t| t.id == "builtin:title-neon").expect("neon title");
        let title = neon.layers.iter().find(|l| matches!(l.params.get("name").map(|p| &p.value), Some(ParamValue::Text(name)) if name == "Title")).unwrap();
        assert_eq!(title.params["shadow"].value, ParamValue::Bool(true));
        assert_eq!(title.params["stroke"].value, ParamValue::Bool(true));
        assert!(title.params["shadow_blur"].is_animated());
        assert!(title.params["shadow_opacity"].is_animated());
        let backdrop = all.iter().find(|t| t.id == "builtin:title-blur-backdrop").expect("blur backdrop title");
        let bg = backdrop.layers.iter().find(|l| matches!(l.params.get("name").map(|p| &p.value), Some(ParamValue::Text(name)) if name == "Backdrop")).unwrap();
        assert!(bg.params["blur"].is_animated());
        assert!(matches!(bg.params["blur"].value_at(Tick(TICKS_PER_SECOND)), ParamValue::Float(v) if v > 20.0));
        assert!(bg.params["scale"].is_animated());
    }

    #[test]
    fn cascade_builtin_animates_glyph_progress() {
        let t = builtin_templates().into_iter().find(|t| t.id == "builtin:title-cascade").expect("cascade title");
        let title = t.layers.iter().find(|l| matches!(l.params.get("name").map(|p| &p.value), Some(ParamValue::Text(name)) if name == "Title")).unwrap();
        assert_eq!(title.params["glyph_anim"].value, ParamValue::Choice(1));
        assert_eq!(title.params["glyph_stagger"].value, ParamValue::Float(45.0));
        assert!(title.params["glyph_progress"].is_animated());
        let mid = graphic::eval_layer(title, Tick(TICKS_PER_SECOND / 2), (1920, 1080)).unwrap().glyph_anim.unwrap();
        assert_eq!(mid.mode, graphic::GlyphAnimMode::Cascade);
        assert!(mid.progress > 0.0 && mid.progress < 1.0);
    }

    #[test]
    fn animated_builtins_carry_entrance_keyframes() {
        let all = builtin_templates();
        for id in [
            "builtin:lower-third-reveal",
            "builtin:title-reveal",
            "builtin:callout-pop",
            "builtin:counter-count-up",
            "builtin:title-neon",
            "builtin:title-blur-backdrop",
            "builtin:title-cascade",
        ] {
            let t = all.iter().find(|t| t.id == id).unwrap_or_else(|| panic!("{id} is built in"));
            assert!(t.layers.iter().any(|layer| layer.params.values().any(|param| param.is_animated())), "{id} animates at least one layer");
            assert!(
                t.layers.iter().flat_map(|layer| layer.params.values()).flat_map(|param| &param.keyframes).all(|key| key.time <= Tick(5 * TICKS_PER_SECOND))
            );
        }
    }

    #[test]
    fn refuses_foreign_and_newer_files() {
        assert_eq!(GraphicsTemplate::from_bytes(b"PK\x03\x04rest"), Err(TemplateError::ForeignPackage));
        assert!(matches!(GraphicsTemplate::from_bytes(b"{\"format\":\"x\"}"), Err(TemplateError::NotTemplate(_))));
        let mut t = builtin_templates().remove(0);
        t.version = 99;
        assert_eq!(GraphicsTemplate::from_bytes(t.to_json().as_bytes()), Err(TemplateError::TooNew(99)));
        let mut t = builtin_templates().remove(0);
        t.controls[0].layer = 999;
        assert!(matches!(t.validate(), Err(TemplateError::Invalid(_))));
    }

    #[test]
    fn v1_files_are_read_and_upgraded() {
        let mut t = builtin_templates().into_iter().find(|t| t.id == "builtin:title-basic").unwrap();
        for c in &mut t.controls {
            c.group = None;
            c.options.clear();
            c.default = None;
        }
        t.presets.clear();
        t.version = 1;
        let mut file: Value = serde_json::from_str(&t.to_json()).unwrap();
        for c in file["controls"].as_array_mut().unwrap() {
            let c = c.as_object_mut().unwrap();
            c.remove("group");
            c.remove("options");
            c.remove("default");
        }
        file.as_object_mut().unwrap().remove("presets");
        assert!(file["controls"].as_array().unwrap().iter().all(|c| c.get("group").is_none() && c.get("default").is_none()));
        let back = GraphicsTemplate::from_bytes(serde_json::to_string(&file).unwrap().as_bytes()).unwrap();
        assert_eq!(back.version, TEMPLATE_VERSION);
        assert!(back.controls.iter().all(|c| c.group.is_none() && c.options.is_empty() && c.default.is_none()));
        assert!(back.presets.is_empty());
    }

    #[test]
    fn choices_presets_groups_and_defaults_validate() {
        let all = builtin_templates();
        let slab = all.iter().find(|t| t.id == "builtin:lower-third-slab").unwrap();
        assert!(slab.controls.iter().any(|c| c.kind == ControlKind::Choice && !c.options.is_empty()));
        assert!(slab.controls.iter().any(|c| c.group.as_deref() == Some("Colors")));
        assert!(slab.controls.iter().any(|c| c.default.is_some()));
        assert!(!slab.presets.is_empty());

        let bad_case = |edit: &dyn Fn(&mut GraphicsTemplate)| {
            let mut t = slab.clone();
            edit(&mut t);
            assert!(matches!(t.validate(), Err(TemplateError::Invalid(_))), "expected an invalid template");
        };
        // a choice option pointing past the layer parameter's choices
        bad_case(&|t| {
            let c = t.controls.iter_mut().find(|c| c.id == "name_align").unwrap();
            c.options[0].value = 99;
        });
        // duplicate option values, empty options, invalid defaults
        bad_case(&|t| {
            let c = t.controls.iter_mut().find(|c| c.id == "name_align").unwrap();
            c.options[1].value = c.options[0].value;
        });
        bad_case(&|t| {
            let c = t.controls.iter_mut().find(|c| c.id == "name_align").unwrap();
            c.options.clear();
        });
        bad_case(&|t| {
            let c = t.controls.iter_mut().find(|c| c.id == "name_align").unwrap();
            c.default = Some(json!(42));
        });
        bad_case(&|t| {
            let c = t.controls.iter_mut().find(|c| c.id == "slab_color").unwrap();
            c.default = Some(json!("not a colour"));
        });
        bad_case(&|t| {
            let c = t.controls.iter_mut().find(|c| c.id == "role").unwrap();
            c.default = Some(json!(5));
        });
        // empty group name, options on a non-choice control, bad ranges
        bad_case(&|t| t.controls[0].group = Some("  ".into()));
        bad_case(&|t| t.controls[0].options = vec![ControlOption { value: 0, label: "x".into() }]);
        let mut ranged = all.iter().find(|t| t.id == "builtin:title-basic").unwrap().clone();
        ranged.controls.iter_mut().find(|c| c.id == "title_size").unwrap().min = Some(300.0);
        assert!(matches!(ranged.validate(), Err(TemplateError::Invalid(_))));
        let mut non_finite = all.iter().find(|t| t.id == "builtin:title-basic").unwrap().clone();
        non_finite.controls.iter_mut().find(|c| c.id == "title_size").unwrap().max = Some(f64::NAN);
        assert!(matches!(non_finite.validate(), Err(TemplateError::Invalid(_))));
        // invalid presets
        bad_case(&|t| {
            t.presets[0].values.insert("missing".into(), json!(1));
        });
        bad_case(&|t| {
            t.presets[0].values.insert("slab_color".into(), json!(5));
        });
        bad_case(&|t| {
            t.presets[0].values.insert("name_align".into(), json!(17));
        });
        bad_case(&|t| t.presets[1].id = t.presets[0].id.clone());
        bad_case(&|t| t.presets[0].values.clear());
        bad_case(&|t| {
            t.presets[0].values.insert("Slab Color".into(), json!("#000000"));
        });
        // a choice preset given by option label is valid
        let mut labels = slab.clone();
        labels.presets[0].values.insert("name_align".into(), json!("center"));
        labels.validate().unwrap();
    }

    #[test]
    fn choice_values_resolve_numbers_and_labels() {
        let all = builtin_templates();
        let slab = all.iter().find(|t| t.id == "builtin:lower-third-slab").unwrap();
        let c = slab.controls.iter().find(|c| c.id == "name_align").unwrap();
        assert_eq!(c.choice_value(&json!(1)), Some(1));
        assert_eq!(c.choice_value(&json!("Center")), Some(1));
        assert_eq!(c.choice_value(&json!("right")), Some(2));
        assert_eq!(c.choice_value(&json!("1")), Some(1));
        assert_eq!(c.choice_value(&json!(7)), None);
        assert_eq!(c.choice_value(&json!("nowhere")), None);
        assert_eq!(c.choice_value(&json!(true)), None);
    }

    #[test]
    fn template_slugs_preserve_non_ascii_names() {
        assert_eq!(slug("片头"), "片头");
        assert_eq!(slug("片尾"), "片尾");
        assert_eq!(slug("Écran Été"), "écran-été");
        assert_eq!(slug("My Lower Third!"), "my-lower-third");
        assert_eq!(slug(" ../片头\\片尾! "), "片头-片尾");
        assert_eq!(slug("---"), "template");
    }

    #[test]
    fn instantiates_on_other_frame_sizes() {
        let t = builtin_templates().into_iter().find(|t| t.id == "builtin:title-centered").unwrap();
        let (same, meta) = t.instantiate((1920, 1080));
        assert_eq!(same, t.layers);
        assert_eq!(meta.template.as_ref().unwrap().id, t.id);
        assert_eq!(meta.template.as_ref().unwrap().presets, t.presets);
        assert_eq!(meta.template.as_ref().unwrap().preset, None);
        let (half, _) = t.instantiate((960, 540));
        assert_eq!(half[0].params["position"].value, ParamValue::Vec2(Vec2::new(480.0, 260.0)));
        assert_eq!(half[0].params["scale"].value, ParamValue::Float(50.0));
        // a vertical frame: fit to width, centred vertically
        let (tall, _) = t.instantiate((1080, 1920));
        let ParamValue::Vec2(p) = tall[0].params["position"].value else { panic!() };
        assert!((p.x - 540.0).abs() < 1e-9 && (p.y - (520.0 * 0.5625 + (1920.0 - 1080.0 * 0.5625) / 2.0)).abs() < 1e-9);
        assert_eq!(slug("My Lower Third!"), "my-lower-third");
        assert_eq!(ControlKind::for_param("background_opacity"), ControlKind::Slider);
        assert_eq!(ControlKind::for_param("shadow"), ControlKind::Checkbox);
    }

    #[test]
    fn instantiates_nonuniform_layers_with_both_axes_fitted() {
        let position = Vec2::new(1920.0, 1080.0);
        let mut t = GraphicsTemplate {
            canvas: [3840, 2160],
            layers: vec![new_text_layer("Lower third", position, 100.0), new_shape_layer(0, position, Vec2::new(400.0, 100.0), Vec::new())],
            ..Default::default()
        };
        for uniform in [false, true] {
            for layer in &mut t.layers {
                set(layer, "uniform_scale", ParamValue::Bool(uniform));
                set(layer, "scale", ParamValue::Float(50.0));
                set(layer, "scale_width", ParamValue::Float(150.0));
            }
            let original = t.clone();
            for (canvas, fit) in [((3840, 2160), 1.0), ((1920, 1080), 0.5), ((1080, 1920), 0.28125), ((7680, 4320), 2.0)] {
                let (layers, _) = t.instantiate(canvas);
                for layer in &layers {
                    let spec = graphic::eval_layer(layer, Tick::ZERO, canvas).unwrap();
                    let width = if uniform { 0.5 } else { 1.5 };
                    assert_eq!(spec.transform.scale, Vec2::new(width * fit, 0.5 * fit));
                    assert_eq!(spec.transform.position, Vec2::new(canvas.0 as f64 / 2.0, canvas.1 as f64 / 2.0));
                    // Keep the independent width fitted even while Uniform Scale hides it.
                    assert_eq!(layer.params["scale_width"].value, ParamValue::Float(150.0 * fit));
                }
            }
            assert_eq!(t, original);
        }
    }

    #[test]
    fn instantiates_imported_layers_with_omitted_scale_defaults() {
        for omitted in [&["scale"][..], &["scale_width"][..], &["scale", "scale_width"][..]] {
            for uniform in [false, true] {
                let position = Vec2::new(1920.0, 1080.0);
                let mut t = GraphicsTemplate {
                    name: "Imported defaults".into(),
                    canvas: [3840, 2160],
                    layers: vec![new_text_layer("Reveal", position, 100.0), new_shape_layer(0, position, Vec2::new(400.0, 100.0), Vec::new())],
                    ..Default::default()
                };
                ensure_uids(&mut t.layers);
                for layer in &mut t.layers {
                    set(layer, "uniform_scale", ParamValue::Bool(uniform));
                    for (key, start, end) in [("scale", 50.0, 100.0), ("scale_width", 150.0, 200.0)] {
                        if omitted.contains(&key) {
                            layer.params.remove(key);
                        } else {
                            let mut param = Param::new(ParamValue::Float(start));
                            param.put_keyframe(Tick::ZERO, ParamValue::Float(start));
                            param.put_keyframe(Tick(TICKS_PER_SECOND), ParamValue::Float(end));
                            layer.params.insert(key.into(), param);
                        }
                    }
                }
                let imported = GraphicsTemplate::from_bytes(t.to_json().as_bytes()).unwrap();
                assert_eq!(imported, t);
                for (canvas, fit) in [((1920, 1080), 0.5), ((1080, 1920), 0.28125), ((7680, 4320), 2.0)] {
                    let (layers, _) = imported.instantiate(canvas);
                    for (placed, original) in layers.iter().zip(&imported.layers) {
                        for key in omitted {
                            assert!(!original.params.contains_key(*key));
                            assert_eq!(placed.params[*key].value, ParamValue::Float(100.0 * fit));
                            assert!(placed.params[*key].keyframes.is_empty());
                        }
                        for time in [Tick::ZERO, Tick(TICKS_PER_SECOND / 2), Tick(TICKS_PER_SECOND)] {
                            let before = graphic::eval_layer(original, time, (3840, 2160)).unwrap();
                            let after = graphic::eval_layer(placed, time, canvas).unwrap();
                            assert_eq!(after.transform.scale, Vec2::new(before.transform.scale.x * fit, before.transform.scale.y * fit));
                        }
                    }
                }
                assert_eq!(imported, t);
            }
        }
    }

    #[test]
    fn instantiates_animated_width_with_timing_and_interpolation_preserved() {
        use crate::keyframe::{Interpolation, Keyframe};

        let mut layer = new_text_layer("Reveal", Vec2::new(1920.0, 1080.0), 100.0);
        set(&mut layer, "uniform_scale", ParamValue::Bool(false));
        let end = Tick(TICKS_PER_SECOND);
        for interp in [Interpolation::Linear, Interpolation::Hold] {
            let mut first = Keyframe::new(Tick::ZERO, ParamValue::Float(0.0));
            first.interp = interp;
            let last = Keyframe::new(end, ParamValue::Float(200.0));
            let width = Param { value: ParamValue::Float(100.0), keyframes: vec![first, last], text_interpolation: Default::default() };
            layer.params.insert("scale_width".into(), width.clone());
            let t = GraphicsTemplate { canvas: [3840, 2160], layers: vec![layer.clone()], ..Default::default() };
            for (canvas, fit) in [((1920, 1080), 0.5), ((1080, 1920), 0.28125), ((7680, 4320), 2.0)] {
                let (layers, _) = t.instantiate(canvas);
                let placed = &layers[0];
                let scaled = &placed.params["scale_width"];
                assert_eq!(scaled.value, ParamValue::Float(100.0 * fit));
                assert_eq!(scaled.keyframes.len(), width.keyframes.len());
                for (key, original) in scaled.keyframes.iter().zip(&width.keyframes) {
                    let mut restored = key.clone();
                    restored.value = original.value.clone();
                    assert_eq!(&restored, original);
                }
                let midpoint = if interp == Interpolation::Hold { 0.0 } else { fit };
                for (time, expected_width) in [(Tick::ZERO, 0.0), (Tick(TICKS_PER_SECOND / 2), midpoint), (end, 2.0 * fit)] {
                    let spec = graphic::eval_layer(placed, time, canvas).unwrap();
                    assert_eq!(spec.transform.scale, Vec2::new(expected_width, fit));
                }
            }
            assert_eq!(t.layers[0].params["scale_width"], width);
        }
    }
}
