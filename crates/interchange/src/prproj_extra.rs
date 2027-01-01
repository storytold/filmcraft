//! The parts of a Premiere Pro project that `craft-prproj`'s shared mapping does not read:
//! Opacity and blend mode, and the common built-in effects whose Premiere match names and
//! parameter ids are known from the repository's `.prfpset` reader.
//!
//! The parser reads the same `PremiereData` XML as `craft-prproj`, bounded by the same size and
//! node limits. Unsupported components are left to `craft-prproj`'s report; supported ones are
//! returned keyed by their timeline item ObjectID so the importer can apply them to the clip
//! `craft-prproj` created. The writer uses the mapping tables here too.

use std::collections::{BTreeMap, HashMap};

use filmcraft_project::{EffectInstance, Interpolation, Keyframe, Param, ParamDef, ParamKind, ParamValue, find_effect};
use filmcraft_time::Tick;
use roxmltree::{Document, Node};

/// A clip's extra controls from the project XML.
#[derive(Clone, Debug, Default)]
pub(crate) struct ClipExtra {
    /// `AE.ADBE Opacity`: its opacity and blend mode.
    pub(crate) opacity: Option<OpacityExtra>,
    /// Supported standard effects, in component-chain order.
    pub(crate) effects: Vec<EffectInstance>,
    /// `AE.ADBE Text` layers, in paint order, with their Source Text styling, character ranges and
    /// transform parameters and keyframes.
    pub(crate) text_layers: Vec<EffectInstance>,
    /// The clip has a native shape layer (its paths are not imported).
    pub(crate) shape: bool,
}

/// Opacity and blend mode from the `AE.ADBE Opacity` component.
#[derive(Clone, Debug)]
pub(crate) struct OpacityExtra {
    pub(crate) enabled: bool,
    pub(crate) opacity: Option<Param>,
    pub(crate) blend: Option<Param>,
}

/// Everything the supplementary parser found, keyed by clip item ObjectID.
#[derive(Clone, Debug, Default)]
pub(crate) struct Extras {
    pub(crate) clips: BTreeMap<String, ClipExtra>,
}

/// A supported effect's Premiere match name and stable parameter ids.
struct Supported {
    id: &'static str,
    match_name: &'static str,
    params: &'static [(&'static str, i32)],
}

const SUPPORTED: &[Supported] = &[
    Supported { id: "opacity", match_name: "AE.ADBE Opacity", params: &[("opacity", 1), ("blend", 2)] },
    Supported {
        id: "transform",
        match_name: "AE.ADBE Geometry2",
        params: &[
            ("anchor", 1),
            ("position", 2),
            ("uniform_scale", 11),
            ("scale_height", 3),
            ("scale_width", 4),
            ("skew", 5),
            ("skew_axis", 6),
            ("rotation", 7),
            ("opacity", 8),
            ("shutter_override", 9),
            ("shutter_angle", 10),
        ],
    },
    Supported { id: "crop", match_name: "AE.ADBE AECrop", params: &[("left", 1), ("top", 2), ("right", 3), ("bottom", 4), ("zoom", 5)] },
    Supported { id: "gaussian_blur", match_name: "AE.ADBE Gaussian Blur 2", params: &[("blurriness", 1), ("dimensions", 2), ("repeat_edge", 3)] },
    Supported { id: "directional_blur", match_name: "AE.ADBE Motion Blur", params: &[("direction", 1), ("length", 2)] },
    Supported { id: "tint", match_name: "AE.ADBE Tint", params: &[("black", 1), ("white", 2), ("amount", 3)] },
    Supported { id: "basic_3d", match_name: "AE.ADBE Basic 3D", params: &[("swivel", 1), ("tilt", 2), ("distance", 3)] },
    Supported {
        id: "drop_shadow",
        match_name: "AE.ADBE Drop Shadow",
        params: &[("color", 1), ("opacity", 2), ("direction", 3), ("distance", 4), ("softness", 5), ("only", 6)],
    },
    Supported { id: "mirror", match_name: "AE.ADBE Mirror", params: &[("center", 1), ("angle", 2)] },
    Supported {
        id: "lens_distortion",
        match_name: "AE.ADBE Lens Distortion",
        params: &[("curvature", 1), ("v_decentering", 2), ("h_decentering", 3), ("fill_alpha", 6), ("fill_color", 7)],
    },
    Supported { id: "wave_warp", match_name: "AE.ADBE Wave Warp", params: &[("height", 2), ("width", 3), ("direction", 4), ("speed", 5)] },
    Supported { id: "mosaic", match_name: "AE.ADBE Mosaic", params: &[("horizontal", 1), ("vertical", 2), ("sharp", 3)] },
    Supported { id: "posterize_time", match_name: "AE.ADBE Posterize Time", params: &[("rate", 1)] },
    Supported { id: "linear_wipe_legacy", match_name: "AE.ADBE Linear Wipe", params: &[("completion", 1), ("angle", 2), ("feather", 3)] },
    Supported { id: "circle", match_name: "AE.ADBE Circle", params: &[("center", 1), ("radius", 2), ("color", 3)] },
    Supported {
        id: "ultra_key",
        match_name: "AE.ADBE Ultra Key",
        params: &[
            ("output", 1),
            ("setting", 2),
            ("key_color", 3),
            ("transparency", 5),
            ("highlight", 6),
            ("shadow", 7),
            ("tolerance", 8),
            ("pedestal", 9),
            ("choke", 12),
            ("soften", 13),
            ("contrast", 14),
            ("mid_point", 15),
            ("desaturate", 18),
            ("range", 19),
            ("spill", 20),
            ("spill_luma", 21),
            ("cc_saturation", 24),
            ("cc_hue", 25),
            ("cc_luminance", 26),
        ],
    },
    Supported { id: "black_white", match_name: "AE.ADBE Black & White", params: &[] },
];

/// The Premiere match name FilmCraft writes for a supported effect id.
pub(crate) fn match_name_for(effect_id: &str) -> Option<&'static str> {
    SUPPORTED.iter().find(|e| e.id == effect_id).map(|e| e.match_name)
}

/// The Premiere parameter id FilmCraft writes for one parameter of a supported effect, when known.
pub(crate) fn param_id_for(effect_id: &str, film_param: &str) -> Option<i32> {
    SUPPORTED.iter().find(|e| e.id == effect_id)?.params.iter().find(|(p, _)| *p == film_param).map(|(_, id)| *id)
}

/// The FilmCraft parameter for a Premiere parameter id of a supported effect.
fn param_for_premiere_id(effect_id: &str, id: i32) -> Option<&'static str> {
    SUPPORTED.iter().find(|e| e.id == effect_id)?.params.iter().find(|(_, pid)| *pid == id).map(|(p, _)| *p)
}

/// Resolve a Premiere component's match name or display name to a supported FilmCraft effect id.
pub(crate) fn resolve_effect(match_name: &str, display: &str) -> Option<&'static str> {
    let lower = match_name.trim().to_ascii_lowercase();
    let explicit = match lower.as_str() {
        "ae.adbe motion" | "adbe motion" => None,
        "ae.adbe opacity" | "adbe opacity" => Some("opacity"),
        "ae.adbe geometry2" | "ae.adbe geometry" => Some("transform"),
        "ae.adbe aecrop" => Some("crop"),
        "ae.adbe fast blur" | "ae.adbe fastblur" | "ae.adbe gaussian blur 2" => Some("gaussian_blur"),
        "ae.adbe motion blur" => Some("directional_blur"),
        "ae.adbe linear wipe" => Some("linear_wipe_legacy"),
        "ae.adbe lightingeffect" => None,
        "ae.adbe black & white" | "ae.adbe black and white" => Some("black_white"),
        _ => None,
    };
    if explicit.is_some() {
        return explicit;
    }
    for candidate in [match_name, display] {
        let key = normalize_name(candidate);
        if key.is_empty() {
            continue;
        }
        for e in SUPPORTED {
            if e.id == "opacity" {
                continue;
            }
            let def = find_effect(e.id)?;
            if key == normalize_name(e.match_name)
                || key == normalize_name(def.name)
                || key == normalize_name(def.id)
                || key == normalize_name(&def.name.replace('&', "and"))
            {
                return Some(e.id);
            }
        }
    }
    None
}

fn normalize_name(name: &str) -> String {
    let mut s = name.trim().to_ascii_lowercase();
    for prefix in ["ae.", "pr.", "mz."] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        }
    }
    for vendor in ["adbe", "bcc", "mettle", "skybox", "sapphire", "redgiant", "mz"] {
        if let Some(rest) = out.strip_prefix(vendor) {
            out = rest.to_string();
            break;
        }
    }
    while out.ends_with(|c: char| c.is_ascii_digit()) {
        out.pop();
    }
    out
}

fn compact(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Premiere's opacity blend-mode numbering. Normal is 18; the following modes are taken to follow
/// FilmCraft's list in order (verified for Normal only).
pub(crate) fn premiere_blend_from_film(index: u32) -> u32 {
    18 + index.min(26)
}

/// Inverse of [`premiere_blend_from_film`], accepting 0 as Normal too.
pub(crate) fn film_blend_from_premiere(value: f64) -> u32 {
    if !value.is_finite() || value < 0.0 {
        return 0;
    }
    let n = value as u32;
    if n == 0 || n == 18 {
        0
    } else if (19..=44).contains(&n) {
        n - 18
    } else {
        0
    }
}

/// Parse the supplementary XML controls. Invalid or unreadable input yields no extras; the main
/// reader has already reported the project's own errors.
pub(crate) fn parse_extras(bytes: &[u8]) -> Extras {
    let expanded = expand(bytes).unwrap_or_else(|| bytes.to_vec());
    let Ok(text) = std::str::from_utf8(&expanded) else { return Extras::default() };
    let Ok(doc) = Document::parse_with_options(text, roxmltree::ParsingOptions { nodes_limit: 16_000_000, ..Default::default() }) else {
        return Extras::default();
    };
    let root = doc.root_element();
    if root.tag_name().name() != "PremiereData" {
        return Extras::default();
    }
    let mut ids: HashMap<&str, Node> = HashMap::new();
    let mut uids: HashMap<&str, Node> = HashMap::new();
    for node in root.descendants() {
        if let Some(id) = node.attribute("ObjectID") {
            ids.entry(id).or_insert(node);
        }
        if let Some(id) = node.attribute("ObjectUID") {
            uids.entry(id).or_insert(node);
        }
    }
    let frames = clip_frame_sizes(root, &ids, &uids);
    let mut extras = Extras::default();
    for node in root.descendants() {
        let tag = node.tag_name().name();
        if tag != "VideoClipTrackItem" && tag != "AudioClipTrackItem" {
            continue;
        }
        let Some(id) = node.attribute("ObjectID") else { continue };
        let (w, h) = frames.get(id).copied().unwrap_or((1920.0, 1080.0));
        let extra = parse_clip(node, &ids, w, h);
        if extra.opacity.is_some() || !extra.effects.is_empty() || !extra.text_layers.is_empty() || extra.shape {
            extras.clips.insert(id.to_string(), extra);
        }
    }
    extras
}

/// The FilmCraft extension snapshot embedded as an XML comment in a `.prproj` document.
pub(crate) fn extract_patch(bytes: &[u8]) -> Option<serde_json::Value> {
    let expanded = expand(bytes)?;
    let text = std::str::from_utf8(&expanded).ok()?;
    crate::ext_patch::extract_xml(text).1
}

fn expand(bytes: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return None;
    }
    let mut out = Vec::new();
    flate2::read::MultiGzDecoder::new(bytes).take(craft_prproj::MAX_DOCUMENT_BYTES as u64 + 1).read_to_end(&mut out).ok()?;
    (out.len() <= craft_prproj::MAX_DOCUMENT_BYTES).then_some(out)
}

fn child<'a, 'i>(node: Node<'a, 'i>, tag: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.is_element() && n.tag_name().name() == tag)
}

fn descendant<'a, 'i>(node: Node<'a, 'i>, tag: &str) -> Option<Node<'a, 'i>> {
    node.descendants().find(|n| n.is_element() && n.tag_name().name() == tag)
}

fn text(node: Node<'_, '_>) -> String {
    node.children().filter_map(|c| c.text()).collect::<String>().trim().to_string()
}

fn child_text(node: Node<'_, '_>, tag: &str) -> Option<String> {
    child(node, tag).map(text).filter(|s| !s.is_empty())
}

fn referred<'a, 'i>(node: Node<'a, 'i>, ids: &HashMap<&str, Node<'a, 'i>>, attr: &str) -> Option<Node<'a, 'i>> {
    node.attribute(attr).and_then(|id| ids.get(id).copied())
}

/// Sequence frame size for each clip item, read from its sequence's video track group (or preview
/// size fallback).
fn clip_frame_sizes<'a, 'i>(root: Node<'a, 'i>, ids: &HashMap<&str, Node<'a, 'i>>, uids: &HashMap<&str, Node<'a, 'i>>) -> HashMap<String, (f64, f64)> {
    let mut out = HashMap::new();
    for seq in root.children().filter(|n| n.has_tag_name("Sequence")) {
        let mut size = None;
        let groups: Vec<Node> = seq
            .children()
            .filter(|n| n.has_tag_name("TrackGroups"))
            .flat_map(|g| g.children())
            .filter(|n| n.has_tag_name("TrackGroup"))
            .filter_map(|g| child(g, "Second"))
            .filter_map(|p| referred(p, ids, "ObjectRef"))
            .collect();
        for g in &groups {
            if g.has_tag_name("VideoTrackGroup")
                && let Some(rect) = child_text(*g, "FrameRect")
            {
                let vals: Vec<i64> = rect.split(',').filter_map(|s| s.trim().parse().ok()).collect();
                if let [l, t, r, b] = vals.as_slice()
                    && r > l
                    && b > t
                {
                    size = Some((f64::from((r - l) as u32), f64::from((b - t) as u32)));
                    break;
                }
            }
        }
        if size.is_none() {
            let w = child_text(seq, "MZ.Sequence.PreviewFrameSizeWidth").and_then(|s| s.parse::<u32>().ok()).unwrap_or(1920);
            let h = child_text(seq, "MZ.Sequence.PreviewFrameSizeHeight").and_then(|s| s.parse::<u32>().ok()).unwrap_or(1080);
            size = Some((f64::from(w.max(1)), f64::from(h.max(1))));
        }
        let size = size.unwrap_or((1920.0, 1080.0));
        for g in groups {
            for track_ptr in g.descendants().filter(|n| n.has_tag_name("Track") && (n.attribute("ObjectURef").is_some() || n.attribute("ObjectRef").is_some()))
            {
                let Some(track) = track_ptr.attribute("ObjectURef").and_then(|id| uids.get(id).copied()).or_else(|| referred(track_ptr, ids, "ObjectRef"))
                else {
                    continue;
                };
                for item_ptr in track.descendants().filter(|n| n.has_tag_name("TrackItem") && n.attribute("ObjectRef").is_some()) {
                    if let Some(id) = item_ptr.attribute("ObjectRef") {
                        out.insert(id.to_string(), size);
                    }
                }
            }
        }
    }
    out
}

fn parse_clip(item: Node<'_, '_>, ids: &HashMap<&str, Node<'_, '_>>, width: f64, height: f64) -> ClipExtra {
    let mut extra = ClipExtra::default();
    let Some(chain) = descendant(item, "ComponentOwner").and_then(|o| child(o, "Components")).and_then(|p| referred(p, ids, "ObjectRef")) else {
        return extra;
    };
    let components: Vec<Node> = chain
        .descendants()
        .filter(|n| n.has_tag_name("Component") && n.attribute("ObjectRef").is_some())
        .filter_map(|p| referred(p, ids, "ObjectRef"))
        .collect();
    for component in components {
        let match_name = child_text(component, "MatchName").or_else(|| child_text(component, "FilterMatchName")).unwrap_or_default();
        let display = descendant(component, "DisplayName").map(text).unwrap_or_default();
        let bypass = descendant(component, "Bypass").is_some_and(|n| parse_bool(&text(n)));
        let lower = match_name.trim().to_ascii_lowercase();
        if lower == "ae.adbe text" || lower == "adbe text" {
            if let Some(layer) = parse_text_component(component, ids, width, height, !bypass) {
                extra.text_layers.push(layer);
            }
            continue;
        }
        if lower == "ae.adbe shape" || lower == "adbe shape" {
            extra.shape = true;
            continue;
        }
        let Some(effect_id) = resolve_effect(&match_name, &display) else { continue };
        if effect_id == "opacity" {
            extra.opacity = Some(parse_opacity(component, ids, !bypass));
            continue;
        }
        if let Some(instance) = parse_effect(effect_id, component, ids, width, height, !bypass) {
            extra.effects.push(instance);
        }
    }
    extra
}

fn component_params<'a, 'i>(component: Node<'a, 'i>, ids: &HashMap<&str, Node<'a, 'i>>) -> Vec<RawParam> {
    let Some(params) = descendant(component, "Params") else { return Vec::new() };
    params
        .children()
        .filter(|n| n.has_tag_name("Param"))
        .filter_map(|p| p.attribute("ObjectRef"))
        .filter_map(|id| ids.get(id).copied())
        .filter_map(RawParam::read)
        .collect()
}

struct RawParam {
    id: Option<i32>,
    name: String,
    current: Option<String>,
    start: Option<String>,
    /// `StartKeyframeValue`, the base64 Source Text envelope.
    start_value: Option<String>,
    keyframes: Option<String>,
}

impl RawParam {
    fn read(node: Node<'_, '_>) -> Option<Self> {
        let id = child_text(node, "ParameterID").and_then(|s| s.parse::<i32>().ok());
        Some(Self {
            id,
            name: child_text(node, "Name").unwrap_or_default(),
            current: child_text(node, "CurrentValue"),
            start: child_text(node, "StartKeyframe"),
            start_value: child_text(node, "StartKeyframeValue"),
            keyframes: child_text(node, "Keyframes"),
        })
    }

    fn static_value(&self) -> Option<String> {
        if let Some(start) = &self.start
            && let Some(value) = start.split(',').nth(1).map(str::trim).filter(|s| !s.is_empty())
        {
            return Some(value.to_string());
        }
        self.current.as_ref().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
}

fn parse_opacity(component: Node<'_, '_>, ids: &HashMap<&str, Node<'_, '_>>, enabled: bool) -> OpacityExtra {
    let mut out = OpacityExtra { enabled, opacity: None, blend: None };
    for raw in component_params(component, ids) {
        let target = match raw.id {
            Some(1) => Some("opacity"),
            Some(2) => Some("blend"),
            _ => match compact(&raw.name).as_str() {
                "opacity" => Some("opacity"),
                "blendmode" => Some("blend"),
                _ => None,
            },
        };
        match target {
            Some("opacity") => {
                let value = raw.static_value().and_then(|s| parse_f64(&s)).unwrap_or(100.0).clamp(0.0, 100.0);
                let mut param = Param::new(ParamValue::Float(value));
                for (time, v, interp) in raw_keys(&raw.keyframes) {
                    if let Some(v) = parse_f64(&v) {
                        param.keyframes.push(Keyframe {
                            time,
                            value: ParamValue::Float(v.clamp(0.0, 100.0)),
                            interp,
                            out_influence: 1.0 / 3.0,
                            in_influence: 1.0 / 3.0,
                        });
                    }
                }
                out.opacity = Some(param);
            }
            Some("blend") => {
                let value = raw.static_value().and_then(|s| parse_f64(&s)).unwrap_or(18.0);
                out.blend = Some(Param::new(ParamValue::Choice(film_blend_from_premiere(value))));
            }
            _ => {}
        }
    }
    out
}

/// A text layer's `AE.ADBE Text` component: Source Text (styling and character ranges) and its
/// transform parameters (Position, Scale, Horizontal Scale, Uniform Scale, Rotation, Opacity and
/// Anchor Point), static or keyframed.
fn parse_text_component(component: Node<'_, '_>, ids: &HashMap<&str, Node<'_, '_>>, width: f64, height: f64, enabled: bool) -> Option<EffectInstance> {
    let def = find_effect("graphic_text")?;
    let mut instance = def.instance();
    instance.enabled = enabled;
    if let Some(name) = descendant(component, "InstanceName").map(text).filter(|n| !n.is_empty()) {
        instance.params.insert("name".into(), Param::new(ParamValue::Text(name)));
    }
    let pdef = |id: &str| def.params.iter().find(|p| p.id == id);
    for raw in component_params(component, ids) {
        let target = raw.id.or_else(|| match compact(&raw.name).as_str() {
            "sourcetext" => Some(1),
            "transform" => Some(2),
            "position" => Some(3),
            "scale" => Some(4),
            "horizontalscale" => Some(5),
            "uniformscale" => Some(6),
            "rotation" => Some(7),
            "opacity" => Some(8),
            "anchorpoint" => Some(9),
            _ => None,
        });
        match target {
            Some(1) => {
                if let Some(encoded) = raw.start_value.as_deref()
                    && let Some(document) = crate::prproj_text::decode_document(encoded)
                {
                    crate::prproj_text::apply_source_text(&mut instance, &document);
                }
            }
            Some(3) => {
                if let Some(d) = pdef("position") {
                    instance.params.insert("position".into(), text_point_param(d, &raw, width, height));
                }
            }
            Some(4) => {
                if let Some(d) = pdef("scale") {
                    instance.params.insert("scale".into(), text_scalar_param(d, &raw, 0.0, 100_000.0));
                }
            }
            Some(5) => {
                if let Some(d) = pdef("scale_width") {
                    instance.params.insert("scale_width".into(), text_scalar_param(d, &raw, 0.0, 100_000.0));
                }
            }
            Some(6) => {
                let uniform = raw.static_value().as_deref().map(parse_bool).unwrap_or(true);
                instance.params.insert("uniform_scale".into(), Param::new(ParamValue::Bool(uniform)));
            }
            Some(7) => {
                if let Some(d) = pdef("rotation") {
                    instance.params.insert("rotation".into(), text_scalar_param(d, &raw, -1_000_000.0, 1_000_000.0));
                }
            }
            Some(8) => {
                if let Some(d) = pdef("opacity") {
                    instance.params.insert("opacity".into(), text_scalar_param(d, &raw, 0.0, 100.0));
                }
            }
            Some(9) => {
                if let Some(d) = pdef("anchor") {
                    instance.params.insert("anchor".into(), text_point_param(d, &raw, width, height));
                }
            }
            _ => {}
        }
    }
    Some(instance)
}

fn text_scalar_param(pdef: &ParamDef, raw: &RawParam, min: f64, max: f64) -> Param {
    let base = raw.static_value().as_deref().and_then(parse_f64).unwrap_or_else(|| pdef.default.as_f64().unwrap_or(0.0)).clamp(min, max);
    let mut param = Param::new(ParamValue::Float(base));
    for (time, value, interp) in raw_keys(&raw.keyframes) {
        if let Some(v) = parse_f64(&value) {
            param.keyframes.push(Keyframe { time, value: ParamValue::Float(v.clamp(min, max)), interp, out_influence: 1.0 / 3.0, in_influence: 1.0 / 3.0 });
        }
    }
    param
}

fn text_point_param(pdef: &ParamDef, raw: &RawParam, width: f64, height: f64) -> Param {
    let base = raw
        .static_value()
        .as_deref()
        .and_then(|s| parse_point(s, width, height))
        .or_else(|| pdef.default.as_vec2())
        .unwrap_or_else(|| filmcraft_geom::Vec2::new(width / 2.0, height / 2.0));
    let mut param = Param::new(ParamValue::Vec2(base));
    for (time, value, interp) in raw_keys(&raw.keyframes) {
        if let Some(v) = parse_point(&value, width, height) {
            param.keyframes.push(Keyframe { time, value: ParamValue::Vec2(v), interp, out_influence: 1.0 / 3.0, in_influence: 1.0 / 3.0 });
        }
    }
    param
}

fn parse_effect(effect_id: &str, component: Node<'_, '_>, ids: &HashMap<&str, Node<'_, '_>>, width: f64, height: f64, enabled: bool) -> Option<EffectInstance> {
    let def = find_effect(effect_id)?;
    let mut instance = def.instance();
    instance.enabled = enabled;
    let mut used = std::collections::HashSet::new();
    for raw in component_params(component, ids) {
        let target = raw.id.and_then(|id| param_for_premiere_id(effect_id, id)).map(str::to_string).or_else(|| {
            let key = compact(&raw.name);
            def.params.iter().find(|p| !used.contains(p.id) && (compact(p.label) == key || compact(p.id) == key)).map(|p| p.id.to_string())
        });
        let Some(target) = target else { continue };
        let Some(pdef) = def.params.iter().find(|p| p.id == target) else { continue };
        if let Some(param) = parse_param(effect_id, raw.id, pdef, &raw, width, height) {
            used.insert(target.clone());
            instance.params.insert(target, param);
        }
    }
    Some(instance)
}

fn parse_param(effect_id: &str, premiere_id: Option<i32>, pdef: &ParamDef, raw: &RawParam, width: f64, height: f64) -> Option<Param> {
    let static_text = raw.static_value();
    let keys = raw_keys(&raw.keyframes);
    match &pdef.kind {
        ParamKind::Float { min, max, .. } => {
            let base = static_text.as_deref().and_then(parse_f64).unwrap_or_else(|| pdef.default.as_f64().unwrap_or(0.0));
            let base = float_from_premiere(effect_id, premiere_id, base).clamp(*min, *max);
            let mut param = Param::new(ParamValue::Float(base));
            for (time, text, interp) in keys {
                if let Some(v) = parse_f64(&text) {
                    param.keyframes.push(Keyframe {
                        time,
                        value: ParamValue::Float(float_from_premiere(effect_id, premiere_id, v).clamp(*min, *max)),
                        interp,
                        out_influence: 1.0 / 3.0,
                        in_influence: 1.0 / 3.0,
                    });
                }
            }
            Some(param)
        }
        ParamKind::Angle => {
            let base = static_text.as_deref().and_then(parse_f64).unwrap_or_else(|| pdef.default.as_f64().unwrap_or(0.0));
            let mut param = Param::new(ParamValue::Float(base));
            for (time, text, interp) in keys {
                if let Some(v) = parse_f64(&text) {
                    param.keyframes.push(Keyframe { time, value: ParamValue::Float(v), interp, out_influence: 1.0 / 3.0, in_influence: 1.0 / 3.0 });
                }
            }
            Some(param)
        }
        ParamKind::Point => {
            let base = static_text
                .as_deref()
                .and_then(|s| parse_point(s, width, height))
                .or_else(|| pdef.default.as_vec2())
                .unwrap_or_else(|| filmcraft_geom::Vec2::new(width / 2.0, height / 2.0));
            let mut param = Param::new(ParamValue::Vec2(base));
            for (time, text, interp) in keys {
                if let Some(v) = parse_point(&text, width, height) {
                    param.keyframes.push(Keyframe { time, value: ParamValue::Vec2(v), interp, out_influence: 1.0 / 3.0, in_influence: 1.0 / 3.0 });
                }
            }
            Some(param)
        }
        ParamKind::Color => {
            let base = static_text.as_deref().and_then(parse_color).or_else(|| pdef.default.as_color()).unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let mut param = Param::new(ParamValue::Color(base));
            for (time, text, interp) in keys {
                if let Some(v) = parse_color(&text) {
                    param.keyframes.push(Keyframe { time, value: ParamValue::Color(v), interp, out_influence: 1.0 / 3.0, in_influence: 1.0 / 3.0 });
                }
            }
            Some(param)
        }
        ParamKind::Bool => {
            let base = static_text.as_deref().map(parse_bool).or_else(|| pdef.default.as_bool()).unwrap_or(false);
            let base = if effect_id == "transform" && premiere_id == Some(9) { !base } else { base };
            Some(Param::new(ParamValue::Bool(base)))
        }
        ParamKind::Choice(options) => {
            let raw_value = static_text.as_deref().and_then(parse_f64).unwrap_or_else(|| pdef.default.as_f64().unwrap_or(0.0));
            let mut choice = if raw_value.is_finite() && raw_value >= 0.0 { raw_value as u32 } else { 0 };
            if options.is_empty() || choice as usize >= options.len() {
                choice = 0;
            }
            Some(Param::new(ParamValue::Choice(choice)))
        }
        ParamKind::Text | ParamKind::Curve { .. } | ParamKind::Wheel | ParamKind::Path => None,
    }
}

fn float_from_premiere(effect_id: &str, premiere_id: Option<i32>, value: f64) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    if effect_id == "drop_shadow" && premiere_id == Some(2) {
        return (value * 100.0 / 255.0).clamp(0.0, 100.0);
    }
    value
}

fn raw_keys(text: &Option<String>) -> Vec<(Tick, String, Interpolation)> {
    let mut out = Vec::new();
    let Some(text) = text else { return out };
    for entry in text.split(';') {
        if out.len() >= 50_000 {
            break;
        }
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let mut parts = entry.split(',');
        let Some(time) = parts.next().and_then(|s| s.trim().parse::<i64>().ok()) else { continue };
        let Some(value) = parts.next().map(|s| s.trim().to_string()) else { continue };
        let interp = match parts.next().map(str::trim) {
            Some("1") => Interpolation::Hold,
            Some("4") => Interpolation::ContinuousBezier,
            Some("5") => Interpolation::Bezier,
            Some("7") => Interpolation::AutoBezier,
            _ => Interpolation::Linear,
        };
        out.push((Tick(time), value, interp));
    }
    out
}

fn parse_bool(text: &str) -> bool {
    matches!(text.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes")
}

fn parse_f64(text: &str) -> Option<f64> {
    text.trim().trim_end_matches('.').parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_point(text: &str, width: f64, height: f64) -> Option<filmcraft_geom::Vec2> {
    let (x, y) = text.trim().split_once(':').or_else(|| text.trim().split_once(','))?;
    let x = parse_f64(x)?;
    let y = parse_f64(y)?;
    if (-2.0..=2.0).contains(&x) && (-2.0..=2.0).contains(&y) {
        Some(filmcraft_geom::Vec2::new(x * width, y * height))
    } else {
        Some(filmcraft_geom::Vec2::new(x, y))
    }
}

fn parse_color(text: &str) -> Option<[f32; 4]> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "0" {
        return Some([0.0, 0.0, 0.0, 1.0]);
    }
    let n = trimmed.parse::<u64>().ok()?;
    let mut a = ((n >> 48) & 0xffff) as f32 / 65280.0;
    if a <= 1e-4 {
        a = 1.0;
    }
    let r = ((n >> 32) & 0xffff) as f32 / 65280.0;
    let g = ((n >> 16) & 0xffff) as f32 / 65280.0;
    let b = (n & 0xffff) as f32 / 65280.0;
    Some([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a.clamp(0.0, 1.0)])
}

/// Format a Premiere 64-bit ARGB colour from FilmCraft RGBA floats.
pub(crate) fn color_to_premiere(c: [f32; 4]) -> u64 {
    let ch = |v: f32| (f64::from(v.clamp(0.0, 1.0)) * 65280.0).round() as u64;
    let a = if c[3] <= 1e-4 { 65280 } else { ch(c[3]) };
    (a << 48) | (ch(c[0]) << 32) | (ch(c[1]) << 16) | ch(c[2])
}

/// The inverse of [`float_from_premiere`] for writer conversions.
pub(crate) fn float_to_premiere(effect_id: &str, premiere_id: Option<i32>, value: f64) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    if effect_id == "drop_shadow" && premiere_id == Some(2) {
        return (value * 255.0 / 100.0).clamp(0.0, 255.0);
    }
    value
}

/// A Premiere keyframe interpolation code.
pub(crate) fn interp_code(interp: Interpolation) -> u8 {
    match interp {
        Interpolation::Linear => 0,
        Interpolation::Hold => 1,
        Interpolation::ContinuousBezier => 4,
        Interpolation::Bezier | Interpolation::EaseIn | Interpolation::EaseOut => 5,
        Interpolation::AutoBezier => 7,
    }
}

/// Whether a component identifier belongs to an effect this module (or `craft-prproj`) reads, so
/// `craft-prproj`'s "not rendered" warning for it is dropped.
pub(crate) fn handles_identifier(identifier: &str) -> bool {
    resolve_effect(identifier, "").is_some()
}
