//! Compositing workspace panels: a focused composition viewer, layer stack, effect/property
//! controls and EffectCraft effect browser.
//!
//! Each clip can carry a layered composition rendered by `filmcraft-render` through the vendored
//! layer compositor. A standalone composition item carries its own document. The panels share
//! one target/selected layer state and send every edit through `compositing.*` commands so the
//! UI, automation and headless API do the same work.
//!
//! Automation ids: `compositing.preview`, `compositing.zoom.fit|full`, `compositing.view.*`,
//! `compositing.tool.*`, `compositing.add.*`, `compositing.layer.*`, `compositing.effect.*`,
//! `compositing.prop.<uid>`, `compositing.key.<uid>`, `compositing.keyMarker.<uid>.<time>`,
//! `compositing.effects.search|category`, `compositing.effect.item.<id>`,
//! `compositing.flatten.format|profile|width|height|alpha|start|duration|fps|audio`,
//! `compositing.mask.tangent.<i>.in|out` and `compositing.mask.feather.<i>.point|handle`
//! (Bézier and variable feather handles on the selected mask), `compositing.mask.track` controls,
//! `compositing.expr.<uid>` expression fields (`compositing.expr.<uid>.preset` and its options,
//! `compositing.expr.<uid>.preset.name|save|remove`, `compositing.expr.<uid>.status`),
//! and the keyframe graph editor
//! (`compositing.graph`, `compositing.graph.handle.in|out.<uid>.<time>`, `compositing.key.copy|paste`).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use craft::behavior::{EditEvent, EditPolicy};
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _, Sizing};
use craft::ui::display::{Divider, Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::pickers::Select;
use craft::ui::primitives::{Completer, Completion};
use craft::ui::sections::Section;
use craft::ui::style::TypeRole;
use craft::ui::text::{FieldLook, NumberField, NumberFit, TextField};
use egui::{Color32, ColorImage, Pos2, Rect, Sense, TextureHandle, TextureOptions, Ui, pos2, vec2};
use filmcraft_engine::compositing::{
    EXPRESSION_PRESETS, ExpressionCompletion, MaskTrackTarget, ViewOverride, ViewPreset, complete_expression, preset_expression,
};
use filmcraft_engine::time::TICKS_PER_SECOND;
use serde_json::{Value, json};

use crate::FilmcraftApp;

const BLEND_MODES: [&str; 38] = [
    "Normal",
    "Dissolve",
    "Dancing Dissolve",
    "Darken",
    "Multiply",
    "Color Burn",
    "Classic Color Burn",
    "Linear Burn",
    "Darker Color",
    "Add",
    "Lighten",
    "Screen",
    "Color Dodge",
    "Classic Color Dodge",
    "Linear Dodge",
    "Lighter Color",
    "Overlay",
    "Soft Light",
    "Hard Light",
    "Linear Light",
    "Vivid Light",
    "Pin Light",
    "Hard Mix",
    "Difference",
    "Classic Difference",
    "Exclusion",
    "Subtract",
    "Divide",
    "Hue",
    "Saturation",
    "Color",
    "Luminosity",
    "Stencil Alpha",
    "Stencil Luma",
    "Silhouette Alpha",
    "Silhouette Luma",
    "Alpha Add",
    "Luminescent Premul",
];

const MATTE_KINDS: [&str; 4] = ["Alpha Matte", "Alpha Inverted Matte", "Luma Matte", "Luma Inverted Matte"];

#[derive(Clone, Copy, PartialEq, Eq)]
struct PreviewKey {
    revision: u64,
    target: u64,
    ticks: i64,
    comp_w: u32,
    comp_h: u32,
    max_w: u32,
    max_h: u32,
    view: u8,
    camera: u64,
}

#[derive(Default)]
struct PreviewCache {
    key: Option<PreviewKey>,
    texture: Option<TextureHandle>,
    size: [usize; 2],
    rgba: Vec<u8>,
    failed: Option<String>,
}

#[derive(Clone)]
struct BoxVals {
    position: [f64; 2],
    anchor: [f64; 2],
    size: [f64; 2],
    scale: [f64; 2],
    rotation: f64,
}

impl BoxVals {
    fn from_json(v: &Value) -> Option<Self> {
        let pair = |key: &str| -> Option<[f64; 2]> {
            let a = v.get(key)?.as_array()?;
            Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?])
        };
        Some(Self { position: pair("position")?, anchor: pair("anchor")?, size: pair("size")?, scale: pair("scale")?, rotation: v.get("rotation")?.as_f64()? })
    }

    fn corners(&self) -> [[f64; 2]; 4] {
        let (w, h) = (self.size[0], self.size[1]);
        let (sx, sy) = (self.scale[0] / 100.0, self.scale[1] / 100.0);
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let ox = (w / 2.0 - self.anchor[0]) * sx;
        let oy = (h / 2.0 - self.anchor[1]) * sy;
        let cx = self.position[0] + ox * cos - oy * sin;
        let cy = self.position[1] + ox * sin + oy * cos;
        let hx = w * sx / 2.0;
        let hy = h * sy / 2.0;
        let corner = |x: f64, y: f64| [cx + x * cos - y * sin, cy + x * sin + y * cos];
        [corner(-hx, -hy), corner(hx, -hy), corner(hx, hy), corner(-hx, hy)]
    }

    fn display_center(&self) -> [f64; 2] {
        let c = self.corners();
        [(c[0][0] + c[2][0]) / 2.0, (c[0][1] + c[2][1]) / 2.0]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Move,
    Scale,
    Rotate,
}

#[derive(Clone)]
struct CanvasDrag {
    clip: u64,
    layer: u64,
    mode: DragMode,
    start_pointer: [f64; 2],
    start: BoxVals,
    current: BoxVals,
}

#[derive(Clone)]
struct PanDrag {
    start_pointer: Pos2,
    start_pan: [f32; 2],
}

#[derive(Clone)]
struct KeyDrag {
    clip: u64,
    uid: u64,
    from_ticks: i64,
    current_ticks: i64,
}

#[derive(Clone)]
struct MaskVertexDrag {
    target_id: u64,
    layer: u64,
    mask_uid: u64,
    index: usize,
    start_pointer: [f64; 2],
    vertices: Vec<[f64; 2]>,
    current: Vec<[f64; 2]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TangentSide {
    In,
    Out,
}

impl TangentSide {
    fn key(self) -> &'static str {
        match self {
            TangentSide::In => "in",
            TangentSide::Out => "out",
        }
    }
}

#[derive(Clone)]
struct MaskTangentDrag {
    target_id: u64,
    layer: u64,
    mask_uid: u64,
    vertex: usize,
    side: TangentSide,
    /// Alt-dragging a corner pulls symmetric in/out handles.
    mirror: bool,
    vertices: Vec<[f64; 2]>,
    start_in: Vec<[f64; 2]>,
    start_out: Vec<[f64; 2]>,
    current_in: Vec<[f64; 2]>,
    current_out: Vec<[f64; 2]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeatherDragMode {
    Point,
    Radius,
}

#[derive(Clone, Copy, PartialEq)]
struct FeatherPointEdit {
    segment: usize,
    t: f64,
    radius: f64,
    tension: f64,
}

#[derive(Clone)]
struct KeyClipboardEntry {
    path: String,
    time: i64,
    value: Value,
    in_interp: String,
    out_interp: String,
    in_ease: Value,
    out_ease: Value,
}

#[derive(Clone)]
struct GraphHandleDrag {
    target_id: u64,
    uid: u64,
    time: i64,
    neighbor_time: i64,
    value: f64,
    side: TangentSide,
    dim: usize,
    speed: f64,
    influence: f64,
    rect: [f32; 4],
}

#[derive(Clone)]
struct GraphKeyDrag {
    target_id: u64,
    start_x: f32,
    delta_ticks: i64,
    duration: i64,
    moves: Vec<(u64, i64)>,
}

#[derive(Clone)]
struct GraphMarquee {
    target_id: u64,
    start: [f32; 2],
    current: [f32; 2],
    additive: bool,
}

#[derive(Clone)]
struct GraphSpatialDrag {
    target_id: u64,
    uid: u64,
    time: i64,
    side: TangentSide,
    key: [f64; 3],
    inner: [f32; 4],
    bounds: [f64; 4],
    current: [f64; 3],
    continuous: bool,
}

#[derive(Clone)]
struct GraphMarkerDrag {
    target_id: u64,
    layer: u64,
    index: usize,
    composition: bool,
    start_ticks: i64,
    current_ticks: i64,
    duration: i64,
    inner: [f32; 4],
}

#[derive(Clone)]
struct GraphWorkAreaDrag {
    target_id: u64,
    edge: u8,
    start_ticks: i64,
    end_ticks: i64,
    current_start: i64,
    current_end: i64,
    duration: i64,
    inner: [f32; 4],
}

#[derive(Clone)]
struct MaskFeatherDrag {
    target_id: u64,
    layer: u64,
    mask_uid: u64,
    index: usize,
    mode: FeatherDragMode,
    start: Vec<FeatherPointEdit>,
    current: Vec<FeatherPointEdit>,
}

#[derive(Clone)]
struct MaskDraw {
    target_id: u64,
    kind: &'static str,
    start: [f64; 2],
    current: [f64; 2],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimelineDragMode {
    Move,
    TrimIn,
    TrimOut,
}

#[derive(Clone)]
struct TimelineDrag {
    target_id: u64,
    layer: u64,
    mode: TimelineDragMode,
    start_pointer: f32,
    width: f32,
    span: i64,
    start_time: i64,
    in_point: i64,
    out_point: i64,
    current: Option<(i64, i64, i64)>,
}

#[derive(Clone, Copy)]
struct HoverInfo {
    comp: [f64; 2],
    pixel: Option<[u8; 4]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CanvasTool {
    Select,
    Hand,
    Zoom,
    Text,
    Shape,
    Rotate,
    MaskRect,
    MaskEllipse,
    Pen,
}

struct ViewState {
    /// `None` fits the preview in the panel; `Some(scale)` is the preview texture's zoom.
    zoom: Option<f32>,
    pan: [f32; 2],
    checker: bool,
    guides: bool,
    draft: bool,
    tool: CanvasTool,
}

impl Default for ViewState {
    fn default() -> Self {
        Self { zoom: None, pan: [0.0, 0.0], checker: true, guides: false, draft: false, tool: CanvasTool::Select }
    }
}

#[derive(Clone, Default)]
struct ExpressionDraft {
    text: String,
    valid: bool,
    message: String,
}

struct PanelState {
    selected: Option<u64>,
    selected_mask: Option<u64>,
    selected_target: Option<u64>,
    selected_key: Option<(u64, i64)>,
    selected_keys: Vec<(u64, i64)>,
    key_clipboard: Option<Vec<KeyClipboardEntry>>,
    graph_drag: Option<GraphHandleDrag>,
    graph_key_drag: Option<GraphKeyDrag>,
    graph_marquee: Option<GraphMarquee>,
    graph_spatial_drag: Option<GraphSpatialDrag>,
    graph_marker_drag: Option<GraphMarkerDrag>,
    graph_work_area_drag: Option<GraphWorkAreaDrag>,
    selected_marker: Option<usize>,
    selected_comp_marker: Option<usize>,
    selected_expression_preset: Option<String>,
    expression_preset_clipboard: Vec<Value>,
    key_dimension: usize,
    view_preset: ViewPreset,
    view_camera: Option<u64>,
    tracker_kind: String,
    tracker_rotation: bool,
    tracker_scale: bool,
    selected_tracker: Option<u64>,
    tracker_target: Option<u64>,
    effect_query: String,
    browser_query: String,
    browser_category: String,
    view: ViewState,
    preview: PreviewCache,
    drag: Option<CanvasDrag>,
    pan_drag: Option<PanDrag>,
    key_drag: Option<KeyDrag>,
    mask_drag: Option<MaskVertexDrag>,
    mask_tangent_drag: Option<MaskTangentDrag>,
    selected_tangent: Option<(usize, TangentSide)>,
    mask_feather_drag: Option<MaskFeatherDrag>,
    selected_feather: Option<usize>,
    mask_draw: Option<MaskDraw>,
    timeline_drag: Option<TimelineDrag>,
    timeline_reveal: Option<u64>,
    timeline_target: Option<u64>,
    timeline_start: i64,
    timeline_span: i64,
    timeline_search: String,
    timeline_hide_shy: bool,
    pen_points: Vec<[f64; 2]>,
    hover: Option<HoverInfo>,
    flatten_format: String,
    flatten_profile: String,
    flatten_width: String,
    flatten_height: String,
    flatten_alpha: String,
    flatten_start: String,
    flatten_duration: String,
    flatten_fps: String,
    flatten_audio: String,
    mask_track_start: String,
    mask_track_end: String,
    mask_track_method: String,
    expression_preset_names: BTreeMap<u64, String>,
    expression_drafts: BTreeMap<u64, ExpressionDraft>,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            selected: None,
            selected_mask: None,
            selected_target: None,
            selected_key: None,
            selected_keys: Vec::new(),
            key_clipboard: None,
            graph_drag: None,
            graph_key_drag: None,
            graph_marquee: None,
            graph_spatial_drag: None,
            graph_marker_drag: None,
            graph_work_area_drag: None,
            selected_marker: None,
            selected_comp_marker: None,
            selected_expression_preset: None,
            expression_preset_clipboard: Vec::new(),
            key_dimension: 0,
            view_preset: ViewPreset::ActiveCamera,
            view_camera: None,
            tracker_kind: "Transform".to_string(),
            tracker_rotation: false,
            tracker_scale: false,
            selected_tracker: None,
            tracker_target: None,
            effect_query: String::new(),
            browser_query: String::new(),
            browser_category: "All".to_string(),
            view: ViewState::default(),
            preview: PreviewCache::default(),
            drag: None,
            pan_drag: None,
            key_drag: None,
            mask_drag: None,
            mask_tangent_drag: None,
            selected_tangent: None,
            mask_feather_drag: None,
            selected_feather: None,
            mask_draw: None,
            timeline_drag: None,
            timeline_reveal: None,
            timeline_target: None,
            timeline_start: 0,
            timeline_span: 0,
            timeline_search: String::new(),
            timeline_hide_shy: false,
            pen_points: Vec::new(),
            hover: None,
            flatten_format: "prores".into(),
            flatten_profile: String::new(),
            flatten_width: String::new(),
            flatten_height: String::new(),
            flatten_alpha: "auto".into(),
            flatten_start: String::new(),
            flatten_duration: String::new(),
            flatten_fps: String::new(),
            flatten_audio: "all".into(),
            mask_track_start: String::new(),
            mask_track_end: String::new(),
            mask_track_method: "positionScaleRotation".to_string(),
            expression_preset_names: BTreeMap::new(),
            expression_drafts: BTreeMap::new(),
        }
    }
}

thread_local! {
    static STATE: RefCell<PanelState> = RefCell::new(PanelState::default());
}

fn flatten_number_or_text(text: &str) -> Value {
    match text.parse::<f64>() {
        Ok(value) => json!(value),
        Err(_) => json!(text),
    }
}

fn flatten_panel_options(app: &mut FilmcraftApp, ui: &mut Ui, composition_item: Option<u64>, clip_opt: Option<u64>) -> Value {
    let audio_tracks: Vec<u32> = if let Some(id) = composition_item {
        app.session.project.sequence(filmcraft_project::ItemId(id)).map(|seq| (1..=seq.audio_tracks.len() as u32).collect()).unwrap_or_default()
    } else if let Some(clip_id) = clip_opt {
        let clip_id = filmcraft_project::ClipId(clip_id);
        let mut tracks = Vec::new();
        let sequences: Vec<_> = app.session.project.items.values().filter_map(|item| item.as_sequence()).collect();
        let link = sequences.iter().find_map(|seq| seq.find_item(clip_id).map(|(_, clip)| clip.link)).flatten();
        if let Some(link) = link
            && let Some(seq) = sequences.iter().find(|seq| seq.find_item(clip_id).is_some())
        {
            for (index, track) in seq.audio_tracks.iter().enumerate() {
                if track.items.iter().any(|partner| partner.link == Some(link)) {
                    tracks.push(index as u32 + 1);
                }
            }
        }
        tracks
    } else {
        Vec::new()
    };
    let show_audio = composition_item.is_some() || !audio_tracks.is_empty();
    flatten_options_ui(ui, &audio_tracks, show_audio)
}

fn flatten_options_ui(ui: &mut Ui, audio_tracks: &[u32], show_audio: bool) -> Value {
    let (mut format, mut profile, mut width, mut height, mut alpha, mut start, mut duration, mut fps, mut audio) = STATE.with(|s| {
        let st = s.borrow();
        (
            st.flatten_format.clone(),
            st.flatten_profile.clone(),
            st.flatten_width.clone(),
            st.flatten_height.clone(),
            st.flatten_alpha.clone(),
            st.flatten_start.clone(),
            st.flatten_duration.clone(),
            st.flatten_fps.clone(),
            st.flatten_audio.clone(),
        )
    });
    let format_entries: Vec<Entry<String>> = [("prores", tl!("ProRes")), ("dnxhr", tl!("DNxHR")), ("h264", tl!("H.264"))]
        .into_iter()
        .map(|(value, label)| Entry::new(value.to_string(), label.to_string()).key(value).full_key(format!("compositing.flatten.format.option.{value}")))
        .collect();
    if let Some(pick) =
        Select::new(tl!("Format"), Bind::given(format.clone()), &format_entries).automation_key("compositing.flatten.format").show(ui).value().cloned()
        && pick != format
    {
        format = pick;
        if format != "prores" {
            profile.clear();
            if alpha == "on" {
                alpha = "off".into();
            }
        }
    }
    if format == "prores" {
        let profile_entries: Vec<Entry<String>> =
            [("", tl!("Auto")), ("proxy", "Proxy"), ("lt", "LT"), ("standard", "Standard"), ("hq", "HQ"), ("4444", "4444"), ("4444xq", "4444xq")]
                .into_iter()
                .map(|(value, label)| Entry::new(value.to_string(), label.to_string()).key(value))
                .collect();
        if let Some(pick) =
            Select::new(tl!("Profile"), Bind::given(profile.clone()), &profile_entries).automation_key("compositing.flatten.profile").show(ui).value().cloned()
        {
            profile = pick;
        }
    }
    let width_out = TextField::new(tl!("Width"), Bind::given(width.clone()).policy(EditPolicy::OnCommit)).automation_key("compositing.flatten.width").show(ui);
    if let Some(text) = width_out.events.committed() {
        width = text.trim().to_string();
    }
    let height_out =
        TextField::new(tl!("Height"), Bind::given(height.clone()).policy(EditPolicy::OnCommit)).automation_key("compositing.flatten.height").show(ui);
    if let Some(text) = height_out.events.committed() {
        height = text.trim().to_string();
    }
    let start_out = TextField::new(tl!("Start"), Bind::given(start.clone()).policy(EditPolicy::OnCommit)).automation_key("compositing.flatten.start").show(ui);
    if let Some(text) = start_out.events.committed() {
        start = text.trim().to_string();
    }
    let duration_out =
        TextField::new(tl!("Duration"), Bind::given(duration.clone()).policy(EditPolicy::OnCommit)).automation_key("compositing.flatten.duration").show(ui);
    if let Some(text) = duration_out.events.committed() {
        duration = text.trim().to_string();
    }
    let fps_out = TextField::new(tl!("Frame Rate"), Bind::given(fps.clone()).policy(EditPolicy::OnCommit)).automation_key("compositing.flatten.fps").show(ui);
    if let Some(text) = fps_out.events.committed() {
        fps = text.trim().to_string();
    }
    if show_audio {
        if let Some(number) = audio.strip_prefix("track:").and_then(|text| text.parse::<u32>().ok())
            && !audio_tracks.contains(&number)
        {
            audio = "all".into();
        }
        let mut entries: Vec<Entry<String>> = vec![
            Entry::new("all".to_string(), tl!("All").to_string()).full_key("compositing.flatten.audio.option.all"),
            Entry::new("none".to_string(), tl!("No audio").to_string()).full_key("compositing.flatten.audio.option.none"),
        ];
        for &number in audio_tracks {
            let value = format!("track:{number}");
            entries.push(
                Entry::new(value.clone(), tlf!("Track {number}", number = number).to_string())
                    .full_key(format!("compositing.flatten.audio.option.track.{number}")),
            );
        }
        if let Some(pick) =
            Select::new(tl!("Audio"), Bind::given(audio.clone()), &entries).automation_key("compositing.flatten.audio").show(ui).value().cloned()
        {
            audio = pick;
        }
    }
    if format == "prores" {
        let alpha_entries: Vec<Entry<String>> = [("auto", tl!("Auto")), ("on", tl!("On")), ("off", tl!("Off"))]
            .into_iter()
            .map(|(value, label)| Entry::new(value.to_string(), label.to_string()).key(value))
            .collect();
        if let Some(pick) =
            Select::new(tl!("Alpha"), Bind::given(alpha.clone()), &alpha_entries).automation_key("compositing.flatten.alpha").show(ui).value().cloned()
        {
            alpha = pick;
        }
    }
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.flatten_format = format.clone();
        st.flatten_profile = profile.clone();
        st.flatten_width = width.clone();
        st.flatten_height = height.clone();
        st.flatten_alpha = alpha.clone();
        st.flatten_start = start.clone();
        st.flatten_duration = duration.clone();
        st.flatten_fps = fps.clone();
        st.flatten_audio = audio.clone();
    });
    let mut params = json!({"format": format});
    if format == "prores" && !profile.is_empty() {
        params["proresProfile"] = json!(profile);
    }
    if !width.is_empty() || !height.is_empty() {
        let parse = |text: &str| text.parse::<u32>().map_or_else(|_| json!(text), |value| json!(value));
        if !width.is_empty() {
            params["width"] = parse(&width);
        }
        if !height.is_empty() {
            params["height"] = parse(&height);
        }
    }
    if format == "prores" && alpha != "auto" {
        params["alpha"] = json!(alpha == "on");
    }
    if !start.is_empty() {
        params["startSeconds"] = flatten_number_or_text(&start);
    }
    if !duration.is_empty() {
        params["durationSeconds"] = flatten_number_or_text(&duration);
    }
    if !fps.is_empty() {
        params["fps"] = flatten_number_or_text(&fps);
    }
    if show_audio {
        match audio.as_str() {
            "none" => params["audio"] = json!(false),
            other => {
                if let Some(track) = other.strip_prefix("track:").and_then(|n| n.parse::<u32>().ok()) {
                    params["audioTracks"] = json!([track]);
                }
            }
        }
    }
    params
}

fn run(app: &mut FilmcraftApp, command: &str, params: Value) -> Option<Value> {
    match app.session.execute(command, params) {
        Ok(v) => Some(v),
        Err(e) => {
            app.ui.status = e.to_string();
            None
        }
    }
}

/// Merge the panel's target (`{"clip": id}` or `{"composition": id}`) into a command's params.
fn target_with(target: &Value, mut extra: Value) -> Value {
    if let (Some(dst), Some(src)) = (extra.as_object_mut(), target.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    extra
}

fn catalog() -> &'static Value {
    static CATALOG: OnceLock<Value> = OnceLock::new();
    CATALOG.get_or_init(filmcraft_engine::compositing::effects_catalog)
}

fn format_value(value: &Value) -> String {
    match value {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else {
                format!("{:.3}", n.as_f64().unwrap_or(0.0))
            }
        }
        Value::Array(a) => a
            .iter()
            .map(|v| match v {
                Value::Number(n) => format!("{:.3}", n.as_f64().unwrap_or(0.0)),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", "),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn parse_committed(current: &Value, text: &str) -> Option<Value> {
    match current {
        Value::Bool(_) => text.trim().parse::<bool>().ok().map(Value::Bool),
        Value::Number(_) => text.trim().replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| json!(v)),
        Value::Array(a) => {
            let nums: Option<Vec<f64>> = text
                .split([',', ' ', ';'])
                .filter(|s| !s.is_empty())
                .map(|s| s.trim().replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite()))
                .collect();
            let nums = nums?;
            if nums.len() != a.len() {
                return None;
            }
            Some(json!(nums))
        }
        Value::String(_) => Some(Value::String(text.to_string())),
        _ => None,
    }
}

fn rgba_hex(c: &[f64; 4]) -> String {
    let b = |i: usize| (c[i].clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02X}{:02X}{:02X}", b(0), b(1), b(2))
}

fn parse_hex_rgba(text: &str) -> Option<[f64; 4]> {
    let s = text.trim().trim_start_matches('#');
    if !(s.len() == 6 || s.len() == 8) || !s.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(s.get(i..i + 2)?, 16).ok();
    let a = if s.len() == 8 { f64::from(byte(6)?) / 255.0 } else { 1.0 };
    Some([f64::from(byte(0)?) / 255.0, f64::from(byte(2)?) / 255.0, f64::from(byte(4)?) / 255.0, a])
}

fn number_commit(ui: &mut Ui, label: &str, key: &str, value: f64) -> Option<f64> {
    let shown = format!("{value:.3}");
    let out = TextField::new(label.to_string(), Bind::given(shown).policy(EditPolicy::OnCommit)).automation_key(key).show(ui);
    out.events.committed().and_then(|text| text.trim().replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite()))
}

fn numeric_field(ui: &mut Ui, app: &mut FilmcraftApp, target: &Value, layer: u64, uid: u64, prop: &Value, current: f64) {
    let name = prop["name"].as_str().unwrap_or("");
    let key = format!("compositing.prop.{uid}");
    let ui_hint = &prop["ui"];
    let kind = ui_hint["kind"].as_str().unwrap_or("Number");
    let mut field = NumberField::new(name.to_string(), Bind::given(Some(current))).look(FieldLook::Inline).fit(NumberFit::Value).automation_key(key);
    match kind {
        "Slider" => {
            let min = ui_hint["min"].as_f64().unwrap_or(-100_000.0);
            let max = ui_hint["max"].as_f64().unwrap_or(100_000.0);
            let slider_min = ui_hint["slider_min"].as_f64().unwrap_or(min);
            let slider_max = ui_hint["slider_max"].as_f64().unwrap_or(max);
            let decimals = ui_hint["decimals"].as_u64().unwrap_or(2).min(9) as i32;
            let step = 10_f64.powi(-decimals).max(0.000_001);
            let range = if min <= max && min.is_finite() && max.is_finite() { min..=max } else { slider_min..=slider_max };
            field = field.range(range).step(step).scrub_step(((slider_max - slider_min) / 400.0).max(step));
        }
        "Percent" => {
            field = field.step(0.1).scrub_step(0.5).unit("%");
        }
        "Angle" => {
            field = field.step(0.1).scrub_step(0.5).unit("°");
        }
        "Pixels" => {
            field = field.step(1.0).scrub_step(1.0).unit("px");
        }
        _ => {
            field = field.step(0.1).scrub_step(0.5);
        }
    }
    let out = field.show(ui);
    if let Some(next) = out.edit.events.landed().copied().flatten()
        && (next - current).abs() > 1e-9
    {
        run(app, "compositing.prop.set", target_with(target, json!({"layer": layer, "uid": uid, "value": next})));
    }
}

struct ExpressionCompleter {
    layers: Vec<String>,
    exposed: Vec<String>,
    paths: Vec<String>,
}

impl ExpressionCompleter {
    fn from_context(ctx: &TargetCtx) -> Self {
        let layers = ctx.layers.iter().filter_map(|layer| layer["name"].as_str().map(str::to_owned)).collect();
        let exposed = ctx.exposed.iter().filter_map(|control| control["name"].as_str().map(str::to_owned)).collect();
        let paths = ctx.props.iter().filter_map(|prop| prop["path"].as_str().map(str::to_owned)).collect();
        Self { layers, exposed, paths }
    }
}

impl Completer for ExpressionCompleter {
    fn complete(&self, text: &str, caret: usize, out: &mut Vec<Completion>) -> Option<std::ops::Range<usize>> {
        let (range, items): (std::ops::Range<usize>, Vec<ExpressionCompletion>) = complete_expression(text, caret, &self.layers, &self.exposed, &self.paths)?;
        out.extend(items.into_iter().map(|item| {
            let completion = Completion::new(item.label, item.insert);
            if item.is_function { completion.mark("ƒ") } else { completion.mark("•") }
        }));
        Some(range)
    }
}

fn validate_expression_draft(app: &mut FilmcraftApp, target: &Value, layer: u64, uid: u64, text: &str, time_seconds: f64, is_color: bool) -> ExpressionDraft {
    if text.trim().is_empty() {
        return ExpressionDraft { text: text.to_string(), valid: true, message: String::new() };
    }
    let params = target_with(target, json!({"layer": layer, "uid": uid, "expression": text, "time": time_seconds}));
    match app.session.execute("compositing.expression.validate", params) {
        Ok(value) if value["valid"].as_bool().unwrap_or(false) => {
            let current = value["value"].clone();
            let mut message = format_value(&current);
            if is_color && let Some(components) = current.as_array().filter(|components| components.len() >= 3) {
                let component = |index: usize| components.get(index).and_then(Value::as_f64).unwrap_or(0.0);
                let hex = rgba_hex(&[component(0), component(1), component(2), components.get(3).and_then(Value::as_f64).unwrap_or(1.0)]);
                message = format!("{hex} {message}");
            }
            if current.is_number() {
                let numbers: Vec<f64> =
                    value["samples"].as_array().map(|samples| samples.iter().filter_map(|sample| sample["value"].as_f64()).collect()).unwrap_or_default();
                if let (Some(min), Some(max)) = (numbers.iter().copied().reduce(f64::min), numbers.iter().copied().reduce(f64::max))
                    && (max - min).abs() > 1e-9
                {
                    message = format!("{message} ({min:.3} … {max:.3})");
                }
            }
            ExpressionDraft { text: text.to_string(), valid: true, message }
        }
        Ok(value) => ExpressionDraft { text: text.to_string(), valid: false, message: value["error"].as_str().unwrap_or("invalid expression").to_string() },
        Err(error) => ExpressionDraft { text: text.to_string(), valid: false, message: error.to_string() },
    }
}

fn property_ui(ui: &mut Ui, app: &mut FilmcraftApp, ctx: &TargetCtx, layer: u64, prop: &Value) {
    let target = &ctx.target;
    let time_seconds = ctx.time_seconds;
    let uid = prop["uid"].as_u64().unwrap_or(0);
    let name = prop["name"].as_str().unwrap_or("");
    let current = prop.get("value").cloned().unwrap_or(Value::Null);
    let key = format!("compositing.prop.{uid}");
    if current.is_boolean() {
        let mut on = current.as_bool().unwrap_or(false);
        let out = Checkbox::new(Bind::bound(&mut on)).label(name.to_string()).automation_key(key).show(ui);
        if out.value().is_some() && on != current.as_bool().unwrap_or(false) {
            run(app, "compositing.prop.set", target_with(target, json!({"layer": layer, "uid": uid, "value": on})));
        }
    } else if prop["ui"]["kind"] == json!("Popup")
        && let Some(options) = prop["ui"]["options"].as_array()
    {
        let current_index = current.as_u64().unwrap_or(0) as u32;
        let entries: Vec<Entry<u32>> = options.iter().enumerate().map(|(i, o)| Entry::new(i as u32, o.as_str().unwrap_or("").to_string())).collect();
        if let Some(pick) =
            Select::new(name.to_string(), Bind::given(current_index), &entries).sizing(Sizing::FillWidth).automation_key(key).show(ui).value().copied()
            && pick != current_index
        {
            run(app, "compositing.prop.set", target_with(target, json!({"layer": layer, "uid": uid, "value": pick})));
        }
    } else if prop["kind"] == json!("color")
        && let Some(a) = current.as_array()
        && a.len() >= 3
    {
        let rgba = [
            a.first().and_then(Value::as_f64).unwrap_or(0.0),
            a.get(1).and_then(Value::as_f64).unwrap_or(0.0),
            a.get(2).and_then(Value::as_f64).unwrap_or(0.0),
            a.get(3).and_then(Value::as_f64).unwrap_or(1.0),
        ];
        let shown = rgba_hex(&rgba);
        let out = TextField::new(name.to_string(), Bind::given(shown).policy(EditPolicy::OnCommit)).automation_key(key).show(ui);
        if let Some(text) = out.events.committed()
            && let Some(color) = parse_hex_rgba(text)
        {
            run(app, "compositing.prop.set", target_with(target, json!({"layer": layer, "uid": uid, "value": color})));
        }
    } else if let Some(number) = current.as_f64() {
        numeric_field(ui, app, target, layer, uid, prop, number);
    } else {
        let shown = format_value(&current);
        let out = TextField::new(name.to_string(), Bind::given(shown).policy(EditPolicy::OnCommit)).automation_key(key).show(ui);
        if let Some(text) = out.events.committed()
            && let Some(value) = parse_committed(&current, text)
            && value != current
        {
            run(app, "compositing.prop.set", target_with(target, json!({"layer": layer, "uid": uid, "value": value})));
        }
    }
    Row::new().show(ui, |ui, _| {
        if prop["animatable"].as_bool().unwrap_or(false) {
            if Button::new(tl!("Key")).automation_key(format!("compositing.key.{uid}")).show(ui).clicked() {
                run(app, "compositing.key.add", target_with(target, json!({"layer": layer, "uid": uid, "time": time_seconds, "value": current})));
            }
            if prop["animated"].as_bool().unwrap_or(false) {
                Text::new(tlf!("{n} keys", n = prop["keys"].as_u64().unwrap_or(0))).shade(Shade::Muted).show(ui);
            }
        }
        if Button::new(tl!("Expose")).variant(craft::theme::Variant::GHOST).automation_key(format!("compositing.expose.{uid}")).show(ui).clicked() {
            run(app, "compositing.exposed.add", target_with(target, json!({"layer": layer, "uid": uid, "name": name})));
        }
    });
    if prop["animatable"].as_bool().unwrap_or(false) {
        let expression = prop["expression"].as_str().unwrap_or("").to_string();
        let is_color = prop["kind"] == json!("color");
        let project_presets = app.session.project.expression_presets.clone();
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            let stored_draft = STATE.with(|s| s.borrow().expression_drafts.get(&uid).cloned());
            let mut draft_text = stored_draft.as_ref().map(|draft| draft.text.clone()).unwrap_or_else(|| expression.clone());
            let out = TextField::new(tl!("Expression"), Bind::given(expression.clone()).policy(EditPolicy::OnCommit))
                .complete(ExpressionCompleter::from_context(ctx))
                .complete_on_enter()
                .automation_key(format!("compositing.expr.{uid}"))
                .show(ui);
            for event in &out.events {
                if let EditEvent::Update { value, .. } | EditEvent::Set { after: value, .. } | EditEvent::Commit { after: value, .. } = event {
                    draft_text = value.clone();
                }
            }
            if let Some(text) = out.events.committed() {
                let next = text.trim();
                if next != expression {
                    let value = if next.is_empty() { Value::Null } else { json!(next) };
                    run(app, "compositing.prop.set", target_with(target, json!({"layer": layer, "uid": uid, "expression": value})));
                }
            }
            let current_draft = draft_text.trim().to_string();
            if !current_draft.is_empty() && current_draft != expression.trim() {
                let draft = match stored_draft {
                    Some(draft) if draft.text == draft_text => draft,
                    _ => validate_expression_draft(app, target, layer, uid, &draft_text, time_seconds, is_color),
                };
                STATE.with(|s| s.borrow_mut().expression_drafts.insert(uid, draft.clone()));
                let message =
                    if draft.valid { tlf!("Preview: {value}", value = draft.message) } else { tlf!("Expression error: {error}", error = draft.message) };
                Text::new(message).shade(Shade::Muted).automation_key(format!("compositing.expr.{uid}.status")).show(ui);
            } else if current_draft == expression.trim() || out.escaped {
                STATE.with(|s| s.borrow_mut().expression_drafts.remove(&uid));
            }
            let mut preset_entries = vec![Entry::new(String::new(), tl!("Presets").to_string())];
            let preset_entry =
                |id: &str, label: String| Entry::new(id.to_string(), label).key(id).full_key(format!("compositing.expr.{uid}.preset.option.{id}"));
            for preset in EXPRESSION_PRESETS.iter().filter(|preset| !preset.color_only || is_color) {
                preset_entries.push(preset_entry(preset.id, crate::i18n::t(preset.label).to_string()));
            }
            for (index, preset) in project_presets.iter().enumerate().filter(|(_, preset)| !preset.color_only || is_color) {
                let value = format!("custom:{index}");
                preset_entries
                    .push(Entry::new(value.clone(), preset.name.clone()).key(value).full_key(format!("compositing.expr.{uid}.preset.option.custom.{index}")));
            }
            if let Some(pick) = Select::new(tl!("Preset"), Bind::given(String::new()), &preset_entries)
                .automation_key(format!("compositing.expr.{uid}.preset"))
                .show(ui)
                .value()
                .cloned()
            {
                let preset = if let Some(index) = pick.strip_prefix("custom:").and_then(|value| value.parse::<usize>().ok()) {
                    project_presets
                        .get(index)
                        .filter(|preset| !preset.color_only || is_color)
                        .map(|preset| (Some(preset.name.clone()), preset.expression.clone()))
                } else {
                    preset_expression(&pick, is_color).map(|expression| (None, expression.to_owned()))
                };
                if let Some((name, expression)) = preset {
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        st.selected_expression_preset = name.clone();
                        if let Some(name) = name {
                            st.expression_preset_names.insert(uid, name);
                        }
                    });
                    run(app, "compositing.prop.set", target_with(target, json!({"layer": layer, "uid": uid, "expression": expression})));
                }
            }
            if Button::new(tl!("Example")).variant(craft::theme::Variant::GHOST).automation_key(format!("compositing.expr.{uid}.example")).show(ui).clicked() {
                run(app, "compositing.prop.set", target_with(target, json!({"layer": layer, "uid": uid, "expression": "value + sin(time * 2) * 10"})));
            }
            if !expression.is_empty()
                && Button::new(tl!("Clear")).variant(craft::theme::Variant::GHOST).automation_key(format!("compositing.expr.{uid}.clear")).show(ui).clicked()
            {
                run(app, "compositing.prop.set", target_with(target, json!({"layer": layer, "uid": uid, "expression": Value::Null})));
            }
            let help = Button::new("?").variant(craft::theme::Variant::GHOST).tooltip(tl!("Expression help"));
            if help.automation_key(format!("compositing.expr.{uid}.help")).show(ui).clicked() {
                app.ui.status = tl!("Expression help").to_string();
            }
        });
        if !expression.trim().is_empty() {
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                let mut preset_name = STATE.with(|s| s.borrow().expression_preset_names.get(&uid).cloned().unwrap_or_default());
                let out =
                    TextField::new(tl!("Preset name"), Bind::bound(&mut preset_name)).automation_key(format!("compositing.expr.{uid}.preset.name")).show(ui);
                let _ = out;
                let trimmed = preset_name.trim().to_string();
                STATE.with(|s| s.borrow_mut().expression_preset_names.insert(uid, preset_name.clone()));
                let saved = project_presets.iter().any(|preset| preset.name == trimmed);
                let can_save = !trimmed.is_empty() && !expression.trim().is_empty();
                if Button::new(tl!("Save preset"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(can_save)
                    .automation_key(format!("compositing.expr.{uid}.preset.save"))
                    .show(ui)
                    .clicked()
                {
                    let params = target_with(
                        target,
                        json!({"layer": layer, "uid": uid, "name": trimmed, "expression": expression, "colorOnly": is_color, "time": time_seconds}),
                    );
                    if let Some(value) = run(app, "compositing.expressionPreset.add", params) {
                        STATE.with(|s| s.borrow_mut().selected_expression_preset = Some(trimmed.clone()));
                        app.ui.status = if value["updated"].as_bool().unwrap_or(false) {
                            tlf!("Updated expression preset {name}", name = trimmed)
                        } else {
                            tlf!("Saved expression preset {name}", name = trimmed)
                        };
                    }
                }
                if Button::new(tl!("Remove preset"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(saved)
                    .automation_key(format!("compositing.expr.{uid}.preset.remove"))
                    .show(ui)
                    .clicked()
                    && run(app, "compositing.expressionPreset.remove", json!({"name": trimmed})).is_some()
                {
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        if st.selected_expression_preset.as_deref() == Some(trimmed.as_str()) {
                            st.selected_expression_preset = None;
                        }
                    });
                    app.ui.status = tlf!("Removed expression preset {name}", name = trimmed);
                }
                let selected_preset = STATE.with(|s| s.borrow().selected_expression_preset.clone());
                let selected_index = selected_preset.as_ref().and_then(|name| project_presets.iter().position(|preset| &preset.name == name));
                let can_rename = selected_preset.is_some() && !trimmed.is_empty() && selected_preset.as_deref() != Some(trimmed.as_str());
                if Button::new(tl!("Rename preset"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(can_rename)
                    .automation_key(format!("compositing.expr.{uid}.preset.rename"))
                    .show(ui)
                    .clicked()
                    && let Some(old_name) = selected_preset.clone()
                    && run(app, "compositing.expressionPreset.rename", json!({"name": old_name, "newName": trimmed})).is_some()
                {
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        st.selected_expression_preset = Some(trimmed.clone());
                        st.expression_preset_names.insert(uid, trimmed.clone());
                    });
                    app.ui.status = tlf!("Renamed expression preset to {name}", name = trimmed);
                }
                if Button::new(tl!("Preset up"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(selected_index.is_some_and(|index| index > 0))
                    .automation_key(format!("compositing.expr.{uid}.preset.up"))
                    .show(ui)
                    .clicked()
                    && let Some(index) = selected_index
                    && let Some(name) = selected_preset.clone()
                    && run(app, "compositing.expressionPreset.move", json!({"name": name, "to": index - 1})).is_some()
                {
                    app.ui.status = tlf!("Moved expression preset {name}", name = name);
                }
                if Button::new(tl!("Preset down"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(selected_index.is_some_and(|index| index + 1 < project_presets.len()))
                    .automation_key(format!("compositing.expr.{uid}.preset.down"))
                    .show(ui)
                    .clicked()
                    && let Some(index) = selected_index
                    && let Some(name) = selected_preset.clone()
                    && run(app, "compositing.expressionPreset.move", json!({"name": name, "to": index + 1})).is_some()
                {
                    app.ui.status = tlf!("Moved expression preset {name}", name = name);
                }
                if Button::new(tl!("Copy preset"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(selected_index.is_some())
                    .automation_key(format!("compositing.expr.{uid}.preset.copy"))
                    .show(ui)
                    .clicked()
                    && let Some(index) = selected_index
                {
                    let preset = project_presets[index].clone();
                    STATE.with(|s| {
                        s.borrow_mut().expression_preset_clipboard =
                            vec![json!({"name": preset.name, "expression": preset.expression, "colorOnly": preset.color_only})];
                    });
                    app.ui.status = tlf!("Preset copied: {name}", name = preset.name);
                }
                let clipboard = STATE.with(|s| s.borrow().expression_preset_clipboard.clone());
                if Button::new(tl!("Paste presets"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(!clipboard.is_empty())
                    .automation_key(format!("compositing.expr.{uid}.preset.paste"))
                    .show(ui)
                    .clicked()
                    && run(app, "compositing.expressionPreset.import", json!({"presets": clipboard, "replace": true})).is_some()
                {
                    app.ui.status = tl!("Presets pasted").to_string();
                }
            });
        }
    }
}

fn point_in_polygon(p: Pos2, poly: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let j = (i + n - 1) % n;
        let (xi, yi) = (poly[i][0], poly[i][1]);
        let (xj, yj) = (poly[j][0], poly[j][1]);
        if ((yi > f64::from(p.y)) != (yj > f64::from(p.y))) && f64::from(p.x) < (xj - xi) * (f64::from(p.y) - yi) / (yj - yi) + xi {
            inside = !inside;
        }
    }
    inside
}

#[derive(Clone, Copy)]
enum PreviewTarget {
    Clip(u64),
    Composition(u64),
}

impl PreviewTarget {
    fn id(self) -> u64 {
        match self {
            PreviewTarget::Clip(id) => id,
            PreviewTarget::Composition(id) => id | (1u64 << 63),
        }
    }
}

#[derive(Clone, Copy)]
struct PreviewRequest {
    preview: PreviewTarget,
    local_ticks: i64,
    comp_w: u32,
    comp_h: u32,
    max_w: u32,
    max_h: u32,
    view: Option<ViewOverride>,
}

fn render_preview(app: &FilmcraftApp, ui: &Ui, req: PreviewRequest) -> (Option<TextureHandle>, [usize; 2], Option<String>) {
    let PreviewRequest { preview, local_ticks, comp_w, comp_h, max_w, max_h, view } = req;
    let key = PreviewKey {
        revision: app.session.revision,
        target: preview.id(),
        ticks: local_ticks,
        comp_w,
        comp_h,
        max_w,
        max_h,
        view: view.map_or(0, |v| v.preset as u8 + 1),
        camera: view.and_then(|v| v.camera).unwrap_or(0),
    };
    let cached = STATE.with(|c| {
        let mut st = c.borrow_mut();
        if st.preview.key == Some(key) {
            return Some((st.preview.texture.clone(), st.preview.size, st.preview.failed.clone()));
        }
        let result = match preview {
            PreviewTarget::Composition(item) => filmcraft_engine::compositing::preview_composition_rgba8_view(
                &app.session,
                filmcraft_project::ItemId(item),
                filmcraft_time::Tick(local_ticks),
                max_w,
                max_h,
                view,
            ),
            PreviewTarget::Clip(clip) => filmcraft_engine::compositing::preview_rgba8_view(
                &app.session,
                filmcraft_project::ClipId(clip),
                filmcraft_time::Tick(local_ticks),
                max_w,
                max_h,
                view,
            ),
        };
        match result {
            Ok((w, h, rgba)) => {
                let size = [w as usize, h as usize];
                let image = ColorImage::from_rgba_unmultiplied(size, &rgba);
                match st.preview.texture.as_mut() {
                    Some(tex) => tex.set(image, TextureOptions::LINEAR),
                    None => {
                        st.preview.texture = Some(ui.ctx().load_texture("compositing-preview", image, TextureOptions::LINEAR));
                    }
                }
                st.preview.size = size;
                st.preview.rgba = rgba;
                st.preview.failed = None;
                st.preview.key = Some(key);
            }
            Err(error) => {
                st.preview.failed = Some(error.to_string());
                st.preview.texture = None;
                st.preview.size = [0, 0];
                st.preview.rgba.clear();
                st.preview.key = Some(key);
            }
        }
        None
    });
    if let Some(v) = cached {
        return v;
    }
    STATE.with(|c| {
        let st = c.borrow();
        (st.preview.texture.clone(), st.preview.size, st.preview.failed.clone())
    })
}

fn draw_checkerboard(painter: &egui::Painter, inner: Rect, content: Rect) {
    painter.rect_filled(inner, 4.0, Color32::from_rgba_unmultiplied(22, 24, 30, 255));
    let cell = 12.0;
    let light = Color32::from_rgba_unmultiplied(58, 62, 72, 255);
    let start_col = ((inner.min.x - content.min.x) / cell).floor() as i64;
    let end_col = ((inner.max.x - content.min.x) / cell).ceil() as i64;
    let start_row = ((inner.min.y - content.min.y) / cell).floor() as i64;
    let end_row = ((inner.max.y - content.min.y) / cell).ceil() as i64;
    for row in start_row..end_row {
        for col in start_col..end_col {
            if (row + col).rem_euclid(2) == 0 {
                let r = Rect::from_min_size(pos2(content.min.x + col as f32 * cell, content.min.y + row as f32 * cell), vec2(cell, cell));
                painter.rect_filled(r.intersect(inner), 0.0, light);
            }
        }
    }
}

fn draw_guides(painter: &egui::Painter, inner: Rect, content: Rect, accent: Color32) {
    let guide = Color32::from_rgba_unmultiplied(255, 255, 255, 110);
    let action = content.shrink2(content.size() * 0.05);
    let title_safe = content.shrink2(content.size() * 0.10);
    painter.rect_stroke(action.intersect(inner), 0.0, egui::Stroke::new(1.0, guide), egui::StrokeKind::Inside);
    painter.rect_stroke(title_safe.intersect(inner), 0.0, egui::Stroke::new(1.0, accent), egui::StrokeKind::Inside);
    let c = content.center();
    painter.line_segment([pos2(c.x - 8.0, c.y), pos2(c.x + 8.0, c.y)], egui::Stroke::new(1.0, guide));
    painter.line_segment([pos2(c.x, c.y - 8.0), pos2(c.x, c.y + 8.0)], egui::Stroke::new(1.0, guide));
}

fn draw_layer_box(painter: &egui::Painter, hud_rect: Rect, screen: &[Pos2], b: &BoxVals, accent: Color32) {
    for i in 0..4 {
        painter.line_segment([screen[i], screen[(i + 1) % 4]], egui::Stroke::new(1.5, accent));
    }
    for c in screen {
        painter.rect_filled(Rect::from_center_size(*c, vec2(7.0, 7.0)), 1.0, accent);
    }
    let top = pos2((screen[0].x + screen[1].x) / 2.0, (screen[0].y + screen[1].y) / 2.0);
    let centre = pos2((screen[0].x + screen[2].x) / 2.0, (screen[0].y + screen[2].y) / 2.0);
    let outward = (top - centre).normalized();
    let rotate_handle = top + outward * 22.0;
    painter.line_segment([top, rotate_handle], egui::Stroke::new(1.0, accent));
    painter.circle_filled(rotate_handle, 4.5, accent);
    let width_px = b.size[0] * b.scale[0] / 100.0;
    let height_px = b.size[1] * b.scale[1] / 100.0;
    let hud = Rect::from_min_size(hud_rect.left_top() + vec2(8.0, 8.0), vec2(178.0, 20.0));
    painter.rect_filled(hud, 3.0, Color32::from_rgba_unmultiplied(10, 12, 16, 190));
    painter.text(
        hud.min + vec2(5.0, 3.0),
        egui::Align2::LEFT_TOP,
        format!("X {:.0} · Y {:.0} · {:.0}×{:.0}", b.position[0], b.position[1], width_px, height_px),
        egui::FontId::proportional(11.0),
        Color32::WHITE,
    );
}

fn comp_to_screen(content: Rect, comp_w: u32, comp_h: u32, p: [f64; 2]) -> Pos2 {
    pos2(
        content.min.x + (p[0] / f64::from(comp_w.max(1))) as f32 * content.width(),
        content.min.y + (p[1] / f64::from(comp_h.max(1))) as f32 * content.height(),
    )
}

fn screen_to_comp(content: Rect, comp_w: u32, comp_h: u32, p: Pos2) -> [f64; 2] {
    [
        f64::from(p.x - content.min.x) / f64::from(content.width().max(1.0)) * f64::from(comp_w),
        f64::from(p.y - content.min.y) / f64::from(content.height().max(1.0)) * f64::from(comp_h),
    ]
}

fn mask_tangent_list(mask: &Value, key: &str, count: usize) -> Vec<[f64; 2]> {
    let mut out: Vec<[f64; 2]> = mask[key]
        .as_array()
        .map(|a| a.iter().map(|p| p.as_array().and_then(|pair| Some([pair.first()?.as_f64()?, pair.get(1)?.as_f64()?])).unwrap_or([0.0, 0.0])).collect())
        .unwrap_or_default();
    out.resize(count, [0.0, 0.0]);
    out
}

fn mask_tangents(mask: &Value, count: usize) -> (Vec<[f64; 2]>, Vec<[f64; 2]>) {
    (mask_tangent_list(mask, "inTangents", count), mask_tangent_list(mask, "outTangents", count))
}

fn mask_feather_points(mask: &Value) -> Vec<FeatherPointEdit> {
    mask["featherPoints"]
        .as_array()
        .map(|points| {
            points
                .iter()
                .filter_map(|point| {
                    Some(FeatherPointEdit {
                        segment: point["segment"].as_u64()? as usize,
                        t: point["t"].as_f64()?.clamp(0.0, 1.0),
                        radius: point["radius"].as_f64()?,
                        tension: point["tension"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn mask_feather_points_json(points: &[FeatherPointEdit]) -> Value {
    Value::Array(points.iter().map(|point| json!({"segment": point.segment, "t": point.t, "radius": point.radius, "tension": point.tension})).collect())
}

fn mask_path_segment(mask: &Value, segment: usize, t: f64) -> Option<([f64; 2], [f64; 2])> {
    let vertices = mask_vertices(mask);
    let n = vertices.len();
    if n < 2 || segment >= if mask["closed"].as_bool().unwrap_or(true) { n } else { n - 1 } {
        return None;
    }
    let (in_tangents, out_tangents) = mask_tangents(mask, n);
    let next = (segment + 1) % n;
    let v0 = vertices[segment];
    let v1 = vertices[next];
    let out = out_tangents[segment];
    let inside = in_tangents[next];
    let p0 = v0;
    let p1 = [v0[0] + out[0], v0[1] + out[1]];
    let p2 = [v1[0] + inside[0], v1[1] + inside[1]];
    let p3 = v1;
    let t = t.clamp(0.0, 1.0);
    let u = 1.0 - t;
    let point = [
        u * u * u * p0[0] + 3.0 * u * u * t * p1[0] + 3.0 * u * t * t * p2[0] + t * t * t * p3[0],
        u * u * u * p0[1] + 3.0 * u * u * t * p1[1] + 3.0 * u * t * t * p2[1] + t * t * t * p3[1],
    ];
    let tangent = [
        3.0 * u * u * (p1[0] - p0[0]) + 6.0 * u * t * (p2[0] - p1[0]) + 3.0 * t * t * (p3[0] - p2[0]),
        3.0 * u * u * (p1[1] - p0[1]) + 6.0 * u * t * (p2[1] - p1[1]) + 3.0 * t * t * (p3[1] - p2[1]),
    ];
    Some((point, tangent))
}

fn mask_flattened_polyline(mask: &Value) -> Vec<[f64; 2]> {
    let vertices = mask_vertices(mask);
    let n = vertices.len();
    if n < 2 {
        return vertices;
    }
    let (in_tangents, out_tangents) = mask_tangents(mask, n);
    let closed = mask["closed"].as_bool().unwrap_or(true);
    let segments = if closed { n } else { n - 1 };
    let mut out = Vec::new();
    for segment in 0..segments {
        let next = (segment + 1) % n;
        let (v0, v1) = (vertices[segment], vertices[next]);
        let p1 = [v0[0] + out_tangents[segment][0], v0[1] + out_tangents[segment][1]];
        let p2 = [v1[0] + in_tangents[next][0], v1[1] + in_tangents[next][1]];
        for step in 0..16 {
            let t = step as f64 / 16.0;
            let u = 1.0 - t;
            out.push([
                u * u * u * v0[0] + 3.0 * u * u * t * p1[0] + 3.0 * u * t * t * p2[0] + t * t * t * v1[0],
                u * u * u * v0[1] + 3.0 * u * u * t * p1[1] + 3.0 * u * t * t * p2[1] + t * t * t * v1[1],
            ]);
        }
    }
    out.push(vertices[n - 1]);
    out
}

fn point_in_polygon_f64(point: [f64; 2], polygon: &[[f64; 2]]) -> bool {
    if polygon.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = polygon.len() - 1;
    for i in 0..polygon.len() {
        let (a, b) = (polygon[i], polygon[j]);
        if (a[1] > point[1]) != (b[1] > point[1]) {
            let x = (b[0] - a[0]) * (point[1] - a[1]) / (b[1] - a[1]) + a[0];
            if point[0] < x {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Path point and outward normal at a feather point (negative radius points inward).
fn feather_point_geometry(mask: &Value, polyline: &[[f64; 2]], point: &FeatherPointEdit) -> Option<([f64; 2], [f64; 2])> {
    let (base, tangent) = mask_path_segment(mask, point.segment, point.t)?;
    let length = tangent[0].hypot(tangent[1]);
    let tangent = if length > 1e-9 { [tangent[0] / length, tangent[1] / length] } else { [1.0, 0.0] };
    let mut normal = [-tangent[1], tangent[0]];
    if mask["closed"].as_bool().unwrap_or(true) && polyline.len() >= 3 {
        let probe = [base[0] + normal[0] * 0.5, base[1] + normal[1] * 0.5];
        if point_in_polygon_f64(probe, polyline) {
            normal = [-normal[0], -normal[1]];
        }
    }
    Some((base, normal))
}

fn nearest_mask_path_point(mask: &Value, pointer: [f64; 2]) -> Option<(usize, f64)> {
    let vertices = mask_vertices(mask);
    let n = vertices.len();
    if n < 2 {
        return None;
    }
    let closed = mask["closed"].as_bool().unwrap_or(true);
    let segments = if closed { n } else { n - 1 };
    let (in_tangents, out_tangents) = mask_tangents(mask, n);
    let mut best: Option<(usize, f64, f64)> = None;
    for segment in 0..segments {
        let next = (segment + 1) % n;
        let (v0, v1) = (vertices[segment], vertices[next]);
        let p0 = v0;
        let p1 = [v0[0] + out_tangents[segment][0], v0[1] + out_tangents[segment][1]];
        let p2 = [v1[0] + in_tangents[next][0], v1[1] + in_tangents[next][1]];
        let p3 = v1;
        let at = |t: f64| -> ([f64; 2], f64) {
            let u = 1.0 - t;
            let point = [
                u * u * u * p0[0] + 3.0 * u * u * t * p1[0] + 3.0 * u * t * t * p2[0] + t * t * t * p3[0],
                u * u * u * p0[1] + 3.0 * u * u * t * p1[1] + 3.0 * u * t * t * p2[1] + t * t * t * p3[1],
            ];
            (point, (point[0] - pointer[0]).powi(2) + (point[1] - pointer[1]).powi(2))
        };
        let mut best_t = 0.0;
        let mut best_d = f64::INFINITY;
        for step in 0..=64 {
            let t = step as f64 / 64.0;
            let (_, distance) = at(t);
            if distance < best_d {
                best_d = distance;
                best_t = t;
            }
        }
        for step in -16..=16 {
            let t = (best_t + step as f64 / 16.0 / 64.0).clamp(0.0, 1.0);
            let (_, distance) = at(t);
            if distance < best_d {
                best_d = distance;
                best_t = t;
            }
        }
        if best.is_none_or(|best| best_d < best.2) {
            best = Some((segment, best_t, best_d));
        }
    }
    best.map(|(segment, t, _)| (segment, t))
}

fn mask_vertices(mask: &Value) -> Vec<[f64; 2]> {
    mask["vertices"]
        .as_array()
        .map(|a| a.iter().filter_map(|p| Some([p.as_array()?.first()?.as_f64()?, p.as_array()?.get(1)?.as_f64()?])).collect())
        .unwrap_or_default()
}

struct MaskOverlay<'a> {
    content: Rect,
    comp_w: u32,
    comp_h: u32,
    masks: &'a [Value],
    selected_mask: Option<u64>,
    drag: Option<(u64, Vec<[f64; 2]>)>,
    tangent_drag: Option<&'a MaskTangentDrag>,
    selected_tangent: Option<(usize, TangentSide)>,
    feather_drag: Option<&'a MaskFeatherDrag>,
    selected_feather: Option<usize>,
    pen_points: &'a [[f64; 2]],
    mask_draw: Option<&'a MaskDraw>,
    target_id: u64,
}

fn draw_masks_overlay(painter: &egui::Painter, overlay: MaskOverlay<'_>, accent: Color32) {
    let MaskOverlay {
        content,
        comp_w,
        comp_h,
        masks,
        selected_mask,
        drag,
        tangent_drag,
        selected_tangent,
        feather_drag,
        selected_feather,
        pen_points,
        mask_draw,
        target_id,
    } = overlay;
    for mask in masks {
        let uid = mask["uid"].as_u64().unwrap_or(0);
        let selected = selected_mask == Some(uid);
        let color = mask["color"].as_array().filter(|a| a.len() >= 3).map_or(accent, |a| {
            Color32::from_rgba_unmultiplied(
                a[0].as_u64().unwrap_or(255) as u8,
                a[1].as_u64().unwrap_or(255) as u8,
                a[2].as_u64().unwrap_or(255) as u8,
                if selected { 255 } else { 170 },
            )
        });
        let vertices = match &drag {
            Some((drag_uid, current)) if *drag_uid == uid => current.clone(),
            _ => mask_vertices(mask),
        };
        if vertices.len() < 2 {
            continue;
        }
        let screen: Vec<Pos2> = vertices.iter().map(|&p| comp_to_screen(content, comp_w, comp_h, p)).collect();
        let width = if selected { 2.0 } else { 1.2 };
        for i in 0..screen.len() {
            let next = (i + 1) % screen.len();
            if mask["closed"].as_bool().unwrap_or(true) || i + 1 < screen.len() {
                painter.line_segment([screen[i], screen[next]], egui::Stroke::new(width, color));
            }
        }
        if selected {
            let (mut in_tangents, mut out_tangents) = mask_tangents(mask, vertices.len());
            let active_tangent = tangent_drag.filter(|drag| drag.mask_uid == uid);
            if let Some(drag) = active_tangent {
                in_tangents = drag.current_in.clone();
                out_tangents = drag.current_out.clone();
            }
            for (i, point) in screen.iter().enumerate() {
                let vertex = vertices[i];
                for (side, list) in [(TangentSide::In, &in_tangents), (TangentSide::Out, &out_tangents)] {
                    let tangent = list.get(i).copied().unwrap_or([0.0; 2]);
                    let active = active_tangent.is_some_and(|drag| drag.vertex == i && drag.side == side) || selected_tangent == Some((i, side));
                    if tangent[0].abs() <= 1e-9 && tangent[1].abs() <= 1e-9 && !active {
                        continue;
                    }
                    let handle = comp_to_screen(content, comp_w, comp_h, [vertex[0] + tangent[0], vertex[1] + tangent[1]]);
                    painter.line_segment([*point, handle], egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 180)));
                    painter.circle_filled(handle, 4.0, if active { Color32::WHITE } else { color });
                    painter.circle_stroke(handle, 4.0, egui::Stroke::new(1.0, Color32::BLACK));
                }
                let r = Rect::from_center_size(*point, vec2(8.0, 8.0));
                painter.rect_filled(r, 1.0, if drag.is_some() { Color32::WHITE } else { color });
                painter.text(r.center() + vec2(7.0, -7.0), egui::Align2::LEFT_TOP, (i + 1).to_string(), egui::FontId::proportional(9.0), Color32::WHITE);
            }
            let mut feather_points = mask_feather_points(mask);
            let active_feather = feather_drag.filter(|drag| drag.mask_uid == uid);
            if let Some(drag) = active_feather {
                feather_points = drag.current.clone();
            }
            if !feather_points.is_empty() {
                let polyline = mask_flattened_polyline(mask);
                for (index, point) in feather_points.iter().enumerate() {
                    let Some((base, normal)) = feather_point_geometry(mask, &polyline, point) else { continue };
                    let base_screen = comp_to_screen(content, comp_w, comp_h, base);
                    let handle_screen = comp_to_screen(content, comp_w, comp_h, [base[0] + normal[0] * point.radius, base[1] + normal[1] * point.radius]);
                    let active = selected_feather == Some(index) || active_feather.is_some_and(|drag| drag.index == index);
                    let line = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 150);
                    painter.line_segment([base_screen, handle_screen], egui::Stroke::new(1.0, line));
                    painter.circle_stroke(base_screen, 3.2, egui::Stroke::new(1.2, color));
                    painter.circle_filled(handle_screen, 4.2, if active { Color32::WHITE } else { color });
                    painter.circle_stroke(handle_screen, 4.2, egui::Stroke::new(1.0, Color32::BLACK));
                }
            }
        }
    }
    if !pen_points.is_empty() {
        let screen: Vec<Pos2> = pen_points.iter().map(|&p| comp_to_screen(content, comp_w, comp_h, p)).collect();
        for i in 0..screen.len() {
            if i + 1 < screen.len() {
                painter.line_segment([screen[i], screen[i + 1]], egui::Stroke::new(1.5, accent));
            }
            painter.circle_filled(screen[i], 3.5, accent);
        }
    }
    if let Some(draft) = mask_draw.filter(|d| d.target_id == target_id) {
        let center = [(draft.start[0] + draft.current[0]) / 2.0, (draft.start[1] + draft.current[1]) / 2.0];
        let size = [(draft.current[0] - draft.start[0]).abs().max(1.0), (draft.current[1] - draft.start[1]).abs().max(1.0)];
        let corners = if draft.kind == "ellipse" {
            let mut pts = Vec::new();
            for i in 0..16 {
                let a = std::f64::consts::TAU * f64::from(i) / 16.0;
                pts.push([center[0] + size[0] / 2.0 * a.cos(), center[1] + size[1] / 2.0 * a.sin()]);
            }
            pts
        } else {
            vec![
                [center[0] - size[0] / 2.0, center[1] - size[1] / 2.0],
                [center[0] + size[0] / 2.0, center[1] - size[1] / 2.0],
                [center[0] + size[0] / 2.0, center[1] + size[1] / 2.0],
                [center[0] - size[0] / 2.0, center[1] + size[1] / 2.0],
            ]
        };
        let screen: Vec<Pos2> = corners.iter().map(|&p| comp_to_screen(content, comp_w, comp_h, p)).collect();
        for i in 0..screen.len() {
            painter.line_segment([screen[i], screen[(i + 1) % screen.len()]], egui::Stroke::new(1.5, accent));
        }
    }
}

fn finish_pen_mask(app: &mut FilmcraftApp, target: &Value, layer: u64) {
    let points = STATE.with(|s| std::mem::take(&mut s.borrow_mut().pen_points));
    if points.len() < 3 {
        STATE.with(|s| s.borrow_mut().pen_points = points);
        app.ui.status = tl!("A mask path needs at least three points").to_string();
        return;
    }
    if let Some(v) = run(app, "compositing.mask.add", target_with(target, json!({"layer": layer, "kind": "path", "vertices": points, "closed": true})))
        && let Some(uid) = v["uid"].as_u64()
    {
        select_mask(app, Some(uid));
    }
    STATE.with(|s| s.borrow_mut().view.tool = CanvasTool::Select);
}

fn handle_pen_click(app: &mut FilmcraftApp, response: &egui::Response, target: &Value, layer: Option<u64>, content: Rect, comp_w: u32, comp_h: u32) {
    let Some(layer) = layer else { return };
    if !response.clicked() {
        return;
    }
    let Some(pointer) = response.interact_pointer_pos() else { return };
    let cp = screen_to_comp(content, comp_w, comp_h, pointer);
    let points = STATE.with(|s| s.borrow().pen_points.clone());
    if points.len() >= 3 {
        let first = comp_to_screen(content, comp_w, comp_h, points[0]);
        if first.distance(pointer) <= 14.0 {
            finish_pen_mask(app, target, layer);
            return;
        }
    }
    STATE.with(|s| s.borrow_mut().pen_points.push(cp));
}

struct MaskDrawCtx<'a> {
    target: &'a Value,
    target_id: u64,
    layer: Option<u64>,
    tool: CanvasTool,
    content: Rect,
    comp_w: u32,
    comp_h: u32,
}

fn handle_mask_draw(app: &mut FilmcraftApp, response: &egui::Response, ctx: MaskDrawCtx<'_>) {
    let MaskDrawCtx { target, target_id, layer, tool, content, comp_w, comp_h } = ctx;
    let kind = if tool == CanvasTool::MaskRect { "rectangle" } else { "ellipse" };
    if response.drag_started()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let cp = screen_to_comp(content, comp_w, comp_h, pointer);
        STATE.with(|s| {
            s.borrow_mut().mask_draw = layer.map(|_| MaskDraw { target_id, kind, start: cp, current: cp });
        });
    }
    if response.dragged()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let cp = screen_to_comp(content, comp_w, comp_h, pointer);
        STATE.with(|s| {
            if let Some(draft) = s.borrow_mut().mask_draw.as_mut().filter(|d| d.target_id == target_id) {
                draft.current = cp;
            }
        });
    }
    if response.drag_stopped() {
        let draft = STATE.with(|s| s.borrow_mut().mask_draw.take());
        let (Some(draft), Some(layer)) = (draft, layer) else { return };
        let size = [(draft.current[0] - draft.start[0]).abs(), (draft.current[1] - draft.start[1]).abs()];
        if size[0] < 2.0 || size[1] < 2.0 {
            return;
        }
        let center = [(draft.start[0] + draft.current[0]) / 2.0, (draft.start[1] + draft.current[1]) / 2.0];
        if let Some(v) = run(app, "compositing.mask.add", target_with(target, json!({"layer": layer, "kind": draft.kind, "center": center, "size": size})))
            && let Some(uid) = v["uid"].as_u64()
        {
            select_mask(app, Some(uid));
        }
        STATE.with(|s| s.borrow_mut().view.tool = CanvasTool::Select);
    }
}

struct MaskDragCtx<'a> {
    target: &'a Value,
    target_id: u64,
    tool: CanvasTool,
    layer: Option<u64>,
    selected_mask: Option<u64>,
    masks: &'a [Value],
    content: Rect,
    comp_w: u32,
    comp_h: u32,
}

fn handle_mask_vertex_drag(app: &mut FilmcraftApp, response: &egui::Response, ctx: MaskDragCtx<'_>) -> bool {
    let MaskDragCtx { target, target_id, tool, layer, selected_mask, masks, content, comp_w, comp_h } = ctx;
    let mut active_tangent = STATE.with(|s| s.borrow().mask_tangent_drag.clone());
    if let Some(drag) = active_tangent.as_mut().filter(|d| d.target_id == target_id) {
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let cp = screen_to_comp(content, comp_w, comp_h, pointer);
            let vertex = drag.vertices.get(drag.vertex).copied().unwrap_or([0.0, 0.0]);
            let delta = [cp[0] - vertex[0], cp[1] - vertex[1]];
            match drag.side {
                TangentSide::In => {
                    if let Some(slot) = drag.current_in.get_mut(drag.vertex) {
                        *slot = delta;
                    }
                }
                TangentSide::Out => {
                    if let Some(slot) = drag.current_out.get_mut(drag.vertex) {
                        *slot = delta;
                    }
                }
            }
            if drag.mirror {
                let opposite = [-delta[0], -delta[1]];
                match drag.side {
                    TangentSide::In => {
                        if let Some(slot) = drag.current_out.get_mut(drag.vertex) {
                            *slot = opposite;
                        }
                    }
                    TangentSide::Out => {
                        if let Some(slot) = drag.current_in.get_mut(drag.vertex) {
                            *slot = opposite;
                        }
                    }
                }
            }
            STATE.with(|s| s.borrow_mut().mask_tangent_drag = Some(drag.clone()));
        }
        if response.drag_stopped() {
            let done = STATE.with(|s| s.borrow_mut().mask_tangent_drag.take());
            if let Some(done) = done
                && done.target_id == target_id
                && (done.current_in != done.start_in || done.current_out != done.start_out)
            {
                run(
                    app,
                    "compositing.mask.set",
                    target_with(
                        target,
                        json!({
                            "layer": done.layer,
                            "uid": done.mask_uid,
                            "inTangents": done.current_in,
                            "outTangents": done.current_out,
                        }),
                    ),
                );
            }
        }
        return true;
    }
    let mut active = STATE.with(|s| s.borrow().mask_drag.clone());
    if let Some(drag) = active.as_mut().filter(|d| d.target_id == target_id) {
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let cp = screen_to_comp(content, comp_w, comp_h, pointer);
            let delta = [cp[0] - drag.start_pointer[0], cp[1] - drag.start_pointer[1]];
            let v = drag.vertices.get(drag.index).copied().unwrap_or([0.0, 0.0]);
            if let Some(slot) = drag.current.get_mut(drag.index) {
                *slot = [v[0] + delta[0], v[1] + delta[1]];
            }
            STATE.with(|s| s.borrow_mut().mask_drag = Some(drag.clone()));
        }
        if response.drag_stopped() {
            let done = STATE.with(|s| s.borrow_mut().mask_drag.take());
            if let Some(done) = done
                && done.target_id == target_id
            {
                run(app, "compositing.mask.set", target_with(target, json!({"layer": done.layer, "uid": done.mask_uid, "vertices": done.current})));
            }
        }
        return true;
    }
    if tool != CanvasTool::Select || !response.drag_started() {
        return false;
    }
    let (Some(layer), Some(mask_uid), Some(pointer)) = (layer, selected_mask, response.interact_pointer_pos()) else { return false };
    let Some(mask) = masks.iter().find(|m| m["uid"].as_u64() == Some(mask_uid)) else { return false };
    let vertices = mask_vertices(mask);
    let (in_tangents, out_tangents) = mask_tangents(mask, vertices.len());
    let mut best_handle: Option<(usize, TangentSide, f32)> = None;
    for (i, vertex) in vertices.iter().enumerate() {
        for (side, tangent) in [(TangentSide::In, in_tangents[i]), (TangentSide::Out, out_tangents[i])] {
            if tangent[0].abs() <= 1e-9 && tangent[1].abs() <= 1e-9 {
                continue;
            }
            let handle = comp_to_screen(content, comp_w, comp_h, [vertex[0] + tangent[0], vertex[1] + tangent[1]]);
            let distance = handle.distance(pointer);
            if distance <= 12.0 && best_handle.is_none_or(|best| distance < best.2) {
                best_handle = Some((i, side, distance));
            }
        }
    }
    if let Some((vertex, side, _)) = best_handle {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.selected_tangent = Some((vertex, side));
            st.selected_feather = None;
            st.mask_tangent_drag = Some(MaskTangentDrag {
                target_id,
                layer,
                mask_uid,
                vertex,
                side,
                mirror: false,
                vertices: vertices.clone(),
                start_in: in_tangents.clone(),
                start_out: out_tangents.clone(),
                current_in: in_tangents,
                current_out: out_tangents,
            });
        });
        response.request_focus();
        return true;
    }
    let hit = vertices
        .iter()
        .enumerate()
        .map(|(i, &v)| (i, comp_to_screen(content, comp_w, comp_h, v).distance(pointer)))
        .filter(|(_, d)| *d <= 12.0)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    let Some((index, _)) = hit else { return false };
    if response.ctx.input(|i| i.modifiers.alt) {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.selected_tangent = Some((index, TangentSide::Out));
            st.selected_feather = None;
            st.mask_tangent_drag = Some(MaskTangentDrag {
                target_id,
                layer,
                mask_uid,
                vertex: index,
                side: TangentSide::Out,
                mirror: true,
                vertices: vertices.clone(),
                start_in: in_tangents.clone(),
                start_out: out_tangents.clone(),
                current_in: in_tangents,
                current_out: out_tangents,
            });
        });
        response.request_focus();
        return true;
    }
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.selected_tangent = None;
        st.selected_feather = None;
        st.mask_drag = Some(MaskVertexDrag {
            target_id,
            layer,
            mask_uid,
            index,
            start_pointer: screen_to_comp(content, comp_w, comp_h, pointer),
            vertices: vertices.clone(),
            current: vertices,
        });
    });
    true
}

/// Arrow keys nudge the selected tangent handle by one composition pixel (Shift: ten),
/// matching the keyboard-editable In/Out fields in the Masks panel.
fn handle_mask_tangent_keys(
    app: &mut FilmcraftApp,
    response: &egui::Response,
    target: &Value,
    layer: Option<u64>,
    selected_mask: Option<u64>,
    masks: &[Value],
) -> bool {
    if !response.has_focus() {
        return false;
    }
    let Some((vertex, side)) = STATE.with(|s| s.borrow().selected_tangent) else { return false };
    let (left, right, up, down) = response.ctx.input(|i| {
        (i.key_pressed(egui::Key::ArrowLeft), i.key_pressed(egui::Key::ArrowRight), i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::ArrowDown))
    });
    if !left && !right && !up && !down {
        return false;
    }
    let (Some(layer), Some(mask_uid)) = (layer, selected_mask) else { return false };
    let Some(mask) = masks.iter().find(|m| m["uid"].as_u64() == Some(mask_uid)) else { return false };
    let vertices = mask_vertices(mask);
    if vertex >= vertices.len() {
        return false;
    }
    let (mut in_tangents, mut out_tangents) = mask_tangents(mask, vertices.len());
    let step = if response.ctx.input(|i| i.modifiers.shift) { 10.0 } else { 1.0 };
    let delta = [
        if left {
            -step
        } else if right {
            step
        } else {
            0.0
        },
        if up {
            -step
        } else if down {
            step
        } else {
            0.0
        },
    ];
    let list = match side {
        TangentSide::In => &mut in_tangents,
        TangentSide::Out => &mut out_tangents,
    };
    list[vertex][0] += delta[0];
    list[vertex][1] += delta[1];
    run(app, "compositing.mask.set", target_with(target, json!({"layer": layer, "uid": mask_uid, "inTangents": in_tangents, "outTangents": out_tangents})));
    true
}

struct MaskFeatherCtx<'a> {
    target: &'a Value,
    target_id: u64,
    tool: CanvasTool,
    layer: Option<u64>,
    selected_mask: Option<u64>,
    masks: &'a [Value],
    content: Rect,
    comp_w: u32,
    comp_h: u32,
}

fn handle_mask_feather_drag(app: &mut FilmcraftApp, response: &egui::Response, ctx: MaskFeatherCtx<'_>) -> bool {
    let MaskFeatherCtx { target, target_id, tool, layer, selected_mask, masks, content, comp_w, comp_h } = ctx;
    let mut active = STATE.with(|s| s.borrow().mask_feather_drag.clone());
    if let Some(drag) = active.as_mut().filter(|d| d.target_id == target_id) {
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let cp = screen_to_comp(content, comp_w, comp_h, pointer);
            if let Some(mask) = masks.iter().find(|mask| mask["uid"].as_u64() == Some(drag.mask_uid)) {
                match drag.mode {
                    FeatherDragMode::Radius => {
                        let polyline = mask_flattened_polyline(mask);
                        if let Some(point) = drag.current.get(drag.index).copied()
                            && let Some((base, normal)) = feather_point_geometry(mask, &polyline, &point)
                        {
                            let delta = [cp[0] - base[0], cp[1] - base[1]];
                            let radius = delta[0] * normal[0] + delta[1] * normal[1];
                            let limit = f64::from(comp_w.max(comp_h).max(1)) * 4.0;
                            if radius.is_finite()
                                && let Some(slot) = drag.current.get_mut(drag.index)
                            {
                                slot.radius = radius.clamp(-limit, limit);
                            }
                        }
                    }
                    FeatherDragMode::Point => {
                        if let Some((segment, t)) = nearest_mask_path_point(mask, cp)
                            && let Some(slot) = drag.current.get_mut(drag.index)
                        {
                            slot.segment = segment;
                            slot.t = t;
                        }
                    }
                }
            }
            STATE.with(|s| s.borrow_mut().mask_feather_drag = Some(drag.clone()));
        }
        if response.drag_stopped() {
            let done = STATE.with(|s| s.borrow_mut().mask_feather_drag.take());
            if let Some(done) = done
                && done.target_id == target_id
                && done.current != done.start
            {
                run(
                    app,
                    "compositing.mask.set",
                    target_with(target, json!({"layer": done.layer, "uid": done.mask_uid, "featherPoints": mask_feather_points_json(&done.current)})),
                );
            }
        }
        return true;
    }
    if tool != CanvasTool::Select || !response.drag_started() {
        return false;
    }
    let (Some(layer), Some(mask_uid), Some(pointer)) = (layer, selected_mask, response.interact_pointer_pos()) else { return false };
    let Some(mask) = masks.iter().find(|m| m["uid"].as_u64() == Some(mask_uid)) else { return false };
    let feather_points = mask_feather_points(mask);
    if feather_points.is_empty() {
        return false;
    }
    let polyline = mask_flattened_polyline(mask);
    let mut best_radius: Option<(usize, f32)> = None;
    let mut best_point: Option<(usize, f32)> = None;
    for (index, point) in feather_points.iter().enumerate() {
        let Some((base, normal)) = feather_point_geometry(mask, &polyline, point) else { continue };
        let handle = comp_to_screen(content, comp_w, comp_h, [base[0] + normal[0] * point.radius, base[1] + normal[1] * point.radius]);
        let distance = handle.distance(pointer);
        if distance <= 10.0 && best_radius.is_none_or(|best| distance < best.1) {
            best_radius = Some((index, distance));
        }
        let base_screen = comp_to_screen(content, comp_w, comp_h, base);
        let distance = base_screen.distance(pointer);
        if distance <= 10.0 && best_point.is_none_or(|best| distance < best.1) {
            best_point = Some((index, distance));
        }
    }
    let (index, mode) = if let Some((index, _)) = best_radius {
        (index, FeatherDragMode::Radius)
    } else if let Some((index, _)) = best_point {
        (index, FeatherDragMode::Point)
    } else {
        return false;
    };
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.selected_tangent = None;
        st.selected_feather = Some(index);
        st.mask_feather_drag = Some(MaskFeatherDrag { target_id, layer, mask_uid, index, mode, start: feather_points.clone(), current: feather_points });
    });
    response.request_focus();
    true
}

/// Arrow keys change the radius of the selected feather point (Right/Up grow it, Left/Down
/// shrink it; Shift steps ten feather pixels) and keep its segment and position.
fn handle_mask_feather_keys(
    app: &mut FilmcraftApp,
    response: &egui::Response,
    target: &Value,
    layer: Option<u64>,
    selected_mask: Option<u64>,
    masks: &[Value],
) -> bool {
    if !response.has_focus() {
        return false;
    }
    let Some(index) = STATE.with(|s| s.borrow().selected_feather) else { return false };
    let (left, right, up, down) = response.ctx.input(|i| {
        (i.key_pressed(egui::Key::ArrowLeft), i.key_pressed(egui::Key::ArrowRight), i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::ArrowDown))
    });
    if !left && !right && !up && !down {
        return false;
    }
    let grow = right || up;
    let shrink = left || down;
    if grow == shrink {
        return false;
    }
    let (Some(layer), Some(mask_uid)) = (layer, selected_mask) else { return false };
    let Some(mask) = masks.iter().find(|m| m["uid"].as_u64() == Some(mask_uid)) else { return false };
    let mut points = mask_feather_points(mask);
    let Some(point) = points.get_mut(index) else { return false };
    let step = if response.ctx.input(|i| i.modifiers.shift) { 10.0 } else { 1.0 };
    point.radius = (point.radius + if grow { step } else { -step }).clamp(-4096.0, 4096.0);
    run(app, "compositing.mask.set", target_with(target, json!({"layer": layer, "uid": mask_uid, "featherPoints": mask_feather_points_json(&points)})));
    true
}

fn update_hover_info(ui: &Ui, inner: Rect, content: Rect, comp_w: u32, comp_h: u32) {
    let Some(pointer) = ui.input(|i| i.pointer.hover_pos()) else { return };
    if !inner.contains(pointer) {
        return;
    }
    let comp = screen_to_comp(content, comp_w, comp_h, pointer);
    let pixel = STATE.with(|s| {
        let st = s.borrow();
        let (w, h) = (st.preview.size[0], st.preview.size[1]);
        if w == 0 || h == 0 || content.width() <= 0.0 || content.height() <= 0.0 {
            return None;
        }
        let px = (((pointer.x - content.min.x) / content.width()) * w as f32).floor() as isize;
        let py = (((pointer.y - content.min.y) / content.height()) * h as f32).floor() as isize;
        if px < 0 || py < 0 || px >= w as isize || py >= h as isize {
            return None;
        }
        let idx = (py as usize * w + px as usize) * 4;
        st.preview.rgba.get(idx..idx + 4).map(|c| [c[0], c[1], c[2], c[3]])
    });
    STATE.with(|s| s.borrow_mut().hover = Some(HoverInfo { comp, pixel }));
}

struct ToolInput<'a> {
    target: &'a Value,
    target_id: u64,
    selected: Option<u64>,
    tool: CanvasTool,
    content: Rect,
    comp_w: u32,
    comp_h: u32,
    scale: f32,
    pan: [f32; 2],
}

fn handle_canvas_tools(app: &mut FilmcraftApp, ui: &Ui, response: &egui::Response, input: ToolInput<'_>) {
    let ToolInput { target, target_id, selected, tool, content, comp_w, comp_h, scale, pan } = input;
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.0 {
            let next = (scale * (1.0 + scroll * 0.002)).clamp(0.05, 16.0);
            STATE.with(|s| s.borrow_mut().view.zoom = Some(next));
        }
    }
    if tool == CanvasTool::Hand {
        if response.drag_started()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            STATE.with(|s| s.borrow_mut().pan_drag = Some(PanDrag { start_pointer: pointer, start_pan: pan }));
        }
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
            && let Some(drag) = STATE.with(|s| s.borrow().pan_drag.clone())
        {
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.view.pan = [drag.start_pan[0] + pointer.x - drag.start_pointer.x, drag.start_pan[1] + pointer.y - drag.start_pointer.y];
            });
        }
        if response.drag_stopped() {
            STATE.with(|s| s.borrow_mut().pan_drag = None);
        }
    } else if matches!(tool, CanvasTool::MaskRect | CanvasTool::MaskEllipse) {
        handle_mask_draw(app, response, MaskDrawCtx { target, target_id, layer: selected, tool, content, comp_w, comp_h });
    } else if tool == CanvasTool::Pen {
        handle_pen_click(app, response, target, selected, content, comp_w, comp_h);
    } else if response.clicked()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        match tool {
            CanvasTool::Zoom => {
                let next = (scale * 1.25).clamp(0.05, 16.0);
                STATE.with(|s| s.borrow_mut().view.zoom = Some(next));
            }
            CanvasTool::Text | CanvasTool::Shape => {
                let kind = if tool == CanvasTool::Text { "text" } else { "shape" };
                let cp = screen_to_comp(content, comp_w, comp_h, pointer);
                if let Some(v) = run(app, "compositing.layer.add", target_with(target, json!({"kind": kind})))
                    && let Some(id) = v["id"].as_u64()
                {
                    run(app, "compositing.layer.transform", target_with(target, json!({"layer": id, "x": cp[0], "y": cp[1]})));
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        st.selected = Some(id);
                        st.view.tool = CanvasTool::Select;
                    });
                }
            }
            _ => {}
        }
    }
}

struct PreviewArgs<'a> {
    target: &'a Value,
    preview: PreviewTarget,
    local_ticks: i64,
    comp_w: u32,
    comp_h: u32,
    selected: Option<u64>,
    selected_mask: Option<u64>,
    masks: &'a [Value],
    doc: &'a Value,
}

fn preview_area(app: &mut FilmcraftApp, ui: &mut Ui, args: PreviewArgs<'_>) {
    let PreviewArgs { target, preview, local_ticks, comp_w, comp_h, selected, selected_mask, masks, doc } = args;
    let target_id = preview.id();
    let width = ui.available_width().max(120.0);
    let ratio = f32::from(comp_h.max(1) as u16) / f32::from(comp_w.max(1) as u16);
    let height = (width * ratio).min(ui.available_height().max(140.0)).max(140.0);
    let (zoom_opt, pan, checker, guides, draft, tool) = STATE.with(|s| {
        let st = s.borrow();
        (st.view.zoom, st.view.pan, st.view.checker, st.view.guides, st.view.draft, st.view.tool)
    });
    let view = STATE.with(|s| {
        let st = s.borrow();
        if st.view_preset == ViewPreset::ActiveCamera && st.view_camera.is_none() {
            None
        } else {
            Some(ViewOverride { preset: st.view_preset, camera: st.view_camera })
        }
    });
    let (max_w, max_h) = if draft { (480, 270) } else { (960, 540) };
    let (texture, size, failed) = render_preview(app, ui, PreviewRequest { preview, local_ticks, comp_w, comp_h, max_w, max_h, view });
    let env = craft::ui::runtime::env::Env::of(ui);
    let tokens = env.tokens.tokens();
    let well = Color32::from_rgba_unmultiplied(
        tokens.color.surface.sunken.0[0],
        tokens.color.surface.sunken.0[1],
        tokens.color.surface.sunken.0[2],
        tokens.color.surface.sunken.0[3],
    );
    let accent = Color32::from_rgba_unmultiplied(
        tokens.color.accent.solid.0[0],
        tokens.color.accent.solid.0[1],
        tokens.color.accent.solid.0[2],
        tokens.color.accent.solid.0[3],
    );
    let muted =
        Color32::from_rgba_unmultiplied(tokens.color.text.muted.0[0], tokens.color.text.muted.0[1], tokens.color.text.muted.0[2], tokens.color.text.muted.0[3]);
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    crate::automation::access_region(ui, "compositing.preview", rect, tl!("Compositing preview"));
    let inner = rect.shrink(8.0);
    let painter = ui.painter_at(inner);
    painter.rect_filled(rect, 4.0, well);
    let frame_size = if size[0] > 0 && size[1] > 0 { vec2(size[0] as f32, size[1] as f32) } else { vec2(comp_w.max(1) as f32, comp_h.max(1) as f32) };
    let fit = (inner.width() / frame_size.x).min(inner.height() / frame_size.y).max(0.01);
    let scale = zoom_opt.unwrap_or(fit);
    let content = Rect::from_center_size(inner.center() + vec2(pan[0], pan[1]), frame_size * scale);
    if checker {
        draw_checkerboard(&painter, inner, content);
    }
    if let Some(tex) = texture {
        painter.image(tex.id(), content, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    } else if failed.is_some() {
        painter.text(inner.center(), egui::Align2::CENTER_CENTER, tl!("No compositing preview"), egui::FontId::proportional(12.0), muted);
    } else {
        painter.text(inner.center(), egui::Align2::CENTER_CENTER, tl!("Rendering the preview…"), egui::FontId::proportional(12.0), muted);
    }
    if guides {
        draw_guides(&painter, inner, content, accent);
    }
    let (mask_drag_view, mask_tangent_drag, selected_tangent, mask_feather_drag, selected_feather, pen_points, mask_draw) = STATE.with(|s| {
        let st = s.borrow();
        (
            st.mask_drag.as_ref().map(|d| (d.mask_uid, d.current.clone())),
            st.mask_tangent_drag.clone(),
            st.selected_tangent,
            st.mask_feather_drag.clone(),
            st.selected_feather,
            st.pen_points.clone(),
            st.mask_draw.clone(),
        )
    });
    draw_masks_overlay(
        &painter,
        MaskOverlay {
            content,
            comp_w,
            comp_h,
            masks,
            selected_mask,
            drag: mask_drag_view,
            tangent_drag: mask_tangent_drag.as_ref(),
            selected_tangent,
            feather_drag: mask_feather_drag.as_ref(),
            selected_feather,
            pen_points: &pen_points,
            mask_draw: mask_draw.as_ref(),
            target_id,
        },
        accent,
    );
    if let Some(mask) = selected_mask.and_then(|uid| masks.iter().find(|mask| mask["uid"].as_u64() == Some(uid))) {
        let vertices = mask_vertices(mask);
        let (in_tangents, out_tangents) = mask_tangents(mask, vertices.len());
        for (index, vertex) in vertices.iter().enumerate() {
            for (side, list) in [(TangentSide::In, &in_tangents), (TangentSide::Out, &out_tangents)] {
                let tangent = list.get(index).copied().unwrap_or([0.0; 2]);
                if tangent[0].abs() <= 1e-9 && tangent[1].abs() <= 1e-9 {
                    continue;
                }
                let handle = comp_to_screen(content, comp_w, comp_h, [vertex[0] + tangent[0], vertex[1] + tangent[1]]);
                let rect = Rect::from_center_size(handle, vec2(14.0, 14.0));
                let id = format!("compositing.mask.tangent.{index}.{}", side.key());
                let label = match side {
                    TangentSide::In => tlf!("Vertex {n} in tangent", n = index + 1),
                    TangentSide::Out => tlf!("Vertex {n} out tangent", n = index + 1),
                };
                crate::automation::access_region(ui, &id, rect, &label);
            }
        }
        let feather_points = mask_feather_points(mask);
        if !feather_points.is_empty() {
            let polyline = mask_flattened_polyline(mask);
            for (index, point) in feather_points.iter().enumerate() {
                let Some((base, normal)) = feather_point_geometry(mask, &polyline, point) else { continue };
                let base_rect = Rect::from_center_size(comp_to_screen(content, comp_w, comp_h, base), vec2(14.0, 14.0));
                let handle = comp_to_screen(content, comp_w, comp_h, [base[0] + normal[0] * point.radius, base[1] + normal[1] * point.radius]);
                let handle_rect = Rect::from_center_size(handle, vec2(14.0, 14.0));
                let point_label = tlf!("Feather point {n} point", n = index + 1);
                let radius_label = tlf!("Feather point {n} radius", n = index + 1);
                crate::automation::access_region(ui, &format!("compositing.mask.feather.{index}.point"), base_rect, &point_label);
                crate::automation::access_region(ui, &format!("compositing.mask.feather.{index}.handle"), handle_rect, &radius_label);
            }
        }
    }
    update_hover_info(ui, inner, content, comp_w, comp_h);
    let to_comp = |p: Pos2| -> [f64; 2] {
        [
            f64::from(p.x - content.min.x) / f64::from(content.width().max(1.0)) * f64::from(comp_w),
            f64::from(p.y - content.min.y) / f64::from(content.height().max(1.0)) * f64::from(comp_h),
        ]
    };
    let to_screen = |p: [f64; 2]| -> Pos2 {
        pos2(
            content.min.x + (p[0] / f64::from(comp_w.max(1))) as f32 * content.width(),
            content.min.y + (p[1] / f64::from(comp_h.max(1))) as f32 * content.height(),
        )
    };

    handle_canvas_tools(app, ui, &response, ToolInput { target, target_id, selected, tool, content, comp_w, comp_h, scale, pan });

    let feather_dragging =
        handle_mask_feather_drag(app, &response, MaskFeatherCtx { target, target_id, tool, layer: selected, selected_mask, masks, content, comp_w, comp_h });
    let mask_dragging = if feather_dragging {
        true
    } else {
        handle_mask_vertex_drag(app, &response, MaskDragCtx { target, target_id, tool, layer: selected, selected_mask, masks, content, comp_w, comp_h })
    };
    let _ = handle_mask_tangent_keys(app, &response, target, selected, selected_mask, masks);
    let _ = handle_mask_feather_keys(app, &response, target, selected, selected_mask, masks);
    let transform_tool = matches!(tool, CanvasTool::Select | CanvasTool::Rotate);
    let box_json = selected.and_then(|layer| filmcraft_engine::compositing::layer_box(doc, layer, filmcraft_time::Tick(local_ticks)).ok());
    let start_box = box_json.as_ref().and_then(BoxVals::from_json);
    let mut drag = STATE.with(|s| s.borrow().drag.clone());
    if let Some(d) = drag.as_mut()
        && d.clip == target_id
    {
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let cp = to_comp(pointer);
            let center = d.start.display_center();
            match d.mode {
                DragMode::Move => {
                    let delta = [cp[0] - d.start_pointer[0], cp[1] - d.start_pointer[1]];
                    d.current.position = [d.start.position[0] + delta[0], d.start.position[1] + delta[1]];
                }
                DragMode::Scale => {
                    let d0 = ((d.start_pointer[0] - center[0]).powi(2) + (d.start_pointer[1] - center[1]).powi(2)).sqrt().max(1e-3);
                    let d1 = ((cp[0] - center[0]).powi(2) + (cp[1] - center[1]).powi(2)).sqrt();
                    let factor = (d1 / d0).clamp(0.05, 20.0);
                    d.current.scale = [d.start.scale[0] * factor, d.start.scale[1] * factor];
                }
                DragMode::Rotate => {
                    let a0 = (d.start_pointer[1] - center[1]).atan2(d.start_pointer[0] - center[0]);
                    let a1 = (cp[1] - center[1]).atan2(cp[0] - center[0]);
                    d.current.rotation = d.start.rotation + (a1 - a0).to_degrees();
                }
            }
            STATE.with(|s| s.borrow_mut().drag = Some(d.clone()));
        }
        if response.drag_stopped() {
            let final_box = d.current.clone();
            let layer = d.layer;
            STATE.with(|s| s.borrow_mut().drag = None);
            run(
                app,
                "compositing.layer.transform",
                target_with(
                    target,
                    json!({
                        "layer": layer,
                        "x": final_box.position[0],
                        "y": final_box.position[1],
                        "scaleX": final_box.scale[0],
                        "scaleY": final_box.scale[1],
                        "rotation": final_box.rotation,
                    }),
                ),
            );
            drag = None;
        }
    }
    let shown_box = drag.as_ref().filter(|d| d.clip == target_id).map(|d| d.current.clone()).or_else(|| start_box.clone());
    if let Some(b) = shown_box {
        let corners = b.corners();
        let screen: Vec<Pos2> = corners.iter().map(|&p| to_screen(p)).collect();
        draw_layer_box(&painter, rect, &screen, &b, accent);
    }
    if !mask_dragging
        && transform_tool
        && response.drag_started()
        && let (Some(pointer), Some(start)) = (response.interact_pointer_pos(), start_box.clone())
    {
        let corners = start.corners();
        let screen: Vec<Pos2> = corners.iter().map(|&p| to_screen(p)).collect();
        let scale_handle = screen[2];
        let top = pos2((screen[0].x + screen[1].x) / 2.0, (screen[0].y + screen[1].y) / 2.0);
        let centre = pos2((screen[0].x + screen[2].x) / 2.0, (screen[0].y + screen[2].y) / 2.0);
        let rotate_handle = top + (top - centre).normalized() * 22.0;
        let mode = if (tool == CanvasTool::Rotate && point_in_polygon(pointer, &corners)) || pointer.distance(rotate_handle) <= 14.0 {
            Some(DragMode::Rotate)
        } else if pointer.distance(scale_handle) <= 14.0 {
            Some(DragMode::Scale)
        } else if point_in_polygon(pointer, &corners) {
            Some(DragMode::Move)
        } else {
            None
        };
        if let (Some(mode), Some(layer)) = (mode, selected) {
            STATE.with(|s| {
                s.borrow_mut().drag = Some(CanvasDrag { clip: target_id, layer, mode, start_pointer: to_comp(pointer), start: start.clone(), current: start });
            });
        }
    }
}

struct KeyStrip {
    target: Value,
    target_id: u64,
    clip_start: i64,
    local_ticks: i64,
    duration: i64,
    layer: u64,
    work_area: Option<(f64, f64)>,
    markers: Vec<Value>,
    comp_markers: Vec<Value>,
}

fn keyframe_strip(app: &mut FilmcraftApp, ui: &mut Ui, strip: KeyStrip, props: &[Value]) {
    let KeyStrip { target, target_id: clip, clip_start, local_ticks, duration, layer, work_area, markers, comp_markers } = strip;
    Text::new(tl!("Keyframes")).role(TypeRole::Heading).show(ui);
    let time_remap = props.iter().find(|p| p["path"].as_str() == Some("timeRemap"));
    let local_seconds = local_ticks as f64 / TICKS_PER_SECOND as f64;
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        Text::new(tl!("Time Remap")).shade(Shade::Muted).show(ui);
        if time_remap.is_none() {
            if Button::new(tl!("Enable Time Remap")).variant(craft::theme::Variant::GHOST).automation_key("compositing.timeRemap.enable").show(ui).clicked() {
                run(app, "compositing.timeRemap", target_with(&target, json!({"layer": layer, "enabled": true, "time": local_seconds})));
            }
        } else {
            if Button::new(tl!("Animate Time Remap")).variant(craft::theme::Variant::GHOST).automation_key("compositing.timeRemap.animate").show(ui).clicked()
                && let Some(value) = run(app, "compositing.timeRemap", target_with(&target, json!({"layer": layer, "enabled": true, "animate": true})))
                && let Some(uid) = value["property"]["uid"].as_u64()
            {
                select_key_state(uid, 0, false);
            }
            if Button::new(tl!("Freeze Frame")).variant(craft::theme::Variant::GHOST).automation_key("compositing.timeRemap.freeze").show(ui).clicked() {
                run(app, "compositing.timeRemap", target_with(&target, json!({"layer": layer, "enabled": true, "freeze": true, "time": local_seconds})));
            }
            if Button::new(tl!("Disable Time Remap")).variant(craft::theme::Variant::GHOST).automation_key("compositing.timeRemap.disable").show(ui).clicked() {
                run(app, "compositing.timeRemap", target_with(&target, json!({"layer": layer, "enabled": false})));
            }
        }
    });
    if work_area.is_some() {
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            Text::new(tl!("Work area")).shade(Shade::Muted).show(ui);
            if Button::new(tl!("Work area start")).variant(craft::theme::Variant::GHOST).automation_key("compositing.workArea.start").show(ui).clicked() {
                run(app, "compositing.workArea", target_with(&target, json!({"startSeconds": local_seconds})));
            }
            if Button::new(tl!("Work area end")).variant(craft::theme::Variant::GHOST).automation_key("compositing.workArea.end").show(ui).clicked() {
                run(app, "compositing.workArea", target_with(&target, json!({"endSeconds": local_seconds})));
            }
        });
    }
    let animated: Vec<&Value> = props.iter().filter(|p| p["animated"].as_bool().unwrap_or(false)).collect();
    if animated.is_empty() {
        Text::new(tl!("Key an animatable property at the playhead to see its keys here.")).shade(Shade::Muted).show(ui);
        return;
    }
    let w = ui.available_width().max(120.0);
    let label_w = (w * 0.34).clamp(90.0, 160.0);
    let bar_w = (w - label_w - 8.0).max(40.0);
    for prop in animated {
        let uid = prop["uid"].as_u64().unwrap_or(0);
        let name = prop["name"].as_str().unwrap_or("");
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(vec2(label_w, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                Text::new(name.to_string()).shade(Shade::Muted).show(ui);
            });
            let (bar, _resp) = ui.allocate_exact_size(vec2(bar_w, 18.0), Sense::hover());
            let painter = ui.painter_at(bar);
            let env = craft::ui::runtime::env::Env::of(ui);
            let tokens = env.tokens.tokens();
            let line = Color32::from_rgba_unmultiplied(
                tokens.color.line.divider.0[0],
                tokens.color.line.divider.0[1],
                tokens.color.line.divider.0[2],
                tokens.color.line.divider.0[3],
            );
            let accent = Color32::from_rgba_unmultiplied(
                tokens.color.accent.solid.0[0],
                tokens.color.accent.solid.0[1],
                tokens.color.accent.solid.0[2],
                tokens.color.accent.solid.0[3],
            );
            painter.line_segment([pos2(bar.min.x, bar.center().y), pos2(bar.max.x, bar.center().y)], egui::Stroke::new(1.0, line));
            let x_of = |ticks: i64| bar.min.x + (ticks.max(0) as f32 / duration.max(1) as f32) * bar.width();
            painter.line_segment(
                [pos2(x_of(local_ticks), bar.min.y), pos2(x_of(local_ticks), bar.max.y)],
                egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 120)),
            );
            for key in prop["keyframes"].as_array().cloned().unwrap_or_default() {
                let time = key["time"].as_i64().unwrap_or(0);
                let dragging_here = STATE.with(|s| s.borrow().key_drag.as_ref().is_some_and(|d| d.clip == clip && d.uid == uid && d.from_ticks == time));
                let shown_time = if dragging_here { STATE.with(|s| s.borrow().key_drag.as_ref().map(|d| d.current_ticks).unwrap_or(time)) } else { time };
                let x = x_of(shown_time);
                let key_rect = Rect::from_center_size(pos2(x, bar.center().y), vec2(11.0, 11.0));
                let id = ui.next_auto_id();
                ui.skip_ahead_auto_ids(1);
                let resp = ui.interact(key_rect.expand(4.0), id, Sense::click_and_drag());
                crate::automation::access_widget(&resp, &format!("compositing.keyMarker.{uid}.{time}"), tl!("Keyframe"));
                let selected_key = key_is_selected(uid, time);
                let fill = if dragging_here || resp.hovered() || selected_key { Color32::WHITE } else { accent };
                let c = key_rect.center();
                let diamond = vec![pos2(c.x, c.y - 5.0), pos2(c.x + 5.0, c.y), pos2(c.x, c.y + 5.0), pos2(c.x - 5.0, c.y)];
                painter.add(egui::Shape::convex_polygon(diamond, fill, egui::Stroke::new(1.0, Color32::BLACK)));
                if resp.clicked() {
                    select_key_state(uid, time, key_selection_additive(ui));
                    run(app, "playhead.set", json!({"time": clip_start + time}));
                } else if resp.drag_started() {
                    if !key_is_selected(uid, time) {
                        select_key_state(uid, time, false);
                    }
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        st.selected_key = Some((uid, time));
                        st.key_drag = Some(KeyDrag { clip, uid, from_ticks: time, current_ticks: time });
                    });
                } else if resp.dragged()
                    && let Some(d) = STATE.with(|s| s.borrow().key_drag.clone())
                    && d.clip == clip
                    && d.uid == uid
                    && d.from_ticks == time
                {
                    let delta = resp.drag_delta().x / bar_w.max(1.0) * duration.max(1) as f32;
                    let new_ticks = (time + delta.round() as i64).clamp(0, duration.max(1));
                    STATE.with(|s| {
                        if let Some(d) = s.borrow_mut().key_drag.as_mut() {
                            d.current_ticks = new_ticks;
                        }
                    });
                } else if resp.drag_stopped() {
                    let done = STATE.with(|s| s.borrow_mut().key_drag.take());
                    if let Some(d) = done
                        && d.uid == uid
                        && d.from_ticks == time
                        && d.current_ticks != d.from_ticks
                    {
                        run(
                            app,
                            "compositing.key.move",
                            target_with(
                                &target,
                                json!({
                                    "layer": layer,
                                    "uid": uid,
                                    "from": d.from_ticks as f64 / TICKS_PER_SECOND as f64,
                                    "to": d.current_ticks as f64 / TICKS_PER_SECOND as f64,
                                }),
                            ),
                        );
                    }
                }
            }
        });
    }
    graph_editor(
        app,
        ui,
        GraphCtx { target: &target, clip_id: clip, local_ticks, duration, layer, props, work_area, markers: &markers, comp_markers: &comp_markers },
    );
}

struct TargetCtx {
    target: Value,
    target_id: u64,
    name: String,
    clip_start: i64,
    duration: i64,
    composition_item: Option<u64>,
    clip_opt: Option<u64>,
    comp_some: bool,
    doc: Option<Value>,
    seq_size: (u32, u32),
    local_ticks: i64,
    time_seconds: f64,
    layers: Vec<Value>,
    selected: Option<u64>,
    selected_mask: Option<u64>,
    masks: Vec<Value>,
    trackers: Vec<Value>,
    exposed: Vec<Value>,
    props: Vec<Value>,
}

fn context(app: &FilmcraftApp) -> Option<TargetCtx> {
    let clip_sel = app.session.state.selection.first().copied();
    let active_id = app.session.state.active_sequence;
    let seq = app.session.active_sequence();
    let clip_info = clip_sel.and_then(|clip| {
        let seq = seq?;
        let (_, item) = seq.find_item(clip)?;
        Some((clip, item.name.clone(), item.start, item.duration))
    });
    let comp_info = active_id.and_then(|id| {
        let item = app.session.project.item(id)?;
        let q = item.as_sequence()?;
        let comp = q.composition.as_ref()?;
        Some((id, item.name.clone(), comp.duration))
    });
    let (target, target_id, name, clip_start, duration, composition_item, clip_opt, comp_some) = if let Some((clip, name, start, duration)) = clip_info {
        (json!({"clip": clip.0}), clip.0, name, start, duration, None, Some(clip.0), false)
    } else if let Some((id, name, duration)) = comp_info {
        (json!({"composition": id.0}), id.0 | (1u64 << 63), name, filmcraft_time::Tick::ZERO, duration, Some(id.0), None, true)
    } else {
        return None;
    };
    let playhead = app.session.playhead();
    let local_ticks = (playhead.0 - clip_start.0).max(0);
    let time_seconds = local_ticks as f64 / TICKS_PER_SECOND as f64;
    let doc = if let Some(item) = composition_item {
        filmcraft_engine::compositing::composition_document_for(&app.session.project, filmcraft_project::ItemId(item)).cloned()
    } else {
        clip_opt.and_then(|clip| app.session.project.compositing.get(&filmcraft_project::ClipId(clip)).cloned())
    };
    let seq_size = seq.map(|s| (s.settings.width, s.settings.height)).unwrap_or((1920, 1080));
    let layers = doc.as_ref().map(|d| filmcraft_engine::compositing::document_layers(d).unwrap_or_default()).unwrap_or_default();
    let selected = STATE.with(|s| {
        let mut st = s.borrow_mut();
        if st.selected_target != Some(target_id) {
            st.selected_target = Some(target_id);
            st.selected = None;
            st.drag = None;
            st.pan_drag = None;
            st.expression_preset_names.clear();
            st.expression_drafts.clear();
            st.selected_expression_preset = None;
        }
        if st.drag.as_ref().is_some_and(|d| d.clip != target_id || !layers.iter().any(|l| l["id"].as_u64() == Some(d.layer))) {
            st.drag = None;
        }
        if !st.selected.is_some_and(|id| layers.iter().any(|l| l["id"].as_u64() == Some(id))) {
            st.selected = layers.iter().find(|l| l["kind"] != json!("source")).or_else(|| layers.first()).and_then(|l| l["id"].as_u64());
        }
        st.selected
    });
    let props = selected.and_then(|layer| doc.as_ref().and_then(|d| filmcraft_engine::compositing::document_properties(d, layer).ok())).unwrap_or_default();
    let masks = selected.and_then(|layer| doc.as_ref().and_then(|d| filmcraft_engine::compositing::document_masks(d, layer).ok())).unwrap_or_default();
    let selected_mask = STATE.with(|s| {
        let mut st = s.borrow_mut();
        if !st.selected_mask.is_some_and(|id| masks.iter().any(|m| m["uid"].as_u64() == Some(id))) {
            st.selected_mask = masks.first().and_then(|m| m["uid"].as_u64());
        }
        st.selected_mask
    });
    let trackers = selected.and_then(|layer| doc.as_ref().and_then(|d| filmcraft_engine::compositing::document_trackers(d, layer).ok())).unwrap_or_default();
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        if !st.selected_tracker.is_some_and(|id| trackers.iter().any(|t| t["uid"].as_u64() == Some(id))) {
            st.selected_tracker = trackers.first().and_then(|t| t["uid"].as_u64());
        }
    });
    let exposed = doc.as_ref().and_then(|d| filmcraft_engine::compositing::document_exposed_controls(d).ok()).unwrap_or_default();
    Some(TargetCtx {
        target,
        target_id,
        name,
        clip_start: clip_start.0,
        duration: duration.0,
        composition_item,
        clip_opt,
        comp_some,
        doc,
        seq_size,
        local_ticks,
        time_seconds,
        layers,
        selected,
        selected_mask,
        masks,
        trackers,
        exposed,
        props,
    })
}

fn select_layer(app: &FilmcraftApp, id: Option<u64>) {
    let _ = app;
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.selected = id;
        st.selected_mask = None;
    });
}

fn select_layer_and_reveal(app: &FilmcraftApp, id: Option<u64>) {
    select_layer(app, id);
    STATE.with(|s| s.borrow_mut().timeline_reveal = id);
}

/// Select a newly added layer, bring Composition Timeline forward and scroll to its bar.
fn focus_new_layer(app: &mut FilmcraftApp, id: u64) {
    select_layer_and_reveal(app, Some(id));
    let _ = app.apply_dock(craft::behavior::dock::Action::activate(crate::dock::PanelKind::CompositingTimeline));
}

fn select_mask(app: &FilmcraftApp, id: Option<u64>) {
    let _ = app;
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.selected_mask = id;
        st.selected_tangent = None;
        st.selected_feather = None;
    });
}

fn key_is_selected(uid: u64, time: i64) -> bool {
    STATE.with(|s| {
        let st = s.borrow();
        st.selected_keys.contains(&(uid, time)) || st.selected_key == Some((uid, time))
    })
}

fn select_key_state(uid: u64, time: i64, additive: bool) {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        if additive {
            if let Some(position) = st.selected_keys.iter().position(|key| *key == (uid, time)) {
                st.selected_keys.remove(position);
                st.selected_key = st.selected_keys.last().copied();
            } else {
                st.selected_keys.push((uid, time));
                st.selected_key = Some((uid, time));
            }
        } else {
            st.selected_key = Some((uid, time));
            st.selected_keys = vec![(uid, time)];
        }
    });
}

fn key_selection_additive(ui: &Ui) -> bool {
    ui.input(|i| i.modifiers.shift || i.modifiers.command || i.modifiers.ctrl)
}

fn layer_by_id(layers: &[Value], id: u64) -> Option<&Value> {
    layers.iter().find(|l| l["id"].as_u64() == Some(id))
}

pub fn show(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    viewer(app, ui, rect);
}

fn view_selector(ui: &mut Ui, ctx: &TargetCtx) {
    let (view_preset, view_camera) = STATE.with(|s| {
        let st = s.borrow();
        (st.view_preset, st.view_camera)
    });
    let mut entries = vec![Entry::new("view:activeCamera".to_string(), tl!("Active Camera").to_string())];
    for layer in &ctx.layers {
        if layer["kind"] == json!("camera") {
            let id = layer["id"].as_u64().unwrap_or(0);
            let name = layer["name"].as_str().unwrap_or("Camera");
            entries.push(Entry::new(format!("camera:{id}"), format!("{name} · camera")));
        }
    }
    for preset in ViewPreset::ALL {
        if preset != ViewPreset::ActiveCamera {
            entries.push(Entry::new(format!("view:{}", preset.id()), crate::i18n::t(preset.label()).to_string()));
        }
    }
    let camera_still_exists = view_camera.is_some_and(|id| ctx.layers.iter().any(|l| l["id"].as_u64() == Some(id) && l["kind"] == json!("camera")));
    let current_view = match view_camera.filter(|_| camera_still_exists) {
        Some(id) => format!("camera:{id}"),
        None => format!("view:{}", view_preset.id()),
    };
    if let Some(pick) = Select::new(tl!("3D view"), Bind::given(current_view.clone()), &entries).automation_key("compositing.view3d").show(ui).value().cloned()
        && pick != current_view
    {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if let Some(id) = pick.strip_prefix("camera:").and_then(|v| v.parse::<u64>().ok()) {
                st.view_preset = ViewPreset::ActiveCamera;
                st.view_camera = Some(id);
            } else if let Some(preset) = pick.strip_prefix("view:").and_then(ViewPreset::from_id) {
                st.view_preset = preset;
                st.view_camera = None;
            }
        });
    }
}

pub fn viewer(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    let Some(ctx) = context(app) else {
        let mut child = super::padded_body(ui, rect);
        use craft::ui::contract::Show as _;
        super::empty_state(tl!("Select a clip in the Timeline or open a composition to composite its layers")).show(&mut child);
        return;
    };
    if let Some(d) = ctx.doc.as_ref()
        && filmcraft_engine::compositing::comp_size(d).ok() != Some(ctx.seq_size)
    {
        run(app, "compositing.ensure", ctx.target.clone());
        return;
    }
    let mut body = super::padded_body(ui, rect);
    Row::new().fill_width().align(craft::ui::layout::RowAlign::SpaceBetween).show(&mut body, |ui, _| {
        Text::new(tl!("Compositing")).role(TypeRole::Heading).show(ui);
        Text::new(ctx.name.clone()).shade(Shade::Muted).automation_key("compositing.clip").show(ui);
    });
    let linked = ctx
        .composition_item
        .and_then(|id| app.session.project.sequence(filmcraft_project::ItemId(id)))
        .and_then(|q| q.composition.as_deref())
        .and_then(|c| c.linked.clone());
    if let Some(link) = &linked {
        let file_name = std::path::Path::new(&link.path).file_name().and_then(|n| n.to_str()).unwrap_or(&link.path);
        let conflict = ctx.composition_item.and_then(|id| filmcraft_engine::compositing::linked_conflict(&app.session, filmcraft_project::ItemId(id)));
        Row::new().fill_width().wrap(true).show(&mut body, |ui, _| {
            Text::new(tlf!("Linked to EffectCraft project {name}", name = file_name)).automation_key("compositing.linked").show(ui);
            Text::new(link.path.clone()).shade(Shade::Muted).automation_key("compositing.linked.path").show(ui);
            if conflict.is_some() {
                Text::new(tl!("The file changed on disk and could not be reloaded.")).automation_key("compositing.linked.conflict").show(ui);
            }
            if Button::new(tl!("Reload")).automation_key("compositing.linked.reload").show(ui).clicked() {
                run(app, "composition.reloadLinked", target_with(&ctx.target, json!({})));
            }
            if Button::new(tl!("Render linked frame"))
                .tooltip(tl!("Render the current frame from the linked source or its cache, falling back to the local compositor"))
                .automation_key("compositing.linked.render")
                .show(ui)
                .clicked()
            {
                let (max_w, max_h) = STATE.with(|s| if s.borrow().view.draft { (480, 270) } else { (960, 540) });
                if let Some(result) = run(
                    app,
                    "composition.renderLinkedFrame",
                    target_with(&ctx.target, json!({"time": ctx.local_ticks, "width": max_w, "height": max_h, "quality": "proxy"})),
                ) {
                    app.ui.status = match result["source"].as_str() {
                        Some("peer") => tl!("Rendered linked frame from EffectCraft").to_string(),
                        Some("cache") => tl!("Loaded linked frame from cache").to_string(),
                        _ => tl!("Rendered linked frame with the local compositor").to_string(),
                    };
                    STATE.with(|s| s.borrow_mut().preview.key = None);
                    ui.ctx().request_repaint();
                }
            }
            if conflict.is_some() && Button::new(tl!("Keep FilmCraft Version")).automation_key("compositing.linked.keepLocal").show(ui).clicked() {
                run(app, "composition.resolveConflict", target_with(&ctx.target, json!({"action": "keepLocal"})));
            }
            if link.comps.len() > 1 {
                let current = link.active_comp.filter(|id| link.comps.iter().any(|comp| comp.id == *id)).unwrap_or(link.comps[0].id);
                let entries: Vec<Entry<u64>> = link
                    .comps
                    .iter()
                    .map(|comp| {
                        let label = if comp.name.trim().is_empty() { format!("Composition {}", comp.id) } else { comp.name.clone() };
                        Entry::new(comp.id, label).full_key(format!("compositing.linked.comp.option.{}", comp.id))
                    })
                    .collect();
                let picked =
                    Select::new(tl!("Linked composition"), Bind::given(current), &entries).automation_key("compositing.linked.comp").show(ui).value().copied();
                if let Some(comp) = picked
                    && comp != current
                    && run(app, "composition.selectLinkedComp", target_with(&ctx.target, json!({"comp": comp}))).is_some()
                {
                    STATE.with(|s| s.borrow_mut().preview.key = None);
                    ui.ctx().request_repaint();
                }
            }
            if Button::new(tl!("Unlink")).variant(craft::theme::Variant::GHOST).automation_key("compositing.linked.unlink").show(ui).clicked() {
                run(app, "composition.unlink", target_with(&ctx.target, json!({})));
            }
        });
    }
    let Some(doc_val) = ctx.doc.as_ref() else {
        Text::new(tl!("Turn the selected clip into a layer composition: the clip's picture becomes the Source layer and you can stack solids, text, shapes and adjustment layers with effects and keyframes above it."))
            .shade(Shade::Muted)
            .show(&mut body);
        if Button::new(tl!("Enable Layer Compositing")).variant(craft::theme::Variant::PRIMARY).automation_key("compositing.ensure").show(&mut body).clicked() {
            run(app, "compositing.ensure", ctx.target.clone());
        }
        return;
    };
    let tool = STATE.with(|s| s.borrow().view.tool);
    let pen_count = STATE.with(|s| s.borrow().pen_points.len());
    {
        let full_zoom = STATE.with(|s| s.borrow().view.zoom);
        Row::new().fill_width().wrap(true).show(&mut body, |ui, _| {
            if Button::new(tl!("Back")).variant(craft::theme::Variant::GHOST).automation_key("compositing.playback.back").show(ui).clicked() {
                run(app, "playhead.step", json!({"frames": -1}));
            }
            let playing = app.playback.playing;
            if Button::new(if playing { tl!("Pause") } else { tl!("Play") })
                .variant(if playing { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .automation_key("compositing.playback.play")
                .show(ui)
                .clicked()
            {
                app.toggle_play(1.0);
            }
            if Button::new(tl!("Forward")).variant(craft::theme::Variant::GHOST).automation_key("compositing.playback.forward").show(ui).clicked() {
                run(app, "playhead.step", json!({"frames": 1}));
            }
            view_selector(ui, &ctx);
            for (tool_value, label, key) in [
                (CanvasTool::Select, tl!("Select"), "compositing.tool.select"),
                (CanvasTool::Hand, tl!("Hand"), "compositing.tool.hand"),
                (CanvasTool::Zoom, tl!("Zoom"), "compositing.tool.zoom"),
                (CanvasTool::Text, tl!("Text"), "compositing.tool.text"),
                (CanvasTool::Shape, tl!("Shape"), "compositing.tool.shape"),
                (CanvasTool::Rotate, tl!("Rotate"), "compositing.tool.rotate"),
                (CanvasTool::MaskRect, tl!("Rect mask"), "compositing.tool.maskrect"),
                (CanvasTool::MaskEllipse, tl!("Ellipse mask"), "compositing.tool.maskellipse"),
                (CanvasTool::Pen, tl!("Pen"), "compositing.tool.pen"),
            ] {
                if Button::new(label)
                    .variant(if tool == tool_value { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                    .automation_key(key)
                    .show(ui)
                    .clicked()
                {
                    STATE.with(|s| s.borrow_mut().view.tool = tool_value);
                }
            }
            if pen_count > 0 {
                if Button::new(tl!("Finish mask"))
                    .variant(craft::theme::Variant::PRIMARY)
                    .enabled(pen_count >= 3)
                    .automation_key("compositing.mask.finish")
                    .show(ui)
                    .clicked()
                    && let Some(layer) = ctx.selected
                {
                    finish_pen_mask(app, &ctx.target, layer);
                }
                if Button::new(tl!("Cancel")).variant(craft::theme::Variant::GHOST).automation_key("compositing.mask.cancel").show(ui).clicked() {
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        st.pen_points.clear();
                        st.view.tool = CanvasTool::Select;
                    });
                }
            }
            for (label, zoom, key) in [(tl!("Fit"), None, "compositing.zoom.fit"), (tl!("100%"), Some(1.0), "compositing.zoom.full")] {
                let selected = match (zoom, full_zoom) {
                    (None, None) => true,
                    (Some(z), Some(current)) => (z - current).abs() < 0.001,
                    _ => false,
                };
                if Button::new(label)
                    .variant(if selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                    .automation_key(key)
                    .show(ui)
                    .clicked()
                {
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        st.view.zoom = zoom;
                        st.view.pan = [0.0, 0.0];
                    });
                }
            }
            for (label, field, key) in [
                (tl!("Checkerboard"), "checker", "compositing.view.checker"),
                (tl!("Guides"), "guides", "compositing.view.guides"),
                (tl!("Draft preview"), "draft", "compositing.view.draft"),
            ] {
                let mut on = STATE.with(|s| {
                    let st = s.borrow();
                    match field {
                        "checker" => st.view.checker,
                        "guides" => st.view.guides,
                        _ => st.view.draft,
                    }
                });
                let out = Checkbox::new(Bind::bound(&mut on)).label(label).automation_key(key).show(ui);
                if out.value().is_some() {
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        match field {
                            "checker" => st.view.checker = on,
                            "guides" => st.view.guides = on,
                            _ => st.view.draft = on,
                        }
                    });
                }
            }
            let flatten_options = flatten_panel_options(app, ui, ctx.composition_item, ctx.clip_opt);
            if ctx.comp_some {
                let secs = ctx.duration as f64 / TICKS_PER_SECOND as f64;
                if Button::new(tlf!("Composition duration {seconds} s", seconds = format!("{:.1}", secs)))
                    .automation_key("composition.duration")
                    .show(ui)
                    .clicked()
                {
                    let next = [2.0, 5.0, 10.0, 15.0].into_iter().find(|n| *n > secs + 0.001).unwrap_or(2.0);
                    run(app, "composition.set", target_with(&ctx.target, json!({"durationSeconds": next})));
                }
                if Button::new(tl!("Composition background")).automation_key("composition.background").show(ui).clicked() {
                    let colors = ["#101218", "#1B3A66", "#1E6640", "#B32633", "#F2F2F2", "#0000FF"];
                    let cur = app
                        .session
                        .project
                        .sequence(filmcraft_project::ItemId(ctx.composition_item.unwrap_or(0)))
                        .and_then(|q| q.composition.as_ref())
                        .map(|c| c.background)
                        .unwrap_or([16, 18, 24, 255]);
                    let idx = colors
                        .iter()
                        .position(|hex| {
                            let h = &hex[1..];
                            let b = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0);
                            [b(0), b(2), b(4), 255] == cur
                        })
                        .unwrap_or(colors.len() - 1);
                    run(app, "composition.set", target_with(&ctx.target, json!({"background": colors[(idx + 1) % colors.len()]})));
                }
                if Button::new(tl!("Composition settings…")).automation_key("composition.settings.open").show(ui).clicked() {
                    let ctx = ui.ctx().clone();
                    if let Err(error) = crate::menus::invoke(app, &ctx, "composition.settings", json!({})) {
                        app.ui.status = error;
                    }
                }
                if Button::new(tl!("Export composition…")).variant(craft::theme::Variant::GHOST).automation_key("composition.export.open").show(ui).clicked()
                {
                    let ctx = ui.ctx().clone();
                    if let Err(error) = crate::menus::invoke(app, &ctx, "mode.export", json!({})) {
                        app.ui.status = error;
                    }
                }
                if ctx.composition_item.is_some()
                    && Button::new(tl!("Flatten to Media")).variant(craft::theme::Variant::GHOST).automation_key("compositing.flatten").show(ui).clicked()
                    && let Some(result) = run(app, "composition.flatten", target_with(&ctx.target, flatten_options.clone()))
                {
                    let path = result["path"].as_str().unwrap_or_default();
                    let name = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path);
                    app.ui.status = tlf!("Flattening composition to {name}", name = name);
                }
            }
            if !ctx.comp_some {
                if Button::new(tl!("Flatten to Media")).variant(craft::theme::Variant::GHOST).automation_key("compositing.flatten").show(ui).clicked()
                    && let Some(result) = run(app, "compositing.flatten", target_with(&ctx.target, flatten_options.clone()))
                {
                    let path = result["path"].as_str().unwrap_or_default();
                    let name = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path);
                    app.ui.status = tlf!("Flattening clip to {name}", name = name);
                }
                if Button::new(tl!("Remove compositing")).variant(craft::theme::Variant::GHOST).automation_key("compositing.remove").show(ui).clicked() {
                    run(app, "compositing.remove", ctx.target.clone());
                }
            }
        });
    }
    let preview = if let Some(item) = ctx.composition_item {
        PreviewTarget::Composition(item)
    } else if let Some(clip) = ctx.clip_opt {
        PreviewTarget::Clip(clip)
    } else {
        return;
    };
    preview_area(
        app,
        &mut body,
        PreviewArgs {
            target: &ctx.target,
            preview,
            local_ticks: ctx.local_ticks,
            comp_w: ctx.seq_size.0,
            comp_h: ctx.seq_size.1,
            selected: ctx.selected,
            selected_mask: ctx.selected_mask,
            masks: &ctx.masks,
            doc: doc_val,
        },
    );
}

fn select_entries(layers: &[Value], selected: u64) -> Vec<Entry<u64>> {
    let mut entries = vec![Entry::new(0u64, tl!("None").to_string())];
    for layer in layers {
        let id = layer["id"].as_u64().unwrap_or(0);
        if id == selected {
            continue;
        }
        let name = layer["name"].as_str().unwrap_or("Layer");
        let kind = layer["kind"].as_str().unwrap_or("layer");
        entries.push(Entry::new(id, format!("{name} · {kind}")));
    }
    entries
}

pub fn layers(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    let Some(ctx) = context(app) else {
        let mut child = super::padded_body(ui, rect);
        use craft::ui::contract::Show as _;
        super::empty_state(tl!("Select a clip or composition to edit its layers")).show(&mut child);
        return;
    };
    let active_id = app.session.state.active_sequence;
    let mut item_entries = vec![Entry::new(0u64, tl!("Add project item…").to_string())];
    for item in app.session.project.items.values() {
        if Some(item.id) == active_id {
            continue;
        }
        let entry = match &item.kind {
            filmcraft_project::ItemKind::Sequence(seq) => {
                Some(if seq.composition.is_some() { format!("{} · composition", item.name) } else { format!("{} · sequence", item.name) })
            }
            filmcraft_project::ItemKind::Media(media) if media.info.video.is_some() => Some(format!("{} · media", item.name)),
            filmcraft_project::ItemKind::Subclip { .. } => Some(format!("{} · clip", item.name)),
            _ => None,
        };
        if let Some(label) = entry {
            item_entries.push(Entry::new(item.id.0, label));
        }
    }
    let mut body = super::padded_body(ui, rect);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            Text::new(tl!("Layers")).role(TypeRole::Heading).show(ui);
            if ctx.doc.is_none() {
                return;
            }
            for (kind, label, key) in [
                ("solid", tl!("Add solid"), "compositing.add.solid"),
                ("adjustment", tl!("Add adjustment"), "compositing.add.adjustment"),
                ("text", tl!("Add text"), "compositing.add.text"),
                ("shape", tl!("Add shape"), "compositing.add.shape"),
                ("camera", tl!("Add camera"), "compositing.add.camera"),
                ("light", tl!("Add light"), "compositing.add.light"),
                ("null", tl!("Add null"), "compositing.add.null"),
            ] {
                if Button::new(label).automation_key(key).show(ui).clicked()
                    && let Some(v) = run(app, "compositing.layer.add", target_with(&ctx.target, json!({"kind": kind})))
                    && let Some(id) = v["id"].as_u64()
                {
                    focus_new_layer(app, id);
                }
            }
            if item_entries.len() > 1
                && let Some(pick) = Select::new(tl!("Add project item"), Bind::given(0u64), &item_entries)
                    .automation_key("compositing.layer.projectItem")
                    .show(ui)
                    .value()
                    .copied()
                && pick != 0
                && let Some(v) = run(app, "compositing.layer.add", target_with(&ctx.target, json!({"kind": "item", "sourceItem": pick})))
                && let Some(id) = v["id"].as_u64()
            {
                focus_new_layer(app, id);
            }
        });
        if ctx.doc.is_none() {
            Text::new(tl!("Enable layer compositing in the Compositing panel to add layers.")).shade(Shade::Muted).show(ui);
            return;
        }
        for (index, layer) in ctx.layers.iter().enumerate() {
            let id = layer["id"].as_u64().unwrap_or(0);
            let kind = layer["kind"].as_str().unwrap_or("layer");
            let name = layer["name"].as_str().unwrap_or("Layer");
            let is_selected = ctx.selected == Some(id);
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                let label = tlf!("{name} · {kind}", name = name, kind = kind);
                if Button::new(label)
                    .variant(if is_selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                    .automation_key(format!("compositing.layer.{id}"))
                    .show(ui)
                    .clicked()
                {
                    select_layer_and_reveal(app, Some(id));
                }
                let mut visible = layer["visible"].as_bool().unwrap_or(true);
                let out = Checkbox::new(Bind::bound(&mut visible)).label(tl!("Visible")).automation_key(format!("compositing.layer.visible.{id}")).show(ui);
                if out.value().is_some() {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": id, "visible": visible})));
                }
                let mut solo = layer["solo"].as_bool().unwrap_or(false);
                let out = Checkbox::new(Bind::bound(&mut solo)).label(tl!("Solo")).automation_key(format!("compositing.layer.solo.{id}")).show(ui);
                if out.value().is_some() {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": id, "solo": solo})));
                }
                let mut locked = layer["locked"].as_bool().unwrap_or(false);
                let out = Checkbox::new(Bind::bound(&mut locked)).label(tl!("Lock")).automation_key(format!("compositing.layer.lock.{id}")).show(ui);
                if out.value().is_some() {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": id, "locked": locked})));
                }
                if !matches!(kind, "camera" | "light" | "null") {
                    let mut three_d = layer["threeD"].as_bool().unwrap_or(false);
                    let out = Checkbox::new(Bind::bound(&mut three_d)).label(tl!("3D")).automation_key(format!("compositing.layer.threeD.{id}")).show(ui);
                    if out.value().is_some() && three_d != layer["threeD"].as_bool().unwrap_or(false) {
                        run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": id, "threeD": three_d})));
                    }
                }
                if Button::new(tl!("Up"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(index > 0)
                    .automation_key(format!("compositing.layer.up.{id}"))
                    .show(ui)
                    .clicked()
                {
                    run(app, "compositing.layer.move", target_with(&ctx.target, json!({"layer": id, "to": index - 1})));
                }
                if Button::new(tl!("Down"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(index + 1 < ctx.layers.len())
                    .automation_key(format!("compositing.layer.down.{id}"))
                    .show(ui)
                    .clicked()
                {
                    run(app, "compositing.layer.move", target_with(&ctx.target, json!({"layer": id, "to": index + 1})));
                }
                if Button::new(tl!("Duplicate"))
                    .variant(craft::theme::Variant::GHOST)
                    .automation_key(format!("compositing.layer.duplicate.{id}"))
                    .show(ui)
                    .clicked()
                    && let Some(v) = run(app, "compositing.layer.duplicate", target_with(&ctx.target, json!({"layer": id})))
                    && let Some(copy) = v["id"].as_u64()
                {
                    focus_new_layer(app, copy);
                }
                if let Some(source_item) = layer["sourceItem"].as_u64()
                    && Button::new(tl!("Open source"))
                        .variant(craft::theme::Variant::GHOST)
                        .automation_key(format!("compositing.layer.open.{id}"))
                        .show(ui)
                        .clicked()
                {
                    let item = filmcraft_project::ItemId(source_item);
                    let command = if app.session.project.sequence(item).is_some_and(|q| q.composition.is_some()) { "composition.open" } else { "source.open" };
                    run(app, command, json!({"item": source_item}));
                }
                if Button::new(tl!("Remove")).variant(craft::theme::Variant::GHOST).automation_key(format!("compositing.layer.remove.{id}")).show(ui).clicked()
                {
                    run(app, "compositing.layer.remove", target_with(&ctx.target, json!({"layer": id})));
                    select_layer(app, None);
                }
            });
        }
        if let Some(layer_id) = ctx.selected
            && let Some(layer) = layer_by_id(&ctx.layers, layer_id)
        {
            Divider::horizontal().show(ui);
            let layer_name = layer["name"].as_str().unwrap_or("Layer").to_string();
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                let out = TextField::new(tl!("Layer name"), Bind::given(layer_name.clone()).policy(EditPolicy::OnCommit))
                    .automation_key("compositing.layer.name")
                    .show(ui);
                if let Some(name) = out.events.committed() {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "name": name})));
                }
                let current_blend = layer["blend"].as_str().unwrap_or("Normal").to_string();
                let blend_entries: Vec<Entry<String>> = BLEND_MODES.iter().map(|name| Entry::new((*name).to_string(), (*name).to_string())).collect();
                if let Some(pick) = Select::new(tl!("Blend mode"), Bind::given(current_blend.clone()), &blend_entries)
                    .automation_key("compositing.layer.blend")
                    .show(ui)
                    .value()
                    .cloned()
                    && pick != current_blend
                {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "blend": pick})));
                }
                let matte = layer["matte"].clone();
                let current_kind = matte["kind"].as_str().unwrap_or("None").to_string();
                let mut kind_entries = vec![Entry::new("None".to_string(), tl!("No matte").to_string())];
                kind_entries.extend(MATTE_KINDS.iter().map(|kind| Entry::new((*kind).to_string(), (*kind).to_string())));
                if let Some(pick) = Select::new(tl!("Matte"), Bind::given(current_kind.clone()), &kind_entries)
                    .automation_key("compositing.layer.matteKind")
                    .show(ui)
                    .value()
                    .cloned()
                    && pick != current_kind
                {
                    if pick == "None" {
                        run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "trackMatte": null})));
                    } else {
                        let chosen = matte["layer"].as_u64().or_else(|| {
                            ctx.layers.iter().find_map(|l| {
                                let id = l["id"].as_u64()?;
                                (id != layer_id).then_some(id)
                            })
                        });
                        if let Some(matte_layer) = chosen {
                            run(
                                app,
                                "compositing.layer.set",
                                target_with(&ctx.target, json!({"layer": layer_id, "trackMatte": {"layer": matte_layer, "kind": pick}})),
                            );
                        } else {
                            app.ui.status = tl!("Add another layer to use as a matte").to_string();
                        }
                    }
                }
                let current_matte_layer = matte["layer"].as_u64().unwrap_or(0);
                let entries = select_entries(&ctx.layers, layer_id);
                if let Some(pick) = Select::new(tl!("Matte layer"), Bind::given(current_matte_layer), &entries)
                    .automation_key("compositing.layer.matteLayer")
                    .show(ui)
                    .value()
                    .copied()
                    && pick != current_matte_layer
                {
                    if pick == 0 {
                        run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "trackMatte": null})));
                    } else {
                        let kind = if current_kind == "None" { "Alpha Matte" } else { current_kind.as_str() };
                        run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "trackMatte": {"layer": pick, "kind": kind}})));
                    }
                }
                let current_parent = layer["parent"].as_u64().unwrap_or(0);
                let entries = select_entries(&ctx.layers, layer_id);
                if let Some(pick) =
                    Select::new(tl!("Parent"), Bind::given(current_parent), &entries).automation_key("compositing.layer.parent").show(ui).value().copied()
                    && pick != current_parent
                {
                    let parent = if pick == 0 { Value::Null } else { json!(pick) };
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "parent": parent})));
                }
                for (label, key, field, ticks) in [
                    (tl!("In point"), "compositing.layer.inPoint", "inPoint", layer["inPoint"].as_i64().unwrap_or(0)),
                    (tl!("Out point"), "compositing.layer.outPoint", "outPoint", layer["outPoint"].as_i64().unwrap_or(0)),
                    (tl!("Start time"), "compositing.layer.startTime", "startTime", layer["startTime"].as_i64().unwrap_or(0)),
                ] {
                    let secs = ticks as f64 / TICKS_PER_SECOND as f64;
                    if let Some(next) = number_commit(ui, label, key, secs)
                        && (next - secs).abs() > 1e-6
                    {
                        run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, (field): next})));
                    }
                }
                let stretch = layer["stretch"].as_f64().unwrap_or(100.0);
                if let Some(next) = number_commit(ui, tl!("Stretch %"), "compositing.layer.stretch", stretch)
                    && (next - stretch).abs() > 1e-6
                {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "stretch": next})));
                }
                let mut shy = layer["shy"].as_bool().unwrap_or(false);
                let out = Checkbox::new(Bind::bound(&mut shy)).label(tl!("Shy layer")).automation_key("compositing.layer.shy").show(ui);
                if out.value().is_some() && shy != layer["shy"].as_bool().unwrap_or(false) {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "shy": shy})));
                }
                let kind = layer["kind"].as_str().unwrap_or("layer");
                if !matches!(kind, "camera" | "light" | "null") {
                    let mut three_d = layer["threeD"].as_bool().unwrap_or(false);
                    let out = Checkbox::new(Bind::bound(&mut three_d)).label(tl!("3D layer")).automation_key("compositing.layer.threeD").show(ui);
                    if out.value().is_some() && three_d != layer["threeD"].as_bool().unwrap_or(false) {
                        run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "threeD": three_d})));
                    }
                }
                if kind == "light" {
                    let current_kind = layer["lightKind"].as_str().unwrap_or("Point").to_string();
                    let kinds = ["Point", "Spot", "Parallel", "Ambient", "Environment"];
                    let entries: Vec<Entry<String>> = kinds.iter().map(|k| Entry::new((*k).to_string(), (*k).to_string())).collect();
                    if let Some(pick) = Select::new(tl!("Light type"), Bind::given(current_kind.clone()), &entries)
                        .automation_key("compositing.layer.lightKind")
                        .show(ui)
                        .value()
                        .cloned()
                        && pick != current_kind
                    {
                        run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": layer_id, "lightKind": pick})));
                    }
                }
            });
        }
    });
}

struct PropBucket {
    key: String,
    title: String,
    effect: Option<Value>,
    props: Vec<Value>,
}

fn exposed_property_ui(ui: &mut Ui, app: &mut FilmcraftApp, target: &Value, layer_id: u64, control_id: u64, name: &str, prop: &Value) {
    let uid = prop["uid"].as_u64().unwrap_or(0);
    let current = prop["value"].clone();
    let key = format!("compositing.exposed.value.{control_id}");
    let commit = |app: &mut FilmcraftApp, value: Value| {
        run(app, "compositing.prop.set", target_with(target, json!({"layer": layer_id, "uid": uid, "value": value})));
    };
    if current.is_boolean() {
        let mut on = current.as_bool().unwrap_or(false);
        let out = Checkbox::new(Bind::bound(&mut on)).label(name.to_string()).automation_key(key).show(ui);
        if out.value().is_some() && on != current.as_bool().unwrap_or(false) {
            commit(app, json!(on));
        }
    } else if prop["ui"]["kind"] == json!("Popup")
        && let Some(options) = prop["ui"]["options"].as_array()
    {
        let current_index = current.as_u64().unwrap_or(0) as u32;
        let entries: Vec<Entry<u32>> = options.iter().enumerate().map(|(i, o)| Entry::new(i as u32, o.as_str().unwrap_or("").to_string())).collect();
        if let Some(pick) =
            Select::new(name.to_string(), Bind::given(current_index), &entries).sizing(Sizing::FillWidth).automation_key(key).show(ui).value().copied()
            && pick != current_index
        {
            commit(app, json!(pick));
        }
    } else if prop["kind"] == json!("color")
        && let Some(a) = current.as_array()
        && a.len() >= 3
    {
        let rgba = [
            a.first().and_then(Value::as_f64).unwrap_or(0.0),
            a.get(1).and_then(Value::as_f64).unwrap_or(0.0),
            a.get(2).and_then(Value::as_f64).unwrap_or(0.0),
            a.get(3).and_then(Value::as_f64).unwrap_or(1.0),
        ];
        let out = TextField::new(name.to_string(), Bind::given(rgba_hex(&rgba)).policy(EditPolicy::OnCommit)).automation_key(key).show(ui);
        if let Some(text) = out.events.committed()
            && let Some(color) = parse_hex_rgba(text)
        {
            commit(app, json!(color));
        }
    } else if let Some(number) = current.as_f64() {
        let out = NumberField::new(name.to_string(), Bind::given(Some(number))).look(FieldLook::Inline).fit(NumberFit::Value).automation_key(key).show(ui);
        if let Some(next) = out.edit.events.landed().copied().flatten()
            && (next - number).abs() > 1e-9
        {
            commit(app, json!(next));
        }
    } else {
        let out = TextField::new(name.to_string(), Bind::given(format_value(&current)).policy(EditPolicy::OnCommit)).automation_key(key).show(ui);
        if let Some(text) = out.events.committed()
            && let Some(value) = parse_committed(&current, text)
            && value != current
        {
            commit(app, value);
        }
    }
}

fn exposed_controls_panel(app: &mut FilmcraftApp, ui: &mut Ui, ctx: &TargetCtx) {
    if ctx.exposed.is_empty() {
        return;
    }
    let state_key = format!("compositing:exposed:{}", ctx.target_id);
    let mut open = !app.ui.collapsed_fx.contains(&state_key);
    Section::new(tl!("Exposed Controls")).automation_key("compositing.section.exposed").open(Bind::bound(&mut open)).show(ui, |ui, _| {
        for control in &ctx.exposed {
            let id = control["id"].as_u64().unwrap_or(0);
            let name = control["name"].as_str().unwrap_or("Control");
            let layer_id = control["layer"].as_u64().unwrap_or(0);
            let prop_uid = control["prop"].as_u64().unwrap_or(0);
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                Text::new(name.to_string()).automation_key(format!("compositing.exposed.name.{id}")).show(ui);
                if Button::new(tl!("Remove"))
                    .variant(craft::theme::Variant::GHOST)
                    .automation_key(format!("compositing.exposed.remove.{id}"))
                    .show(ui)
                    .clicked()
                {
                    run(app, "compositing.exposed.remove", target_with(&ctx.target, json!({"id": id})));
                }
            });
            let prop = if ctx.selected == Some(layer_id) {
                ctx.props.iter().find(|p| p["uid"].as_u64() == Some(prop_uid)).cloned()
            } else {
                ctx.doc
                    .as_ref()
                    .and_then(|doc| filmcraft_engine::compositing::document_properties(doc, layer_id).ok())
                    .and_then(|props| props.into_iter().find(|p| p["uid"].as_u64() == Some(prop_uid)))
            };
            if let Some(prop) = prop {
                exposed_property_ui(ui, app, &ctx.target, layer_id, id, name, &prop);
            }
        }
    });
    if open {
        app.ui.collapsed_fx.retain(|k| k != &state_key);
    } else if !app.ui.collapsed_fx.contains(&state_key) {
        app.ui.collapsed_fx.push(state_key);
    }
}

fn masks_controls(app: &mut FilmcraftApp, ui: &mut Ui, ctx: &TargetCtx) {
    let Some(layer_id) = ctx.selected else { return };
    let state_key = format!("compositing:masks:{}:{layer_id}", ctx.target_id);
    let mut open = !app.ui.collapsed_fx.contains(&state_key);
    Section::new(tl!("Masks")).automation_key(format!("compositing.section.masks.{layer_id}")).open(Bind::bound(&mut open)).show(ui, |ui, _| {
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            for (kind, label, key) in [
                ("rectangle", tl!("Add rectangle mask"), "compositing.mask.add.rectangle"),
                ("ellipse", tl!("Add ellipse mask"), "compositing.mask.add.ellipse"),
            ] {
                if Button::new(label).automation_key(key).show(ui).clicked()
                    && let Some(v) = run(app, "compositing.mask.add", target_with(&ctx.target, json!({"layer": layer_id, "kind": kind})))
                    && let Some(uid) = v["uid"].as_u64()
                {
                    select_mask(app, Some(uid));
                }
            }
        });
        for mask in &ctx.masks {
            let uid = mask["uid"].as_u64().unwrap_or(0);
            let name = mask["name"].as_str().unwrap_or("Mask");
            let is_selected = ctx.selected_mask == Some(uid);
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                if Button::new(name.to_string())
                    .variant(if is_selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                    .automation_key(format!("compositing.mask.{uid}"))
                    .show(ui)
                    .clicked()
                {
                    select_mask(app, Some(uid));
                }
                let mut enabled = mask["enabled"].as_bool().unwrap_or(true);
                let out = Checkbox::new(Bind::bound(&mut enabled)).label(tl!("Enabled")).automation_key(format!("compositing.mask.enabled.{uid}")).show(ui);
                if out.value().is_some() && enabled != mask["enabled"].as_bool().unwrap_or(true) {
                    run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "enabled": enabled})));
                }
                if Button::new(tl!("Remove")).variant(craft::theme::Variant::GHOST).automation_key(format!("compositing.mask.remove.{uid}")).show(ui).clicked()
                {
                    run(app, "compositing.mask.remove", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid})));
                    select_mask(app, None);
                }
            });
        }
        if let Some(mask) = ctx.selected_mask.and_then(|uid| ctx.masks.iter().find(|m| m["uid"].as_u64() == Some(uid))) {
            let uid = mask["uid"].as_u64().unwrap_or(0);
            let current_mode = mask["mode"].as_str().unwrap_or("Add").to_string();
            let modes = ["None", "Add", "Subtract", "Intersect", "Lighten", "Darken", "Difference"];
            let entries: Vec<Entry<String>> = modes.iter().map(|m| Entry::new((*m).to_string(), (*m).to_string())).collect();
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                if let Some(pick) =
                    Select::new(tl!("Mask mode"), Bind::given(current_mode.clone()), &entries).automation_key("compositing.mask.mode").show(ui).value().cloned()
                    && pick != current_mode
                {
                    run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "mode": pick})));
                }
                let mut inverted = mask["inverted"].as_bool().unwrap_or(false);
                let out = Checkbox::new(Bind::bound(&mut inverted)).label(tl!("Inverted")).automation_key("compositing.mask.inverted").show(ui);
                if out.value().is_some() && inverted != mask["inverted"].as_bool().unwrap_or(false) {
                    run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "inverted": inverted})));
                }
                let feather = mask["feather"].as_array().cloned().unwrap_or_default();
                let fx = feather.first().and_then(Value::as_f64).unwrap_or(0.0);
                let fy = feather.get(1).and_then(Value::as_f64).unwrap_or(0.0);
                if let Some(next) = number_commit(ui, tl!("Feather X"), "compositing.mask.feather.x", fx)
                    && (next - fx).abs() > 1e-6
                {
                    run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "feather": [next, fy]})));
                }
                if let Some(next) = number_commit(ui, tl!("Feather Y"), "compositing.mask.feather.y", fy)
                    && (next - fy).abs() > 1e-6
                {
                    run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "feather": [fx, next]})));
                }
                let expansion = mask["expansion"].as_f64().unwrap_or(0.0);
                if let Some(next) = number_commit(ui, tl!("Expansion"), "compositing.mask.expansion", expansion)
                    && (next - expansion).abs() > 1e-6
                {
                    run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "expansion": next})));
                }
                let opacity = mask["opacity"].as_f64().unwrap_or(100.0);
                if let Some(next) = number_commit(ui, tl!("Mask opacity"), "compositing.mask.opacity", opacity)
                    && (next - opacity).abs() > 1e-6
                {
                    run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "opacity": next})));
                }
            });
            let track_target = ctx
                .clip_opt
                .map(|clip| MaskTrackTarget::Clip(filmcraft_project::ClipId(clip)))
                .or_else(|| ctx.composition_item.map(|item| MaskTrackTarget::Composition(filmcraft_project::ItemId(item))));
            if track_target.is_some() {
                let (mut track_start, mut track_end, mut method) = STATE.with(|s| {
                    let st = s.borrow();
                    (st.mask_track_start.clone(), st.mask_track_end.clone(), st.mask_track_method.clone())
                });
                let running = track_target.and_then(|target| {
                    app.session
                        .compositing_mask_jobs
                        .iter()
                        .find(|pending| pending.target == target && pending.layer == layer_id && pending.mask_uid == uid)
                        .map(|pending| pending.job)
                });
                let method_entries: Vec<Entry<String>> = [
                    ("position", tl!("Position")),
                    ("positionRotation", tl!("Position & Rotation")),
                    ("positionScaleRotation", tl!("Position, Scale & Rotation")),
                ]
                .into_iter()
                .map(|(value, label)| {
                    Entry::new(value.to_string(), label.to_string()).key(value).full_key(format!("compositing.mask.track.method.option.{value}"))
                })
                .collect();
                Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                    Text::new(tl!("Track mask")).shade(Shade::Muted).show(ui);
                    if running.is_none()
                        && let Some(pick) = Select::new(tl!("Track method"), Bind::given(method.clone()), &method_entries)
                            .automation_key("compositing.mask.track.method")
                            .show(ui)
                            .value()
                            .cloned()
                        && pick != method
                    {
                        method = pick;
                    }
                    if let Some(job) = running {
                        if Button::new(tl!("Stop tracking"))
                            .variant(craft::theme::Variant::GHOST)
                            .automation_key("compositing.mask.track.stop")
                            .show(ui)
                            .clicked()
                        {
                            run(app, "jobs.cancel", json!({"job": job}));
                        }
                    } else {
                        let start_out = TextField::new(tl!("Start"), Bind::given(track_start.clone()).policy(EditPolicy::OnCommit))
                            .automation_key("compositing.mask.track.start")
                            .show(ui);
                        if let Some(text) = start_out.events.committed() {
                            track_start = text.trim().to_string();
                        }
                        let end_out = TextField::new(tl!("End"), Bind::given(track_end.clone()).policy(EditPolicy::OnCommit))
                            .automation_key("compositing.mask.track.end")
                            .show(ui);
                        if let Some(text) = end_out.events.committed() {
                            track_end = text.trim().to_string();
                        }
                        let track_params = |direction: &str| -> Value {
                            let mut params = json!({"layer": layer_id, "uid": uid, "direction": direction, "method": method});
                            if !track_start.is_empty() {
                                params["startSeconds"] = flatten_number_or_text(&track_start);
                            }
                            if !track_end.is_empty() {
                                params["endSeconds"] = flatten_number_or_text(&track_end);
                            }
                            params
                        };
                        if Button::new(tl!("Track backward"))
                            .variant(craft::theme::Variant::GHOST)
                            .automation_key("compositing.mask.track.backward")
                            .show(ui)
                            .clicked()
                            && run(app, "compositing.mask.track", target_with(&ctx.target, track_params("backward"))).is_some()
                        {
                            app.ui.status = tl!("Tracking mask in the background").to_string();
                        }
                        if Button::new(tl!("Track mask")).variant(craft::theme::Variant::GHOST).automation_key("compositing.mask.track").show(ui).clicked()
                            && run(app, "compositing.mask.track", target_with(&ctx.target, track_params("forward"))).is_some()
                        {
                            app.ui.status = tl!("Tracking mask in the background").to_string();
                        }
                    }
                });
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    st.mask_track_start = track_start;
                    st.mask_track_end = track_end;
                    st.mask_track_method = method;
                });
            }
            let vertices = mask_vertices(mask);
            for (i, point) in vertices.iter().enumerate() {
                Row::new().show(ui, |ui, _| {
                    Text::new(tlf!("Vertex {n}", n = i + 1)).shade(Shade::Muted).show(ui);
                    if let Some(x) = number_commit(ui, tl!("X"), &format!("compositing.mask.vertex.{i}.x"), point[0])
                        && (x - point[0]).abs() > 1e-6
                    {
                        let mut next = vertices.clone();
                        next[i] = [x, point[1]];
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "vertices": next})));
                    }
                    if let Some(y) = number_commit(ui, tl!("Y"), &format!("compositing.mask.vertex.{i}.y"), point[1])
                        && (y - point[1]).abs() > 1e-6
                    {
                        let mut next = vertices.clone();
                        next[i] = [point[0], y];
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "vertices": next})));
                    }
                });
                let tangent_at = |key: &str, index: usize| -> [f64; 2] {
                    mask[key]
                        .as_array()
                        .and_then(|a| a.get(index))
                        .and_then(Value::as_array)
                        .and_then(|p| Some([p.first()?.as_f64()?, p.get(1)?.as_f64()?]))
                        .unwrap_or([0.0, 0.0])
                };
                let in_all: Vec<[f64; 2]> = (0..vertices.len()).map(|k| tangent_at("inTangents", k)).collect();
                let out_all: Vec<[f64; 2]> = (0..vertices.len()).map(|k| tangent_at("outTangents", k)).collect();
                let in_t = in_all.get(i).copied().unwrap_or([0.0, 0.0]);
                let out_t = out_all.get(i).copied().unwrap_or([0.0, 0.0]);
                Row::new().show(ui, |ui, _| {
                    Text::new(tlf!("Vertex {n} tangents", n = i + 1)).shade(Shade::Muted).show(ui);
                    if let Some(x) = number_commit(ui, tl!("In X"), &format!("compositing.mask.vertex.{i}.in.x"), in_t[0])
                        && (x - in_t[0]).abs() > 1e-6
                    {
                        let mut next = in_all.clone();
                        next[i] = [x, in_t[1]];
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "inTangents": next})));
                    }
                    if let Some(y) = number_commit(ui, tl!("In Y"), &format!("compositing.mask.vertex.{i}.in.y"), in_t[1])
                        && (y - in_t[1]).abs() > 1e-6
                    {
                        let mut next = in_all.clone();
                        next[i] = [in_t[0], y];
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "inTangents": next})));
                    }
                    if let Some(x) = number_commit(ui, tl!("Out X"), &format!("compositing.mask.vertex.{i}.out.x"), out_t[0])
                        && (x - out_t[0]).abs() > 1e-6
                    {
                        let mut next = out_all.clone();
                        next[i] = [x, out_t[1]];
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "outTangents": next})));
                    }
                    if let Some(y) = number_commit(ui, tl!("Out Y"), &format!("compositing.mask.vertex.{i}.out.y"), out_t[1])
                        && (y - out_t[1]).abs() > 1e-6
                    {
                        let mut next = out_all.clone();
                        next[i] = [out_t[0], y];
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "outTangents": next})));
                    }
                });
            }
            let feather_points: Vec<Value> = mask["featherPoints"].as_array().cloned().unwrap_or_default();
            let segments = mask["segments"].as_u64().unwrap_or(1).max(1);
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                Text::new(tl!("Variable feather")).shade(Shade::Muted).show(ui);
                if Button::new(tl!("Add feather point")).variant(craft::theme::Variant::GHOST).automation_key("compositing.mask.feather.add").show(ui).clicked()
                {
                    let mut next = feather_points.clone();
                    next.push(json!({"segment": 0, "t": 0.5, "radius": 10.0, "tension": 0.0}));
                    run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "featherPoints": next})));
                }
            });
            for (i, fp) in feather_points.iter().enumerate() {
                let segment = fp["segment"].as_f64().unwrap_or(0.0);
                let t = fp["t"].as_f64().unwrap_or(0.5);
                let radius = fp["radius"].as_f64().unwrap_or(0.0);
                let tension = fp["tension"].as_f64().unwrap_or(0.0);
                Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                    Text::new(tlf!("Feather point {n}", n = i + 1)).shade(Shade::Muted).show(ui);
                    if let Some(next_val) = number_commit(ui, tl!("Segment"), &format!("compositing.mask.feather.{i}.segment"), segment)
                        && (next_val - segment).abs() > 1e-6
                    {
                        let mut next = feather_points.clone();
                        next[i]["segment"] = json!(next_val.round().clamp(0.0, (segments - 1) as f64) as u64);
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "featherPoints": next})));
                    }
                    if let Some(next_val) = number_commit(ui, tl!("T"), &format!("compositing.mask.feather.{i}.t"), t)
                        && (next_val - t).abs() > 1e-6
                    {
                        let mut next = feather_points.clone();
                        next[i]["t"] = json!(next_val.clamp(0.0, 1.0));
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "featherPoints": next})));
                    }
                    if let Some(next_val) = number_commit(ui, tl!("Radius"), &format!("compositing.mask.feather.{i}.radius"), radius)
                        && (next_val - radius).abs() > 1e-6
                    {
                        let mut next = feather_points.clone();
                        next[i]["radius"] = json!(next_val);
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "featherPoints": next})));
                    }
                    if let Some(next_val) = number_commit(ui, tl!("Tension"), &format!("compositing.mask.feather.{i}.tension"), tension)
                        && (next_val - tension).abs() > 1e-6
                    {
                        let mut next = feather_points.clone();
                        next[i]["tension"] = json!(next_val.clamp(0.0, 1.0));
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "featherPoints": next})));
                    }
                    if Button::new(tl!("Remove feather point"))
                        .variant(craft::theme::Variant::GHOST)
                        .automation_key(format!("compositing.mask.feather.remove.{i}"))
                        .show(ui)
                        .clicked()
                    {
                        let mut next = feather_points.clone();
                        next.remove(i);
                        run(app, "compositing.mask.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "featherPoints": next})));
                    }
                });
            }
        }
    });
    if open {
        app.ui.collapsed_fx.retain(|k| k != &state_key);
    } else if !app.ui.collapsed_fx.contains(&state_key) {
        app.ui.collapsed_fx.push(state_key);
    }
}

pub fn controls(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    let Some(ctx) = context(app) else {
        let mut child = super::padded_body(ui, rect);
        use craft::ui::contract::Show as _;
        super::empty_state(tl!("Select a clip or composition to edit its effect controls")).show(&mut child);
        return;
    };
    let mut body = super::padded_body(ui, rect);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
        Row::new().fill_width().align(craft::ui::layout::RowAlign::SpaceBetween).show(ui, |ui, _| {
            Text::new(tl!("Effect Controls")).role(TypeRole::Heading).show(ui);
            if let Some(layer) = ctx.selected.and_then(|id| layer_by_id(&ctx.layers, id)) {
                Text::new(layer["name"].as_str().unwrap_or("Layer").to_string()).shade(Shade::Muted).automation_key("compositing.controls.layer").show(ui);
            }
        });
        let Some(layer_id) = ctx.selected else {
            Text::new(tl!("Select a layer to edit its effects and properties.")).shade(Shade::Muted).show(ui);
            return;
        };
        let Some(layer) = layer_by_id(&ctx.layers, layer_id) else {
            return;
        };
        if ctx.doc.is_none() {
            Text::new(tl!("Enable layer compositing in the Compositing panel to edit effects.")).shade(Shade::Muted).show(ui);
            return;
        }
        let settings = ctx.doc.as_ref().and_then(|doc| filmcraft_engine::compositing::document_settings(doc).ok());
        let work_area = settings.as_ref().and_then(|settings| Some((settings["workAreaStartSeconds"].as_f64()?, settings["workAreaEndSeconds"].as_f64()?)));
        let comp_markers = settings.as_ref().and_then(|settings| settings["markers"].as_array().cloned()).unwrap_or_default();
        let markers = ctx
            .selected
            .and_then(|id| ctx.layers.iter().find(|layer| layer["id"].as_u64() == Some(id)))
            .and_then(|layer| layer["markers"].as_array().cloned())
            .unwrap_or_default();
        keyframe_strip(
            app,
            ui,
            KeyStrip {
                target: ctx.target.clone(),
                target_id: ctx.target_id,
                clip_start: ctx.clip_start,
                local_ticks: ctx.local_ticks,
                duration: ctx.duration,
                layer: layer_id,
                work_area,
                markers,
                comp_markers,
            },
            &ctx.props,
        );
        Divider::horizontal().show(ui);
        let mut query = STATE.with(|s| s.borrow().effect_query.clone());
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            let out = TextField::new(tl!("Effect id or name"), Bind::bound(&mut query))
                .placeholder(tl!("e.g. Gaussian Blur"))
                .automation_key("compositing.effect.search")
                .show(ui);
            for event in &out.events {
                if let EditEvent::Update { value, .. } | EditEvent::Set { after: value, .. } | EditEvent::Commit { after: value, .. } = event {
                    query = value.clone();
                }
            }
            if Button::new(tl!("Add effect"))
                .variant(craft::theme::Variant::PRIMARY)
                .enabled(!query.trim().is_empty())
                .automation_key("compositing.effect.add")
                .show(ui)
                .clicked()
            {
                run(app, "compositing.effect.add", target_with(&ctx.target, json!({"layer": layer_id, "effect": query.trim()})));
                query.clear();
            }
        });
        STATE.with(|s| s.borrow_mut().effect_query = query);
        Divider::horizontal().show(ui);
        exposed_controls_panel(app, ui, &ctx);
        masks_controls(app, ui, &ctx);

        let mut buckets: Vec<PropBucket> = Vec::new();
        for prop in &ctx.props {
            if prop["path"].as_str().is_some_and(|path| path.starts_with("masks/") || path.starts_with("motionTrackers/")) {
                continue;
            }
            let effect_uid = prop["effectUid"].as_u64();
            let key = match effect_uid {
                Some(uid) => format!("effect:{uid}"),
                None => format!("group:{}", prop["group"].as_str().unwrap_or("Properties")),
            };
            if let Some(bucket) = buckets.iter_mut().find(|b| b.key == key) {
                bucket.props.push(prop.clone());
            } else {
                let effect =
                    effect_uid.and_then(|uid| layer["effects"].as_array().and_then(|list| list.iter().find(|e| e["uid"].as_u64() == Some(uid)).cloned()));
                let title = effect
                    .as_ref()
                    .and_then(|e| e["name"].as_str().map(str::to_string))
                    .or_else(|| prop["group"].as_str().map(str::to_string))
                    .unwrap_or_else(|| "Properties".to_string());
                buckets.push(PropBucket { key, title, effect, props: vec![prop.clone()] });
            }
        }
        if buckets.is_empty() {
            Text::new(tl!("This layer has no editable properties.")).shade(Shade::Muted).show(ui);
        }
        let effect_count = layer["effects"].as_array().map(Vec::len).unwrap_or(0);
        for bucket in buckets {
            let state_key = format!("compositing:{}:{layer_id}:{}", ctx.target_id, bucket.key);
            let mut open = !app.ui.collapsed_fx.contains(&state_key);
            let title = if bucket.title.is_empty() { tl!("Properties").to_string() } else { bucket.title.clone() };
            let section_key = format!("compositing.section.{}.{}", layer_id, bucket.key.replace([':', '/'], "-"));
            Section::new(title).automation_key(section_key).open(Bind::bound(&mut open)).show(ui, |ui, _| {
                if let Some(effect) = &bucket.effect {
                    let uid = effect["uid"].as_u64().unwrap_or(0);
                    let effect_id = effect["id"].as_str().unwrap_or("");
                    let effect_name = effect["name"].as_str().unwrap_or(effect_id);
                    let index = effect["index"].as_u64().unwrap_or(1) as usize;
                    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                        Text::new(tlf!("{name} ({id})", name = effect_name, id = effect_id)).automation_key(format!("compositing.effect.{uid}")).show(ui);
                        let mut enabled = effect["enabled"].as_bool().unwrap_or(true);
                        let out =
                            Checkbox::new(Bind::bound(&mut enabled)).label(tl!("Enabled")).automation_key(format!("compositing.effect.enabled.{uid}")).show(ui);
                        if out.value().is_some() && enabled != effect["enabled"].as_bool().unwrap_or(true) {
                            run(app, "compositing.effect.set", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "enabled": enabled})));
                        }
                        if Button::new(tl!("Reset"))
                            .variant(craft::theme::Variant::GHOST)
                            .automation_key(format!("compositing.effect.reset.{uid}"))
                            .show(ui)
                            .clicked()
                        {
                            run(app, "compositing.effect.reset", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid})));
                        }
                        if Button::new(tl!("Up"))
                            .variant(craft::theme::Variant::GHOST)
                            .enabled(index > 1)
                            .automation_key(format!("compositing.effect.up.{uid}"))
                            .show(ui)
                            .clicked()
                        {
                            run(app, "compositing.effect.move", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "to": index - 2})));
                        }
                        if Button::new(tl!("Down"))
                            .variant(craft::theme::Variant::GHOST)
                            .enabled(index < effect_count)
                            .automation_key(format!("compositing.effect.down.{uid}"))
                            .show(ui)
                            .clicked()
                        {
                            run(app, "compositing.effect.move", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "to": index})));
                        }
                        if Button::new(tl!("Remove effect"))
                            .variant(craft::theme::Variant::GHOST)
                            .automation_key(format!("compositing.effect.remove.{uid}"))
                            .show(ui)
                            .clicked()
                        {
                            run(app, "compositing.effect.remove", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid})));
                        }
                    });
                    Divider::horizontal().show(ui);
                }
                for prop in &bucket.props {
                    property_ui(ui, app, &ctx, layer_id, prop);
                }
            });
            if open {
                app.ui.collapsed_fx.retain(|item| item != &state_key);
            } else if !app.ui.collapsed_fx.contains(&state_key) {
                app.ui.collapsed_fx.push(state_key);
            }
        }
    });
}

pub(crate) fn info_lines(app: &FilmcraftApp) -> Vec<(String, String)> {
    let hover = STATE.with(|s| s.borrow().hover);
    let Some(ctx) = context(app) else { return Vec::new() };
    let mut lines = Vec::new();
    if let Some(hover) = hover {
        lines.push((tl!("Pointer").to_string(), format!("X {:.1} · Y {:.1}", hover.comp[0], hover.comp[1])));
        if let Some([r, g, b, a]) = hover.pixel {
            lines.push((tl!("Color").to_string(), format!("#{r:02X}{g:02X}{b:02X} · A {a}")));
        }
    }
    lines.push((tl!("Dimensions").to_string(), format!("{} × {}", ctx.seq_size.0, ctx.seq_size.1)));
    lines.push((tl!("Duration").to_string(), format!("{:.2} s", ctx.duration as f64 / TICKS_PER_SECOND as f64)));
    if let Some(layer) = ctx.selected.and_then(|id| layer_by_id(&ctx.layers, id)) {
        lines.push((tl!("Layer").to_string(), layer["name"].as_str().unwrap_or("Layer").to_string()));
    }
    lines
}

fn graph_key_scalar(key: &Value, dim: usize) -> f64 {
    match key.get("value") {
        Some(Value::Array(values)) => values.get(dim).or_else(|| values.first()).and_then(Value::as_f64).unwrap_or(0.0),
        Some(value) => value.as_f64().unwrap_or(0.0),
        None => 0.0,
    }
}

fn graph_key_interp<'a>(key: &'a Value, side: &str) -> &'a str {
    key.get(side).and_then(Value::as_str).unwrap_or("Linear")
}

fn graph_segment_controls(a: &Value, b: &Value, dim: usize) -> Option<([f64; 2], [f64; 2])> {
    if graph_key_interp(a, "outInterp") == "Hold" || graph_key_interp(b, "inInterp") == "Hold" {
        return None;
    }
    let ta = a["time"].as_i64().unwrap_or(0) as f64;
    let tb = b["time"].as_i64().unwrap_or(0) as f64;
    let duration_ticks = (tb - ta).max(1.0);
    let duration_seconds = duration_ticks / TICKS_PER_SECOND as f64;
    let va = graph_key_scalar(a, dim);
    let vb = graph_key_scalar(b, dim);
    let dv = vb - va;
    let (out_speed, out_influence) =
        if graph_key_interp(a, "outInterp") == "Bezier" { key_ease_pair(a, "outEase", dim) } else { (dv / duration_seconds.max(1e-9), 1.0 / 6.0) };
    let (in_speed, in_influence) =
        if graph_key_interp(b, "inInterp") == "Bezier" { key_ease_pair(b, "inEase", dim) } else { (dv / duration_seconds.max(1e-9), 1.0 / 6.0) };
    let c1 = [ta + out_influence.clamp(0.0, 1.0) * duration_ticks, va + out_speed * out_influence.clamp(0.0, 1.0) * duration_seconds];
    let c2 = [tb - in_influence.clamp(0.0, 1.0) * duration_ticks, vb - in_speed * in_influence.clamp(0.0, 1.0) * duration_seconds];
    Some((c1, c2))
}

fn copy_selected_keys_from_props(props: &[Value]) -> Option<Vec<KeyClipboardEntry>> {
    let selected = STATE.with(|s| {
        let st = s.borrow();
        if st.selected_keys.is_empty() { st.selected_key.into_iter().collect::<Vec<_>>() } else { st.selected_keys.clone() }
    });
    if selected.is_empty() {
        return None;
    }
    let mut entries = Vec::new();
    for prop in props {
        let uid = prop["uid"].as_u64()?;
        let path = prop["path"].as_str()?.to_string();
        for key in prop["keyframes"].as_array().cloned().unwrap_or_default() {
            let time = key["time"].as_i64().unwrap_or(0);
            if !selected.contains(&(uid, time)) {
                continue;
            }
            entries.push(KeyClipboardEntry {
                path: path.clone(),
                time,
                value: key["value"].clone(),
                in_interp: key["inInterp"].as_str().unwrap_or("Linear").to_string(),
                out_interp: key["outInterp"].as_str().unwrap_or("Linear").to_string(),
                in_ease: key["inEase"].clone(),
                out_ease: key["outEase"].clone(),
            });
        }
    }
    (!entries.is_empty()).then_some(entries)
}

fn copy_keys_action(app: &mut FilmcraftApp, props: &[Value]) -> bool {
    let Some(entries) = copy_selected_keys_from_props(props) else { return false };
    let count = entries.len();
    STATE.with(|s| s.borrow_mut().key_clipboard = Some(entries));
    app.ui.status = tlf!("{n} keyframe(s) copied", n = count).to_string();
    true
}

fn paste_keys_action(app: &mut FilmcraftApp, target: &Value, layer: u64, local_ticks: i64, duration: i64) -> bool {
    let Some(entries) = STATE.with(|s| s.borrow().key_clipboard.clone()) else { return false };
    let Some(earliest) = entries.iter().map(|entry| entry.time).min() else { return false };
    let offset = local_ticks - earliest;
    let keys: Vec<Value> = entries
        .iter()
        .map(|entry| {
            json!({
                "path": entry.path,
                "time": (entry.time + offset).clamp(0, duration.max(1)),
                "value": entry.value,
                "inInterp": entry.in_interp,
                "outInterp": entry.out_interp,
                "inEase": entry.in_ease,
                "outEase": entry.out_ease,
            })
        })
        .collect();
    let count = keys.len();
    if run(app, "compositing.key.paste", target_with(target, json!({"layer": layer, "keys": keys}))).is_some() {
        app.ui.status = tlf!("{n} keyframe(s) pasted", n = count).to_string();
        true
    } else {
        false
    }
}

struct GraphCtx<'a> {
    target: &'a Value,
    clip_id: u64,
    local_ticks: i64,
    duration: i64,
    layer: u64,
    props: &'a [Value],
    work_area: Option<(f64, f64)>,
    markers: &'a [Value],
    comp_markers: &'a [Value],
}

fn delete_keys_action(app: &mut FilmcraftApp, target: &Value, layer: u64, props: &[Value]) -> bool {
    let selected = STATE.with(|s| {
        let st = s.borrow();
        if st.selected_keys.is_empty() { st.selected_key.into_iter().collect::<Vec<_>>() } else { st.selected_keys.clone() }
    });
    if selected.is_empty() {
        return false;
    }
    let mut keys = Vec::new();
    for prop in props {
        let uid = prop["uid"].as_u64().unwrap_or(0);
        for key in prop["keyframes"].as_array().cloned().unwrap_or_default() {
            let time = key["time"].as_i64().unwrap_or(0);
            if selected.contains(&(uid, time)) {
                keys.push(json!({"uid": uid, "timeTicks": time}));
            }
        }
    }
    if keys.is_empty() {
        return false;
    }
    let count = keys.len();
    if run(app, "compositing.key.removeMany", target_with(target, json!({"layer": layer, "keys": keys}))).is_some() {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.selected_key = None;
            st.selected_keys.clear();
        });
        app.ui.status = tlf!("{n} keyframe(s) deleted", n = count).to_string();
        true
    } else {
        false
    }
}

fn move_selected_keys_action(app: &mut FilmcraftApp, target: &Value, layer: u64, moves: &[(u64, i64, i64)]) -> bool {
    let entries: Vec<Value> = moves.iter().map(|(uid, from, to)| json!({"uid": uid, "fromTicks": from, "toTicks": to})).collect();
    if entries.is_empty() {
        return false;
    }
    run(app, "compositing.key.moveMany", target_with(target, json!({"layer": layer, "moves": entries}))).is_some()
}

#[derive(Clone, Copy)]
struct GraphWidgetsCtx {
    clip_id: u64,
    layer: u64,
    inner: Rect,
    duration: i64,
    accent: Color32,
    muted: Color32,
}

fn graph_work_area_ui(ui: &mut Ui, painter: &egui::Painter, ctx: GraphWidgetsCtx, work_area: Option<(f64, f64)>) {
    let GraphWidgetsCtx { clip_id, inner, duration, accent, muted, .. } = ctx;
    let x_of = |ticks: i64| inner.min.x + ticks.clamp(0, duration.max(1)) as f32 / duration.max(1) as f32 * inner.width();
    let work_area_base = work_area.map(|(start, end)| {
        let start = (start * TICKS_PER_SECOND as f64).round() as i64;
        let end = (end * TICKS_PER_SECOND as f64).round() as i64;
        (start.clamp(0, duration.max(1)), end.clamp(0, duration.max(1)))
    });
    let work_area_drag = STATE.with(|s| s.borrow().graph_work_area_drag.clone()).filter(|drag| drag.target_id == clip_id);
    let work_area_shown = work_area_drag.as_ref().map(|drag| (drag.current_start, drag.current_end)).or(work_area_base);
    if let Some((start, end)) = work_area_base {
        let (shown_start, shown_end) = work_area_shown.unwrap_or((start, end));
        let x0 = x_of(shown_start);
        let x1 = x_of(shown_end);
        painter.rect_filled(Rect::from_min_max(pos2(x0, inner.min.y), pos2(x1.max(x0 + 1.0), inner.min.y + 4.0)), 0.0, accent);
        for (edge, x, key, label) in
            [(0u8, x0, "compositing.graph.workArea.start", tl!("Work area start")), (1u8, x1, "compositing.graph.workArea.end", tl!("Work area end"))]
        {
            painter.line_segment([pos2(x, inner.min.y), pos2(x, inner.max.y)], egui::Stroke::new(1.0, muted));
            let grip = Rect::from_center_size(pos2(x, inner.min.y + 2.0), vec2(12.0, 16.0));
            let handle_response = ui.interact(grip, ui.make_persistent_id(("compositing.graph.workArea", clip_id, edge)), Sense::click_and_drag());
            crate::automation::access_widget(&handle_response, key, label);
            if handle_response.drag_started() {
                STATE.with(|s| {
                    s.borrow_mut().graph_work_area_drag = Some(GraphWorkAreaDrag {
                        target_id: clip_id,
                        edge,
                        start_ticks: start,
                        end_ticks: end,
                        current_start: start,
                        current_end: end,
                        duration,
                        inner: [inner.min.x, inner.min.y, inner.width(), inner.height()],
                    });
                });
            }
        }
    }
}

fn graph_markers_ui(ui: &mut Ui, painter: &egui::Painter, ctx: GraphWidgetsCtx, markers: &[Value], composition: bool) {
    let GraphWidgetsCtx { clip_id, layer, inner, duration, accent, .. } = ctx;
    let x_of = |ticks: i64| inner.min.x + ticks.clamp(0, duration.max(1)) as f32 / duration.max(1) as f32 * inner.width();
    let marker_drag = STATE.with(|s| s.borrow().graph_marker_drag.clone()).filter(|drag| drag.target_id == clip_id);
    for (index, marker) in markers.iter().enumerate() {
        let time = marker["time"].as_i64().unwrap_or(0);
        let shown_time = marker_drag
            .as_ref()
            .filter(|drag| drag.composition == composition && drag.layer == layer && drag.index == index)
            .map_or(time, |drag| drag.current_ticks);
        let x = x_of(shown_time);
        let selected = STATE.with(|s| {
            let st = s.borrow();
            if composition { st.selected_comp_marker == Some(index) } else { st.selected_marker == Some(index) }
        });
        let color = if selected { Color32::WHITE } else { accent };
        painter.line_segment([pos2(x, inner.min.y), pos2(x, inner.max.y)], egui::Stroke::new(1.0, color));
        let (tip, base_y, center_y) = if composition {
            (pos2(x, inner.min.y + 2.0), inner.min.y + 11.0, inner.min.y + 7.0)
        } else {
            (pos2(x, inner.max.y - 2.0), inner.max.y - 11.0, inner.max.y - 7.0)
        };
        let triangle = vec![tip, pos2(x - 5.0, base_y), pos2(x + 5.0, base_y)];
        painter.add(egui::Shape::convex_polygon(triangle, color, egui::Stroke::new(1.0, Color32::BLACK)));
        let marker_response = ui.interact(
            Rect::from_center_size(pos2(x, center_y), vec2(14.0, 16.0)),
            ui.make_persistent_id(("compositing.graph.marker", clip_id, composition, layer, index)),
            Sense::click_and_drag(),
        );
        let automation_id = if composition { format!("compositing.graph.compMarker.{index}") } else { format!("compositing.graph.marker.{index}") };
        crate::automation::access_widget(&marker_response, &automation_id, &tlf!("Marker {n}", n = index + 1));
        let marker_dragging = STATE.with(|s| s.borrow().graph_marker_drag.is_some());
        if marker_response.clicked() && !marker_dragging {
            STATE.with(|s| {
                if composition {
                    s.borrow_mut().selected_comp_marker = Some(index);
                } else {
                    s.borrow_mut().selected_marker = Some(index);
                }
            });
        }
        if marker_response.drag_started() {
            STATE.with(|s| {
                s.borrow_mut().graph_marker_drag = Some(GraphMarkerDrag {
                    target_id: clip_id,
                    layer,
                    index,
                    composition,
                    start_ticks: time,
                    current_ticks: time,
                    duration,
                    inner: [inner.min.x, inner.min.y, inner.width(), inner.height()],
                });
            });
        }
    }
}

fn graph_editor(app: &mut FilmcraftApp, ui: &mut Ui, ctx: GraphCtx<'_>) {
    let GraphCtx { target, clip_id, local_ticks, duration, layer, props, work_area, markers, comp_markers } = ctx;
    let active_uid = STATE.with(|s| {
        let st = s.borrow();
        st.selected_key.map(|(uid, _)| uid).or_else(|| st.selected_keys.last().map(|(uid, _)| *uid))
    });
    let Some(prop) = props
        .iter()
        .find(|prop| prop["animated"].as_bool().unwrap_or(false) && active_uid.is_none_or(|uid| prop["uid"].as_u64() == Some(uid)))
        .or_else(|| props.iter().find(|prop| prop["animated"].as_bool().unwrap_or(false)))
    else {
        return;
    };
    let uid = prop["uid"].as_u64().unwrap_or(0);
    let name = prop["name"].as_str().unwrap_or("");
    let local_seconds = local_ticks as f64 / TICKS_PER_SECOND as f64;
    if !STATE.with(|s| {
        let st = s.borrow();
        st.selected_key.is_some() || !st.selected_keys.is_empty()
    }) && let Some(first) = prop["keyframes"].as_array().and_then(|keys| keys.first()).and_then(|key| key["time"].as_i64())
    {
        select_key_state(uid, first, false);
    }
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        Text::new(tlf!("Graph editor — {name}", name = name)).role(TypeRole::Heading).show(ui);
        if Button::new(tl!("Copy keys")).variant(craft::theme::Variant::GHOST).automation_key("compositing.key.copy").show(ui).clicked() {
            copy_keys_action(app, props);
        }
        if Button::new(tl!("Paste keys")).variant(craft::theme::Variant::GHOST).automation_key("compositing.key.paste").show(ui).clicked() {
            paste_keys_action(app, target, layer, local_ticks, duration);
        }
        if Button::new(tl!("Delete keys")).variant(craft::theme::Variant::GHOST).automation_key("compositing.key.delete").show(ui).clicked() {
            delete_keys_action(app, target, layer, props);
        }
        if Button::new(tl!("Add marker")).variant(craft::theme::Variant::GHOST).automation_key("compositing.marker.add").show(ui).clicked()
            && let Some(value) = run(app, "compositing.marker.add", target_with(target, json!({"layer": layer, "time": local_seconds})))
            && let Some(index) = value["index"].as_u64()
        {
            STATE.with(|s| s.borrow_mut().selected_marker = Some(index as usize));
        }
        let selected_marker = STATE.with(|s| s.borrow().selected_marker);
        if Button::new(tl!("Remove marker"))
            .variant(craft::theme::Variant::GHOST)
            .enabled(selected_marker.is_some())
            .automation_key("compositing.marker.remove")
            .show(ui)
            .clicked()
            && let Some(index) = selected_marker
            && run(app, "compositing.marker.remove", target_with(target, json!({"layer": layer, "index": index}))).is_some()
        {
            STATE.with(|s| s.borrow_mut().selected_marker = None);
        }
        if Button::new(tl!("Add comp marker")).variant(craft::theme::Variant::GHOST).automation_key("compositing.compMarker.add").show(ui).clicked()
            && let Some(value) = run(app, "compositing.marker.add", target_with(target, json!({"time": local_seconds})))
            && let Some(index) = value["index"].as_u64()
        {
            STATE.with(|s| s.borrow_mut().selected_comp_marker = Some(index as usize));
        }
        let selected_comp_marker = STATE.with(|s| s.borrow().selected_comp_marker);
        if Button::new(tl!("Remove comp marker"))
            .variant(craft::theme::Variant::GHOST)
            .enabled(selected_comp_marker.is_some())
            .automation_key("compositing.compMarker.remove")
            .show(ui)
            .clicked()
            && let Some(index) = selected_comp_marker
            && run(app, "compositing.marker.remove", target_with(target, json!({"index": index}))).is_some()
        {
            STATE.with(|s| s.borrow_mut().selected_comp_marker = None);
        }
    });
    let keys = prop["keyframes"].as_array().cloned().unwrap_or_default();
    if keys.is_empty() {
        return;
    }
    let dims = key_value_dims(&keys[0]);
    let dim = STATE.with(|s| s.borrow().key_dimension).min(dims.saturating_sub(1));
    let mut value_min = f64::INFINITY;
    let mut value_max = f64::NEG_INFINITY;
    for key in &keys {
        let value = graph_key_scalar(key, dim);
        value_min = value_min.min(value);
        value_max = value_max.max(value);
    }
    if !value_min.is_finite() || !value_max.is_finite() {
        return;
    }
    if (value_max - value_min).abs() < 1e-9 {
        value_min -= 1.0;
        value_max += 1.0;
    }
    let pad = (value_max - value_min) * 0.12;
    let (value_min, value_max) = (value_min - pad, value_max + pad);
    let width = ui.available_width().max(140.0);
    let (graph, response) = ui.allocate_exact_size(vec2(width, 136.0), Sense::click_and_drag());
    crate::automation::access_region(ui, "compositing.graph", graph, tl!("Graph editor"));
    let env = craft::ui::runtime::env::Env::of(ui);
    let tokens = env.tokens.tokens();
    let accent = Color32::from_rgba_unmultiplied(
        tokens.color.accent.solid.0[0],
        tokens.color.accent.solid.0[1],
        tokens.color.accent.solid.0[2],
        tokens.color.accent.solid.0[3],
    );
    let muted =
        Color32::from_rgba_unmultiplied(tokens.color.text.muted.0[0], tokens.color.text.muted.0[1], tokens.color.text.muted.0[2], tokens.color.text.muted.0[3]);
    let line = Color32::from_rgba_unmultiplied(
        tokens.color.line.divider.0[0],
        tokens.color.line.divider.0[1],
        tokens.color.line.divider.0[2],
        tokens.color.line.divider.0[3],
    );
    let inner = graph.shrink(8.0);
    let painter = ui.painter_at(graph);
    painter.rect_filled(graph, 3.0, Color32::from_rgba_unmultiplied(0, 0, 0, 80));
    for step in 1..4 {
        let y = inner.min.y + inner.height() * step as f32 / 4.0;
        painter.line_segment([pos2(inner.min.x, y), pos2(inner.max.x, y)], egui::Stroke::new(1.0, line));
        let x = inner.min.x + inner.width() * step as f32 / 4.0;
        painter.line_segment([pos2(x, inner.min.y), pos2(x, inner.max.y)], egui::Stroke::new(1.0, line));
    }
    let x_of = |ticks: i64| inner.min.x + ticks.clamp(0, duration.max(1)) as f32 / duration.max(1) as f32 * inner.width();
    let y_of = |value: f64| inner.max.y - ((value.clamp(value_min, value_max) - value_min) / (value_max - value_min)) as f32 * inner.height();
    let point_of = |time: i64, value: f64| pos2(x_of(time), y_of(value));
    let graph_ctx = GraphWidgetsCtx { clip_id, layer, inner, duration, accent, muted };
    graph_work_area_ui(ui, &painter, graph_ctx, work_area);
    let selected_marker_count = markers.len();
    if selected_marker_count > 0 && STATE.with(|s| s.borrow().selected_marker.is_some_and(|index| index >= selected_marker_count)) {
        STATE.with(|s| s.borrow_mut().selected_marker = None);
    }
    let comp_marker_count = comp_markers.len();
    if comp_marker_count > 0 && STATE.with(|s| s.borrow().selected_comp_marker.is_some_and(|index| index >= comp_marker_count)) {
        STATE.with(|s| s.borrow_mut().selected_comp_marker = None);
    }
    painter.line_segment([pos2(x_of(local_ticks), inner.min.y), pos2(x_of(local_ticks), inner.max.y)], egui::Stroke::new(1.0, muted));
    for pair in keys.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let ta = a["time"].as_i64().unwrap_or(0);
        let tb = b["time"].as_i64().unwrap_or(0);
        let va = graph_key_scalar(a, dim);
        let vb = graph_key_scalar(b, dim);
        if let Some((c1, c2)) = graph_segment_controls(a, b, dim) {
            let (p0, p1, p2, p3) = (point_of(ta, va), point_of(c1[0] as i64, c1[1]), point_of(c2[0] as i64, c2[1]), point_of(tb, vb));
            let mut points = Vec::new();
            for step in 0..=24 {
                let t = step as f32 / 24.0;
                let u = 1.0 - t;
                let x = u * u * u * p0.x + 3.0 * u * u * t * p1.x + 3.0 * u * t * t * p2.x + t * t * t * p3.x;
                let y = u * u * u * p0.y + 3.0 * u * u * t * p1.y + 3.0 * u * t * t * p2.y + t * t * t * p3.y;
                points.push(pos2(x, y));
            }
            painter.add(egui::Shape::line(points, egui::Stroke::new(1.6, accent)));
        } else {
            let p0 = point_of(ta, va);
            let corner = point_of(tb, va);
            let p3 = point_of(tb, vb);
            painter.add(egui::Shape::line(vec![p0, corner, p3], egui::Stroke::new(1.6, accent)));
        }
    }
    let key_drag = STATE.with(|s| s.borrow().graph_key_drag.clone()).filter(|drag| drag.target_id == clip_id);
    for key in &keys {
        let time = key["time"].as_i64().unwrap_or(0);
        let value = graph_key_scalar(key, dim);
        let shown_time = key_drag
            .as_ref()
            .and_then(|drag| {
                drag.moves.iter().any(|(move_uid, from)| *move_uid == uid && *from == time).then_some((time + drag.delta_ticks).clamp(0, duration.max(1)))
            })
            .unwrap_or(time);
        let point = point_of(shown_time, value);
        let selected = key_is_selected(uid, time);
        let radius = if selected { 5.0 } else { 4.0 };
        painter.circle_filled(point, radius, if selected { Color32::WHITE } else { accent });
        painter.circle_stroke(point, radius, egui::Stroke::new(1.0, Color32::BLACK));
        let key_response = ui.interact(
            Rect::from_center_size(point, vec2(14.0, 14.0)),
            ui.make_persistent_id(("compositing.graph.key", clip_id, uid, time)),
            Sense::click_and_drag(),
        );
        crate::automation::access_widget(&key_response, &format!("compositing.graph.key.{uid}.{time}"), tl!("Keyframe"));
        let dragging = STATE.with(|s| {
            let st = s.borrow();
            st.graph_key_drag.is_some() || st.graph_marquee.is_some() || st.graph_drag.is_some()
        });
        if key_response.clicked() && !dragging {
            select_key_state(uid, time, key_selection_additive(ui));
        }
        if key_response.drag_started() {
            let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(point);
            let additive = key_selection_additive(ui);
            if !key_is_selected(uid, time) {
                select_key_state(uid, time, additive);
            }
            let selected = STATE.with(|s| {
                let st = s.borrow();
                if st.selected_keys.is_empty() { st.selected_key.into_iter().collect::<Vec<_>>() } else { st.selected_keys.clone() }
            });
            let mut moves = Vec::new();
            for prop in props {
                let Some(prop_uid) = prop["uid"].as_u64() else { continue };
                for key in prop["keyframes"].as_array().cloned().unwrap_or_default() {
                    let key_time = key["time"].as_i64().unwrap_or(0);
                    if selected.contains(&(prop_uid, key_time)) {
                        moves.push((prop_uid, key_time));
                    }
                }
            }
            if moves.is_empty() {
                moves.push((uid, time));
            }
            STATE.with(|s| {
                s.borrow_mut().graph_key_drag = Some(GraphKeyDrag { target_id: clip_id, start_x: press.x, delta_ticks: 0, duration, moves });
            });
        }
    }
    graph_markers_ui(ui, &painter, graph_ctx, markers, false);
    graph_markers_ui(ui, &painter, graph_ctx, comp_markers, true);
    let selected_keys: Vec<(u64, i64)> = STATE.with(|s| {
        let st = s.borrow();
        if st.selected_keys.is_empty() { st.selected_key.into_iter().collect() } else { st.selected_keys.clone() }
    });
    let mut handles: Vec<(TangentSide, i64, Value, Value, [f64; 2])> = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        let time = key["time"].as_i64().unwrap_or(0);
        if !selected_keys.contains(&(uid, time)) {
            continue;
        }
        if let Some(previous) = index.checked_sub(1).and_then(|i| keys.get(i))
            && let Some((c1, c2)) = graph_segment_controls(previous, key, dim)
        {
            let _ = c1;
            handles.push((TangentSide::In, time, previous.clone(), key.clone(), c2));
        }
        if let Some(next) = keys.get(index + 1)
            && let Some((c1, _)) = graph_segment_controls(key, next, dim)
        {
            handles.push((TangentSide::Out, time, key.clone(), next.clone(), c1));
        }
    }
    for (side, time, _, _, control) in &handles {
        let key_time = *time;
        let key = keys.iter().find(|key| key["time"].as_i64() == Some(key_time));
        let Some(key) = key else { continue };
        let value = graph_key_scalar(key, dim);
        let key_point = point_of(key_time, value);
        let handle_point = point_of(control[0] as i64, control[1]);
        painter.line_segment([key_point, handle_point], egui::Stroke::new(1.0, muted));
        let active = STATE.with(|s| {
            s.borrow().graph_drag.as_ref().is_some_and(|drag| drag.target_id == clip_id && drag.uid == uid && drag.time == key_time && drag.side == *side)
                || s.borrow().selected_key == Some((uid, key_time))
        });
        painter.circle_filled(handle_point, 4.5, if active { Color32::WHITE } else { accent });
        painter.circle_stroke(handle_point, 4.5, egui::Stroke::new(1.0, Color32::BLACK));
        crate::automation::access_region(
            ui,
            &format!("compositing.graph.handle.{}.{uid}.{time}", side.key()),
            Rect::from_center_size(handle_point, vec2(14.0, 14.0)),
            match side {
                TangentSide::In => tl!("In tangent handle"),
                TangentSide::Out => tl!("Out tangent handle"),
            },
        );
    }
    let marquee = STATE.with(|s| s.borrow().graph_marquee.clone()).filter(|marquee| marquee.target_id == clip_id);
    if let Some(marquee) = marquee {
        let rect = Rect::from_two_pos(pos2(marquee.start[0], marquee.start[1]), pos2(marquee.current[0], marquee.current[1]));
        painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 35));
        painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0, accent), egui::StrokeKind::Inside);
    }
    handle_graph_input(
        app,
        ui,
        &response,
        GraphInput {
            target,
            clip_id,
            layer,
            uid,
            dim,
            local_ticks,
            duration,
            props,
            keys: &keys,
            value_min,
            value_max,
            graph: [graph.min.x, graph.min.y, graph.width(), graph.height()],
            inner,
            handles: &handles,
        },
    );
    if prop["spatial"].as_bool().unwrap_or(false) && dims >= 2 {
        spatial_graph_editor(app, ui, SpatialCtx { target, clip_id, layer, uid, keys: &keys, selected_keys: &selected_keys });
    }
}

#[derive(Clone, Copy)]
struct GraphInput<'a> {
    target: &'a Value,
    clip_id: u64,
    layer: u64,
    uid: u64,
    dim: usize,
    local_ticks: i64,
    duration: i64,
    props: &'a [Value],
    keys: &'a [Value],
    value_min: f64,
    value_max: f64,
    graph: [f32; 4],
    inner: Rect,
    handles: &'a [(TangentSide, i64, Value, Value, [f64; 2])],
}

fn active_graph_key_drag(app: &mut FilmcraftApp, ui: &Ui, input: GraphInput<'_>) -> bool {
    let GraphInput { target, clip_id, layer, .. } = input;
    let Some(mut drag) = STATE.with(|s| s.borrow().graph_key_drag.clone()).filter(|drag| drag.target_id == clip_id) else {
        return false;
    };
    let (pointer, down) = ui.input(|i| (i.pointer.interact_pos().or_else(|| i.pointer.latest_pos()), i.pointer.primary_down()));
    if down && let Some(pointer) = pointer {
        drag.delta_ticks = (((pointer.x - drag.start_x) / input.inner.width().max(1.0)) * drag.duration.max(1) as f32).round() as i64;
        STATE.with(|s| s.borrow_mut().graph_key_drag = Some(drag.clone()));
    }
    if !down {
        let done = STATE.with(|s| s.borrow_mut().graph_key_drag.take());
        if let Some(done) = done
            && done.delta_ticks != 0
        {
            let moves: Vec<(u64, i64, i64)> =
                done.moves.iter().map(|(uid, from)| (*uid, *from, (*from + done.delta_ticks).clamp(0, done.duration.max(1)))).collect();
            if move_selected_keys_action(app, target, layer, &moves) {
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    for (_, from, to) in &moves {
                        for key in &mut st.selected_keys {
                            if key.1 == *from {
                                key.1 = *to;
                            }
                        }
                        if let Some(selected) = st.selected_key.as_mut()
                            && selected.1 == *from
                        {
                            selected.1 = *to;
                        }
                    }
                });
            }
        }
    }
    true
}

fn active_graph_marquee(response: &egui::Response, input: GraphInput<'_>) -> bool {
    let GraphInput { clip_id, uid, dim, duration, keys, value_min, value_max, inner, .. } = input;
    let Some(mut marquee) = STATE.with(|s| s.borrow().graph_marquee.clone()).filter(|marquee| marquee.target_id == clip_id) else {
        return false;
    };
    if response.dragged()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        marquee.current = [pointer.x, pointer.y];
        STATE.with(|s| s.borrow_mut().graph_marquee = Some(marquee.clone()));
    }
    if response.drag_stopped() {
        let done = STATE.with(|s| s.borrow_mut().graph_marquee.take());
        if let Some(done) = done {
            let rect = Rect::from_two_pos(pos2(done.start[0], done.start[1]), pos2(done.current[0], done.current[1]));
            let hits: Vec<(u64, i64)> = keys
                .iter()
                .filter_map(|key| {
                    let time = key["time"].as_i64()?;
                    let point = point_from_data(key, time, dim, duration, value_min, value_max, inner);
                    rect.contains(point).then_some((uid, time))
                })
                .collect();
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                if done.additive {
                    for key in hits {
                        if !st.selected_keys.contains(&key) {
                            st.selected_keys.push(key);
                        }
                    }
                } else {
                    st.selected_keys = hits;
                }
                st.selected_key = st.selected_keys.last().copied();
            });
        }
    }
    true
}

fn active_graph_aux_drags(app: &mut FilmcraftApp, ui: &Ui, input: GraphInput<'_>) -> bool {
    let GraphInput { target, clip_id, layer, .. } = input;
    let (pointer, down) = ui.input(|i| (i.pointer.interact_pos().or_else(|| i.pointer.latest_pos()), i.pointer.primary_down()));
    if let Some(mut drag) = STATE.with(|s| s.borrow().graph_marker_drag.clone()).filter(|drag| drag.target_id == clip_id) {
        if down && let Some(pointer) = pointer {
            let ticks = (((pointer.x - drag.inner[0]) / drag.inner[2].max(1.0)) * drag.duration.max(1) as f32).round() as i64;
            drag.current_ticks = ticks.clamp(0, drag.duration.max(1));
            STATE.with(|s| s.borrow_mut().graph_marker_drag = Some(drag.clone()));
        }
        if !down {
            let done = STATE.with(|s| s.borrow_mut().graph_marker_drag.take());
            if let Some(done) = done
                && done.current_ticks != done.start_ticks
            {
                let params = if done.composition {
                    json!({"index": done.index, "time": done.current_ticks as f64 / TICKS_PER_SECOND as f64})
                } else {
                    json!({"layer": done.layer, "index": done.index, "time": done.current_ticks as f64 / TICKS_PER_SECOND as f64})
                };
                run(app, "compositing.marker.set", target_with(target, params));
            }
        }
        return true;
    }
    if let Some(mut drag) = STATE.with(|s| s.borrow().graph_work_area_drag.clone()).filter(|drag| drag.target_id == clip_id) {
        if down && let Some(pointer) = pointer {
            let ticks = (((pointer.x - drag.inner[0]) / drag.inner[2].max(1.0)) * drag.duration.max(1) as f32).round() as i64;
            let ticks = ticks.clamp(0, drag.duration.max(1));
            if drag.edge == 0 {
                drag.current_start = ticks.min(drag.current_end - 1);
            } else {
                drag.current_end = ticks.max(drag.current_start + 1);
            }
            STATE.with(|s| s.borrow_mut().graph_work_area_drag = Some(drag.clone()));
        }
        if !down {
            let done = STATE.with(|s| s.borrow_mut().graph_work_area_drag.take());
            if let Some(done) = done
                && (done.current_start != done.start_ticks || done.current_end != done.end_ticks)
            {
                run(
                    app,
                    "compositing.workArea",
                    target_with(
                        target,
                        json!({
                            "startSeconds": done.current_start as f64 / TICKS_PER_SECOND as f64,
                            "endSeconds": done.current_end as f64 / TICKS_PER_SECOND as f64,
                        }),
                    ),
                );
            }
        }
        return true;
    }
    let _ = layer;
    false
}

fn handle_graph_input(app: &mut FilmcraftApp, ui: &Ui, response: &egui::Response, input: GraphInput<'_>) {
    if active_graph_aux_drags(app, ui, input) || active_graph_key_drag(app, ui, input) || active_graph_marquee(response, input) {
        return;
    }
    let GraphInput { target, clip_id, layer, uid, dim, local_ticks, duration, props, keys, value_min, value_max, graph, inner, handles } = input;
    if let Some(drag) = STATE.with(|s| s.borrow().graph_drag.clone()).filter(|drag| drag.target_id == clip_id) {
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let rect = Rect::from_min_size(pos2(drag.rect[0], drag.rect[1]), vec2(drag.rect[2], drag.rect[3])).shrink(8.0);
            let x = f64::from(pointer.x - rect.min.x) / f64::from(rect.width().max(1.0)) * duration.max(1) as f64;
            let y = value_max - f64::from(pointer.y - rect.min.y) / f64::from(rect.height().max(1.0)) * (value_max - value_min);
            let duration_ticks = (drag.neighbor_time - drag.time).abs().max(1) as f64;
            let duration_seconds = duration_ticks / TICKS_PER_SECOND as f64;
            let (influence, speed) = match drag.side {
                TangentSide::Out => {
                    let influence = ((x - drag.time as f64) / duration_ticks).clamp(0.0, 1.0);
                    let speed = if influence > 1e-6 { (y - drag.value) / (influence * duration_seconds) } else { drag.speed };
                    (influence, speed)
                }
                TangentSide::In => {
                    let influence = ((drag.time as f64 - x) / duration_ticks).clamp(0.0, 1.0);
                    let speed = if influence > 1e-6 { (drag.value - y) / (influence * duration_seconds) } else { drag.speed };
                    (influence, speed)
                }
            };
            STATE.with(|s| {
                if let Some(active) = s.borrow_mut().graph_drag.as_mut() {
                    active.influence = influence;
                    active.speed = if speed.is_finite() { speed } else { 0.0 };
                }
            });
        }
        if response.drag_stopped() {
            let done = STATE.with(|s| s.borrow_mut().graph_drag.take());
            if let Some(done) = done {
                run(
                    app,
                    "compositing.key.ease",
                    target_with(
                        target,
                        json!({
                            "layer": layer,
                            "uid": done.uid,
                            "time": done.time as f64 / TICKS_PER_SECOND as f64,
                            "side": if done.side == TangentSide::In { "in" } else { "out" },
                            "speed": done.speed,
                            "influence": done.influence,
                            "dimension": done.dim,
                        }),
                    ),
                );
            }
        }
        return;
    }
    if response.drag_started()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
        let mut best: Option<(usize, f32)> = None;
        for (index, (_, time, key, _, control)) in handles.iter().enumerate() {
            let key_point = point_from_data(key, *time, dim, duration, value_min, value_max, inner);
            let handle_point =
                point_from_data(&json!({"time": control[0], "value": control[1]}), control[0] as i64, dim, duration, value_min, value_max, inner);
            let _ = key_point;
            let distance = handle_point.distance(press);
            if distance <= 13.0 && best.is_none_or(|best| distance < best.1) {
                best = Some((index, distance));
            }
        }
        if let Some((index, _)) = best
            && let Some((side, time, key, neighbor, _)) = handles.get(index)
        {
            let value = graph_key_scalar(key, dim);
            let (speed, influence) = match side {
                TangentSide::In => key_ease_pair(key, "inEase", dim),
                TangentSide::Out => key_ease_pair(key, "outEase", dim),
            };
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.selected_key = Some((uid, *time));
                if !st.selected_keys.contains(&(uid, *time)) {
                    st.selected_keys = vec![(uid, *time)];
                }
                st.graph_drag = Some(GraphHandleDrag {
                    target_id: clip_id,
                    uid,
                    time: *time,
                    neighbor_time: neighbor["time"].as_i64().unwrap_or(*time),
                    value,
                    side: *side,
                    dim,
                    speed,
                    influence,
                    rect: [graph[0], graph[1], graph[2], graph[3]],
                });
            });
            response.request_focus();
            return;
        }
        let key_hit = keys.iter().find_map(|key| {
            let time = key["time"].as_i64()?;
            let point = point_from_data(key, time, dim, duration, value_min, value_max, inner);
            (point.distance(press) <= 14.0).then_some(time)
        });
        if let Some(time) = key_hit {
            let additive = key_selection_additive(ui);
            if !key_is_selected(uid, time) {
                select_key_state(uid, time, additive);
            } else if additive {
                select_key_state(uid, time, true);
            }
            let selected = STATE.with(|s| {
                let st = s.borrow();
                if st.selected_keys.is_empty() { st.selected_key.into_iter().collect::<Vec<_>>() } else { st.selected_keys.clone() }
            });
            let mut moves = Vec::new();
            for prop in props {
                let Some(prop_uid) = prop["uid"].as_u64() else { continue };
                for key in prop["keyframes"].as_array().cloned().unwrap_or_default() {
                    let key_time = key["time"].as_i64().unwrap_or(0);
                    if selected.contains(&(prop_uid, key_time)) {
                        moves.push((prop_uid, key_time));
                    }
                }
            }
            if moves.is_empty() {
                moves.push((uid, time));
            }
            STATE.with(|s| {
                s.borrow_mut().graph_key_drag = Some(GraphKeyDrag { target_id: clip_id, start_x: press.x, delta_ticks: 0, duration, moves });
            });
            response.request_focus();
            return;
        }
        STATE.with(|s| {
            s.borrow_mut().graph_marquee =
                Some(GraphMarquee { target_id: clip_id, start: [press.x, press.y], current: [press.x, press.y], additive: key_selection_additive(ui) });
        });
        response.request_focus();
    }
    if response.has_focus() {
        let (copy, paste, delete) = ui.input(|i| {
            let command = i.modifiers.command || i.modifiers.ctrl;
            (
                command && i.key_pressed(egui::Key::C),
                command && i.key_pressed(egui::Key::V),
                i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
            )
        });
        if copy {
            copy_keys_action(app, props);
        }
        if paste {
            paste_keys_action(app, target, layer, local_ticks, duration);
        }
        if delete {
            delete_keys_action(app, target, layer, props);
        }
    }
}

fn spatial_handle_vector(key: &Value, field: &str) -> [f64; 3] {
    let component = |index: usize| key.get(field).and_then(Value::as_array).and_then(|values| values.get(index)).and_then(Value::as_f64).unwrap_or(0.0);
    [component(0), component(1), component(2)]
}

fn spatial_key_point(key: &Value) -> [f64; 2] {
    let values = key.get("value").and_then(Value::as_array);
    let x = values.and_then(|values| values.first()).and_then(Value::as_f64).unwrap_or(0.0);
    let y = values.and_then(|values| values.get(1)).and_then(Value::as_f64).unwrap_or(0.0);
    [x, y]
}

struct SpatialCtx<'a> {
    target: &'a Value,
    clip_id: u64,
    layer: u64,
    uid: u64,
    keys: &'a [Value],
    selected_keys: &'a [(u64, i64)],
}

fn spatial_graph_editor(app: &mut FilmcraftApp, ui: &mut Ui, ctx: SpatialCtx<'_>) {
    let SpatialCtx { target, clip_id, layer, uid, keys, selected_keys } = ctx;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut include = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
    };
    for key in keys {
        let [x, y] = spatial_key_point(key);
        include(x, y);
        for field in ["spatialHandleIn", "spatialHandleOut"] {
            let handle = spatial_handle_vector(key, field);
            include(x + handle[0], y + handle[1]);
        }
    }
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return;
    }
    if (max_x - min_x).abs() < 1e-9 {
        min_x -= 1.0;
        max_x += 1.0;
    }
    if (max_y - min_y).abs() < 1e-9 {
        min_y -= 1.0;
        max_y += 1.0;
    }
    let pad_x = (max_x - min_x) * 0.15;
    let pad_y = (max_y - min_y) * 0.15;
    let (min_x, max_x, min_y, max_y) = (min_x - pad_x, max_x + pad_x, min_y - pad_y, max_y + pad_y);
    let width = ui.available_width().max(140.0);
    let (canvas, response) = ui.allocate_exact_size(vec2(width, 112.0), Sense::click_and_drag());
    crate::automation::access_region(ui, "compositing.graph.path", canvas, tl!("Motion path"));
    let env = craft::ui::runtime::env::Env::of(ui);
    let tokens = env.tokens.tokens();
    let accent = Color32::from_rgba_unmultiplied(
        tokens.color.accent.solid.0[0],
        tokens.color.accent.solid.0[1],
        tokens.color.accent.solid.0[2],
        tokens.color.accent.solid.0[3],
    );
    let inner = canvas.shrink(8.0);
    let painter = ui.painter_at(canvas);
    painter.rect_filled(canvas, 3.0, Color32::from_rgba_unmultiplied(0, 0, 0, 80));
    let to_screen = |point: [f64; 2]| -> Pos2 {
        pos2(
            inner.min.x + ((point[0] - min_x) / (max_x - min_x)) as f32 * inner.width(),
            inner.min.y + ((point[1] - min_y) / (max_y - min_y)) as f32 * inner.height(),
        )
    };
    for pair in keys.windows(2) {
        let a = spatial_key_point(&pair[0]);
        let b = spatial_key_point(&pair[1]);
        let out_a = spatial_handle_vector(&pair[0], "spatialHandleOut");
        let in_b = spatial_handle_vector(&pair[1], "spatialHandleIn");
        let p0 = to_screen(a);
        let p1 = to_screen([a[0] + out_a[0], a[1] + out_a[1]]);
        let p2 = to_screen([b[0] + in_b[0], b[1] + in_b[1]]);
        let p3 = to_screen(b);
        let mut points = Vec::new();
        for step in 0..=24 {
            let t = step as f32 / 24.0;
            let u = 1.0 - t;
            let x = u * u * u * p0.x + 3.0 * u * u * t * p1.x + 3.0 * u * t * t * p2.x + t * t * t * p3.x;
            let y = u * u * u * p0.y + 3.0 * u * u * t * p1.y + 3.0 * u * t * t * p2.y + t * t * t * p3.y;
            points.push(pos2(x, y));
        }
        painter.add(egui::Shape::line(points, egui::Stroke::new(1.8, accent)));
    }
    for key in keys {
        let time = key["time"].as_i64().unwrap_or(0);
        let selected = selected_keys.contains(&(uid, time));
        let point = to_screen(spatial_key_point(key));
        painter.circle_filled(point, if selected { 5.0 } else { 4.0 }, if selected { Color32::WHITE } else { accent });
        painter.circle_stroke(point, 5.0, egui::Stroke::new(1.0, Color32::BLACK));
    }
    let active = STATE.with(|s| s.borrow().graph_spatial_drag.clone()).filter(|drag| drag.target_id == clip_id && drag.uid == uid);
    for key in keys {
        let time = key["time"].as_i64().unwrap_or(0);
        if !selected_keys.contains(&(uid, time)) {
            continue;
        }
        let base = spatial_key_point(key);
        for (side, field, label) in
            [(TangentSide::In, "spatialHandleIn", tl!("In spatial handle")), (TangentSide::Out, "spatialHandleOut", tl!("Out spatial handle"))]
        {
            let mut handle = spatial_handle_vector(key, field);
            let active_side = active.as_ref().filter(|drag| drag.time == time && drag.side == side);
            if let Some(drag) = active_side {
                handle = drag.current;
            }
            if handle[0].abs() <= 1e-9 && handle[1].abs() <= 1e-9 && active_side.is_none() {
                continue;
            }
            let key_point = to_screen(base);
            let handle_point = to_screen([base[0] + handle[0], base[1] + handle[1]]);
            painter.line_segment([key_point, handle_point], egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 170)));
            painter.circle_filled(handle_point, 4.5, if active_side.is_some() { Color32::WHITE } else { accent });
            painter.circle_stroke(handle_point, 4.5, egui::Stroke::new(1.0, Color32::BLACK));
            crate::automation::access_region(
                ui,
                &format!("compositing.graph.spatial.{}.{uid}.{time}", side.key()),
                Rect::from_center_size(handle_point, vec2(14.0, 14.0)),
                label,
            );
        }
    }
    if response.drag_started()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
        let mut best: Option<(i64, TangentSide, [f64; 3], f32)> = None;
        for key in keys {
            let time = key["time"].as_i64().unwrap_or(0);
            if !selected_keys.contains(&(uid, time)) {
                continue;
            }
            let base = spatial_key_point(key);
            for (side, field) in [(TangentSide::In, "spatialHandleIn"), (TangentSide::Out, "spatialHandleOut")] {
                let handle = spatial_handle_vector(key, field);
                if handle[0].abs() <= 1e-9 && handle[1].abs() <= 1e-9 {
                    continue;
                }
                let point = to_screen([base[0] + handle[0], base[1] + handle[1]]);
                let distance = point.distance(press);
                if distance <= 14.0 && best.is_none_or(|best| distance < best.3) {
                    best = Some((time, side, handle, distance));
                }
            }
        }
        if let Some((time, side, handle, _)) = best
            && let Some(key) = keys.iter().find(|key| key["time"].as_i64() == Some(time))
        {
            let base = spatial_key_point(key);
            let continuous = !ui.input(|i| i.modifiers.alt);
            STATE.with(|s| {
                s.borrow_mut().graph_spatial_drag = Some(GraphSpatialDrag {
                    target_id: clip_id,
                    uid,
                    time,
                    side,
                    key: [base[0], base[1], 0.0],
                    inner: [inner.min.x, inner.min.y, inner.width(), inner.height()],
                    bounds: [min_x, max_x, min_y, max_y],
                    current: handle,
                    continuous,
                });
            });
            response.request_focus();
        }
    }
    if response.dragged()
        && let Some(mut drag) = STATE.with(|s| s.borrow().graph_spatial_drag.clone()).filter(|drag| drag.target_id == clip_id && drag.uid == uid)
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let x = drag.bounds[0] + f64::from((pointer.x - drag.inner[0]) / drag.inner[2].max(1.0)) * (drag.bounds[1] - drag.bounds[0]);
        let y = drag.bounds[2] + f64::from((pointer.y - drag.inner[1]) / drag.inner[3].max(1.0)) * (drag.bounds[3] - drag.bounds[2]);
        drag.current = [x - drag.key[0], y - drag.key[1], 0.0];
        STATE.with(|s| s.borrow_mut().graph_spatial_drag = Some(drag));
    }
    if response.drag_stopped() {
        let done = STATE.with(|s| s.borrow_mut().graph_spatial_drag.take());
        if let Some(done) = done.filter(|drag| drag.target_id == clip_id && drag.uid == uid) {
            run(
                app,
                "compositing.key.spatial",
                target_with(
                    target,
                    json!({
                        "layer": layer,
                        "uid": uid,
                        "time": done.time as f64 / TICKS_PER_SECOND as f64,
                        "side": done.side.key(),
                        "vector": [done.current[0], done.current[1], 0.0],
                        "continuous": done.continuous,
                    }),
                ),
            );
        }
    }
}

fn point_from_data(key: &Value, time: i64, dim: usize, duration: i64, value_min: f64, value_max: f64, inner: Rect) -> Pos2 {
    let value = graph_key_scalar(key, dim);
    let x = inner.min.x + time.clamp(0, duration.max(1)) as f32 / duration.max(1) as f32 * inner.width();
    let y = inner.max.y - ((value.clamp(value_min, value_max) - value_min) / (value_max - value_min)) as f32 * inner.height();
    pos2(x, y)
}

fn draw_interp_curve(painter: &egui::Painter, rect: Rect, kind: &str, color: Color32) {
    let steps = 24;
    let mut points = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let y = match kind {
            "hold" => {
                if t < 0.999 {
                    0.0
                } else {
                    1.0
                }
            }
            "ease" | "bezier" => t * t * (3.0 - 2.0 * t),
            _ => t,
        };
        points.push(pos2(rect.min.x + t * rect.width(), rect.max.y - y * rect.height()));
    }
    painter
        .line_segment([pos2(rect.min.x, rect.max.y), pos2(rect.max.x, rect.min.y)], egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 25)));
    painter.add(egui::Shape::line(points, egui::Stroke::new(1.5, color)));
}

fn key_value_dims(key: &Value) -> usize {
    match key.get("value") {
        Some(Value::Array(a)) if !a.is_empty() => a.len(),
        _ => 1,
    }
}

fn key_ease_pair(key: &Value, side: &str, dim: usize) -> (f64, f64) {
    let entry = key.get(side).and_then(Value::as_array).and_then(|a| a.get(dim).or_else(|| a.first()));
    (
        entry.and_then(|e| e.get("speed")).and_then(Value::as_f64).unwrap_or(0.0),
        entry.and_then(|e| e.get("influence")).and_then(Value::as_f64).unwrap_or(1.0 / 3.0),
    )
}

fn timeline_interp_header(app: &mut FilmcraftApp, ui: &mut Ui, ctx: &TargetCtx) {
    let Some((uid, time)) = STATE.with(|s| s.borrow().selected_key) else {
        Text::new(tl!("Click a keyframe to edit its interpolation.")).shade(Shade::Muted).show(ui);
        return;
    };
    let Some(layer) = ctx.selected else { return };
    let prop = ctx.props.iter().find(|p| p["uid"].as_u64() == Some(uid));
    let selected = prop.and_then(|p| p["keyframes"].as_array()).and_then(|keys| keys.iter().find(|k| k["time"].as_i64() == Some(time))).cloned();
    let kind = selected
        .as_ref()
        .map(|key| {
            if key["outInterp"].as_str() == Some("Hold") {
                "hold"
            } else if key["eased"].as_bool().unwrap_or(false) || key["outInterp"].as_str() == Some("Bezier") {
                "ease"
            } else {
                "linear"
            }
        })
        .unwrap_or("linear");
    let time_seconds = time as f64 / TICKS_PER_SECOND as f64;
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        Text::new(tlf!("Keyframe at {seconds:.2} s", seconds = time_seconds)).shade(Shade::Muted).show(ui);
        for (label, value, key) in [
            (tl!("Linear"), "linear", "compositing.key.interp.linear"),
            (tl!("Hold"), "hold", "compositing.key.interp.hold"),
            (tl!("Easy Ease"), "ease", "compositing.key.interp.ease"),
        ] {
            if Button::new(label)
                .variant(if kind == value { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .automation_key(key)
                .show(ui)
                .clicked()
            {
                run(app, "compositing.key.interp", target_with(&ctx.target, json!({"layer": layer, "uid": uid, "time": time_seconds, "interpolation": value})));
            }
        }
        let env = craft::ui::runtime::env::Env::of(ui);
        let accent = env.tokens.tokens().color.accent.solid;
        let accent = Color32::from_rgba_unmultiplied(accent.0[0], accent.0[1], accent.0[2], accent.0[3]);
        let (curve, _) = ui.allocate_exact_size(vec2(90.0, 22.0), Sense::hover());
        crate::automation::access_region(ui, "compositing.key.curve", curve, tl!("Interpolation curve"));
        draw_interp_curve(&ui.painter_at(curve), curve, kind, accent);
    });
    let Some(key) = selected else { return };
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        for (label, field, key_id) in [
            (tl!("Auto Bezier"), "autoBezier", "compositing.key.autoBezier"),
            (tl!("Continuous"), "continuous", "compositing.key.continuous"),
            (tl!("Roving"), "roving", "compositing.key.roving"),
        ] {
            let current = key[field].as_bool().unwrap_or(false);
            let mut next = current;
            let out = Checkbox::new(Bind::bound(&mut next)).label(label).automation_key(key_id).show(ui);
            if out.value().is_some() && next != current {
                let mut params = target_with(&ctx.target, json!({"layer": layer, "uid": uid, "time": time_seconds}));
                params[field] = json!(next);
                run(app, "compositing.key.options", params);
            }
        }
    });
    let dims = key_value_dims(&key);
    let mut dimension = STATE.with(|s| s.borrow().key_dimension).min(dims.saturating_sub(1));
    if prop.is_some_and(|prop| prop["spatial"].as_bool().unwrap_or(false)) && dims >= 2 {
        let handle = |field: &str| -> [f64; 3] {
            let component = |index: usize| key.get(field).and_then(Value::as_array).and_then(|values| values.get(index)).and_then(Value::as_f64).unwrap_or(0.0);
            [component(0), component(1), component(2)]
        };
        let (in_handle, out_handle) = (handle("spatialHandleIn"), handle("spatialHandleOut"));
        let continuous = key["spatialContinuous"].as_bool().unwrap_or(false);
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            Text::new(tl!("Spatial tangent")).shade(Shade::Muted).show(ui);
            for (label, side, axis, current, key_id) in [
                (tl!("In tangent X"), "in", 0usize, in_handle[0], "compositing.key.spatialInX"),
                (tl!("In tangent Y"), "in", 1usize, in_handle[1], "compositing.key.spatialInY"),
                (tl!("Out tangent X"), "out", 0usize, out_handle[0], "compositing.key.spatialOutX"),
                (tl!("Out tangent Y"), "out", 1usize, out_handle[1], "compositing.key.spatialOutY"),
            ] {
                if let Some(next) = number_commit(ui, label, key_id, current)
                    && (next - current).abs() > 1e-9
                {
                    let mut vector = if side == "in" { in_handle } else { out_handle };
                    vector[axis] = next;
                    run(
                        app,
                        "compositing.key.spatial",
                        target_with(
                            &ctx.target,
                            json!({"layer": layer, "uid": uid, "time": time_seconds, "side": side, "vector": vector, "continuous": continuous}),
                        ),
                    );
                }
            }
        });
    }
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        if dims > 1 {
            let entries: Vec<Entry<usize>> = (0..dims).map(|i| Entry::new(i, format!("{}", i + 1))).collect();
            if let Some(pick) =
                Select::new(tl!("Dimension"), Bind::given(dimension), &entries).automation_key("compositing.key.dimension").show(ui).value().copied()
                && pick != dimension
            {
                dimension = pick;
                STATE.with(|s| s.borrow_mut().key_dimension = pick);
            }
        }
        let (in_speed, in_influence) = key_ease_pair(&key, "inEase", dimension);
        let (out_speed, out_influence) = key_ease_pair(&key, "outEase", dimension);
        if let Some(next) = number_commit(ui, tl!("In speed"), "compositing.key.inSpeed", in_speed)
            && (next - in_speed).abs() > 1e-9
        {
            run(
                app,
                "compositing.key.ease",
                target_with(&ctx.target, json!({"layer": layer, "uid": uid, "time": time_seconds, "side": "in", "speed": next, "dimension": dimension})),
            );
        }
        if let Some(next) = number_commit(ui, tl!("In influence"), "compositing.key.inInfluence", in_influence)
            && (next - in_influence).abs() > 1e-9
        {
            run(
                app,
                "compositing.key.ease",
                target_with(&ctx.target, json!({"layer": layer, "uid": uid, "time": time_seconds, "side": "in", "influence": next, "dimension": dimension})),
            );
        }
        if let Some(next) = number_commit(ui, tl!("Out speed"), "compositing.key.outSpeed", out_speed)
            && (next - out_speed).abs() > 1e-9
        {
            run(
                app,
                "compositing.key.ease",
                target_with(&ctx.target, json!({"layer": layer, "uid": uid, "time": time_seconds, "side": "out", "speed": next, "dimension": dimension})),
            );
        }
        if let Some(next) = number_commit(ui, tl!("Out influence"), "compositing.key.outInfluence", out_influence)
            && (next - out_influence).abs() > 1e-9
        {
            run(
                app,
                "compositing.key.ease",
                target_with(&ctx.target, json!({"layer": layer, "uid": uid, "time": time_seconds, "side": "out", "influence": next, "dimension": dimension})),
            );
        }
    });
}

#[derive(Clone, Copy)]
struct TimelineView {
    start: i64,
    span: i64,
}

fn zoom_timeline_view(view_start: &mut i64, view_span: &mut i64, duration: i64, focus: i64, factor: f64) {
    let duration = duration.max(1);
    let old = (*view_span).max(1) as f64;
    let min_span = (duration / 128).max(1);
    let new_span = ((old * factor).round() as i64).clamp(min_span, duration);
    let rel = (focus - *view_start) as f64 / old;
    let max_start = (duration - new_span).max(0);
    let start = focus - (rel * new_span as f64).round() as i64;
    *view_start = start.clamp(0, max_start);
    *view_span = new_span;
}

fn timeline_layer_row(app: &mut FilmcraftApp, ui: &mut Ui, ctx: &TargetCtx, layer: &Value, label_w: f32, bar_w: f32, view: TimelineView) {
    let (view_start, view_span) = (view.start, view.span);
    let id = layer["id"].as_u64().unwrap_or(0);
    let name = layer["name"].as_str().unwrap_or("Layer");
    let selected = ctx.selected == Some(id);
    let duration = ctx.duration.max(1);
    let in_ticks = layer["inPoint"].as_i64().unwrap_or(0);
    let out_ticks = layer["outPoint"].as_i64().unwrap_or(duration);
    let start_ticks = layer["startTime"].as_i64().unwrap_or(0);
    let drag_snapshot = STATE.with(|s| s.borrow().timeline_drag.clone());
    let (shown_in, shown_out, shown_start) = match drag_snapshot.filter(|d| d.target_id == ctx.target_id && d.layer == id).and_then(|d| d.current) {
        Some(v) => v,
        None => (in_ticks, out_ticks, start_ticks),
    };
    let env = craft::ui::runtime::env::Env::of(ui);
    let tokens = env.tokens.tokens();
    let well = Color32::from_rgba_unmultiplied(
        tokens.color.surface.sunken.0[0],
        tokens.color.surface.sunken.0[1],
        tokens.color.surface.sunken.0[2],
        tokens.color.surface.sunken.0[3],
    );
    let accent = Color32::from_rgba_unmultiplied(
        tokens.color.accent.solid.0[0],
        tokens.color.accent.solid.0[1],
        tokens.color.accent.solid.0[2],
        tokens.color.accent.solid.0[3],
    );
    let line = Color32::from_rgba_unmultiplied(
        tokens.color.line.divider.0[0],
        tokens.color.line.divider.0[1],
        tokens.color.line.divider.0[2],
        tokens.color.line.divider.0[3],
    );
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(label_w, 46.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                if Button::new(format!("{name} · {} · {}", id, layer["kind"].as_str().unwrap_or("layer")))
                    .variant(if selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                    .automation_key(format!("compositing.timeline.layer.{id}"))
                    .show(ui)
                    .clicked()
                {
                    select_layer(app, Some(id));
                }
                let mut visible = layer["visible"].as_bool().unwrap_or(true);
                let out = Checkbox::new(Bind::bound(&mut visible)).label(tl!("Visible")).automation_key(format!("compositing.timeline.visible.{id}")).show(ui);
                if out.value().is_some() {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": id, "visible": visible})));
                }
                let mut solo = layer["solo"].as_bool().unwrap_or(false);
                let out = Checkbox::new(Bind::bound(&mut solo)).label(tl!("Solo")).automation_key(format!("compositing.timeline.solo.{id}")).show(ui);
                if out.value().is_some() {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": id, "solo": solo})));
                }
                let mut locked = layer["locked"].as_bool().unwrap_or(false);
                let out = Checkbox::new(Bind::bound(&mut locked)).label(tl!("Lock")).automation_key(format!("compositing.timeline.lock.{id}")).show(ui);
                if out.value().is_some() {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": id, "locked": locked})));
                }
                let mut shy = layer["shy"].as_bool().unwrap_or(false);
                let out = Checkbox::new(Bind::bound(&mut shy)).label(tl!("Shy")).automation_key(format!("compositing.timeline.shy.{id}")).show(ui);
                if out.value().is_some() {
                    run(app, "compositing.layer.set", target_with(&ctx.target, json!({"layer": id, "shy": shy})));
                }
            });
        });
        let (bar, response) = ui.allocate_exact_size(vec2(bar_w, 46.0), Sense::click_and_drag());
        let painter = ui.painter_at(bar);
        let track = Rect::from_min_max(pos2(bar.min.x, bar.center().y - 8.0), pos2(bar.max.x, bar.center().y + 8.0));
        painter.rect_filled(track, 2.0, well);
        let view_start = view_start.clamp(0, duration.saturating_sub(1));
        let view_span = view_span.max(1);
        let x_of = |ticks: i64| bar.min.x + ((ticks - view_start) as f32 / view_span as f32) * bar.width();
        if shown_out > view_start && shown_in < view_start + view_span {
            let x0 = x_of(shown_in.max(view_start)).max(bar.min.x);
            let x1 = x_of(shown_out.min(view_start + view_span)).min(bar.max.x);
            let bar_rect = Rect::from_min_max(pos2(x0, track.min.y), pos2(x1.max(x0 + 3.0).min(bar.max.x), track.max.y));
            painter.rect_filled(bar_rect, 3.0, if selected { accent } else { Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 150) });
            painter.line_segment([bar_rect.left_top(), bar_rect.left_bottom()], egui::Stroke::new(2.0, Color32::WHITE));
            painter.line_segment([bar_rect.right_top(), bar_rect.right_bottom()], egui::Stroke::new(2.0, Color32::WHITE));
        }
        if ctx.local_ticks >= view_start && ctx.local_ticks <= view_start + view_span {
            let x = x_of(ctx.local_ticks);
            painter.line_segment(
                [pos2(x, track.min.y - 4.0), pos2(x, track.max.y + 4.0)],
                egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 140)),
            );
        }
        painter.line_segment([pos2(track.min.x, track.max.y + 1.0), pos2(track.max.x, track.max.y + 1.0)], egui::Stroke::new(1.0, line));
        if STATE.with(|s| s.borrow().timeline_reveal == Some(id)) {
            ui.scroll_to_rect(bar.expand2(vec2(0.0, 4.0)), Some(egui::Align::Center));
            STATE.with(|s| s.borrow_mut().timeline_reveal = None);
        }
        let _ = shown_start;
        let bar_label = tlf!("Layer bar {name}", name = name);
        crate::automation::access_widget(&response, &format!("compositing.timeline.bar.{id}"), &bar_label);
        if response.clicked() {
            select_layer(app, Some(id));
        }
        if response.drag_started()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let x0 = x_of(in_ticks.clamp(0, duration));
            let x1 = x_of(out_ticks.clamp(0, duration));
            let mode = if (pointer.x - x0).abs() <= 8.0 {
                TimelineDragMode::TrimIn
            } else if (pointer.x - x1).abs() <= 8.0 {
                TimelineDragMode::TrimOut
            } else {
                TimelineDragMode::Move
            };
            STATE.with(|s| {
                s.borrow_mut().timeline_drag = Some(TimelineDrag {
                    target_id: ctx.target_id,
                    layer: id,
                    mode,
                    start_pointer: pointer.x,
                    width: bar.width().max(1.0),
                    span: view_span,
                    start_time: start_ticks,
                    in_point: in_ticks,
                    out_point: out_ticks,
                    current: None,
                });
            });
        }
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let delta = STATE.with(|s| {
                let st = s.borrow();
                st.timeline_drag.as_ref().filter(|d| d.target_id == ctx.target_id && d.layer == id).map(|d| {
                    let delta = ((pointer.x - d.start_pointer) / d.width * d.span.max(1) as f32).round() as i64;
                    let min_len = 1;
                    let (mut start_time, mut in_point, mut out_point) = (d.start_time, d.in_point, d.out_point);
                    match d.mode {
                        TimelineDragMode::Move => {
                            let span = out_point - in_point;
                            let low = -in_point;
                            let high = duration - out_point;
                            let shift = delta.clamp(low, high);
                            in_point += shift;
                            out_point = (in_point + span).min(duration);
                            start_time += shift;
                        }
                        TimelineDragMode::TrimIn => {
                            in_point = (in_point + delta).clamp(0, out_point - min_len);
                        }
                        TimelineDragMode::TrimOut => {
                            out_point = (out_point + delta).clamp(in_point + min_len, duration);
                        }
                    }
                    (start_time, in_point, out_point)
                })
            });
            if let Some(current) = delta {
                STATE.with(|s| {
                    if let Some(d) = s.borrow_mut().timeline_drag.as_mut().filter(|d| d.target_id == ctx.target_id && d.layer == id) {
                        d.current = Some(current);
                    }
                });
            }
        }
        if response.drag_stopped() {
            let done = STATE.with(|s| s.borrow_mut().timeline_drag.take());
            if let Some(done) = done.filter(|d| d.target_id == ctx.target_id && d.layer == id)
                && let Some((start_time, in_point, out_point)) = done.current
                && (start_time, in_point, out_point) != (done.start_time, done.in_point, done.out_point)
            {
                run(
                    app,
                    "compositing.layer.set",
                    target_with(
                        &ctx.target,
                        json!({
                            "layer": id,
                            "startTime": start_time as f64 / TICKS_PER_SECOND as f64,
                            "inPoint": in_point as f64 / TICKS_PER_SECOND as f64,
                            "outPoint": out_point as f64 / TICKS_PER_SECOND as f64,
                        }),
                    ),
                );
            }
        }
    });
}

fn timeline_prop_row(app: &mut FilmcraftApp, ui: &mut Ui, ctx: &TargetCtx, prop: &Value, label_w: f32, bar_w: f32, view: TimelineView) {
    let (view_start, view_span) = (view.start, view.span);
    let uid = prop["uid"].as_u64().unwrap_or(0);
    let name = prop["name"].as_str().unwrap_or("");
    let duration = ctx.duration.max(1);
    let view_span = view_span.max(1);
    let Some(layer) = ctx.selected else { return };
    let env = craft::ui::runtime::env::Env::of(ui);
    let tokens = env.tokens.tokens();
    let line = Color32::from_rgba_unmultiplied(
        tokens.color.line.divider.0[0],
        tokens.color.line.divider.0[1],
        tokens.color.line.divider.0[2],
        tokens.color.line.divider.0[3],
    );
    let accent = Color32::from_rgba_unmultiplied(
        tokens.color.accent.solid.0[0],
        tokens.color.accent.solid.0[1],
        tokens.color.accent.solid.0[2],
        tokens.color.accent.solid.0[3],
    );
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(label_w, 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            Text::new(name.to_string()).shade(Shade::Muted).show(ui);
        });
        let (bar, _) = ui.allocate_exact_size(vec2(bar_w, 22.0), Sense::hover());
        let painter = ui.painter_at(bar);
        painter.line_segment([pos2(bar.min.x, bar.center().y), pos2(bar.max.x, bar.center().y)], egui::Stroke::new(1.0, line));
        let x_of = |ticks: i64| bar.min.x + ((ticks.clamp(0, duration) - view_start) as f32 / view_span as f32) * bar.width();
        if ctx.local_ticks >= view_start && ctx.local_ticks <= view_start + view_span {
            let x = x_of(ctx.local_ticks);
            painter.line_segment([pos2(x, bar.min.y), pos2(x, bar.max.y)], egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 120)));
        }
        for key in prop["keyframes"].as_array().cloned().unwrap_or_default() {
            let time = key["time"].as_i64().unwrap_or(0);
            let x = x_of(time);
            if x < bar.min.x - 6.0 || x > bar.max.x + 6.0 {
                continue;
            }
            let selected = key_is_selected(uid, time);
            let key_rect = Rect::from_center_size(pos2(x, bar.center().y), vec2(10.0, 10.0));
            let r_id = ui.next_auto_id();
            ui.skip_ahead_auto_ids(1);
            let resp = ui.interact(key_rect.expand(4.0), r_id, Sense::click_and_drag());
            crate::automation::access_widget(&resp, &format!("compositing.timeline.key.{uid}.{time}"), tl!("Keyframe"));
            let c = key_rect.center();
            let diamond = vec![pos2(c.x, c.y - 5.0), pos2(c.x + 5.0, c.y), pos2(c.x, c.y + 5.0), pos2(c.x - 5.0, c.y)];
            let fill = if selected || resp.hovered() { Color32::WHITE } else { accent };
            painter.add(egui::Shape::convex_polygon(diamond, fill, egui::Stroke::new(1.0, Color32::BLACK)));
            if resp.clicked() {
                select_key_state(uid, time, key_selection_additive(ui));
                run(app, "playhead.set", json!({"time": ctx.clip_start + time}));
            } else if resp.drag_started() {
                if !key_is_selected(uid, time) {
                    select_key_state(uid, time, false);
                }
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    st.selected_key = Some((uid, time));
                    st.key_drag = Some(KeyDrag { clip: ctx.target_id, uid, from_ticks: time, current_ticks: time });
                });
            } else if resp.dragged()
                && let Some(d) = STATE.with(|s| s.borrow().key_drag.clone())
                && d.clip == ctx.target_id
                && d.uid == uid
                && d.from_ticks == time
            {
                let delta = resp.drag_delta().x / bar_w.max(1.0) * view_span as f32;
                let new_ticks = (time + delta.round() as i64).clamp(0, duration);
                STATE.with(|s| {
                    if let Some(d) = s.borrow_mut().key_drag.as_mut() {
                        d.current_ticks = new_ticks;
                    }
                });
            } else if resp.drag_stopped() {
                let done = STATE.with(|s| s.borrow_mut().key_drag.take());
                if let Some(d) = done
                    && d.uid == uid
                    && d.from_ticks == time
                    && d.current_ticks != d.from_ticks
                {
                    run(
                        app,
                        "compositing.key.move",
                        target_with(
                            &ctx.target,
                            json!({
                                "layer": layer,
                                "uid": uid,
                                "from": d.from_ticks as f64 / TICKS_PER_SECOND as f64,
                                "to": d.current_ticks as f64 / TICKS_PER_SECOND as f64,
                            }),
                        ),
                    );
                }
            }
        }
    });
}

pub fn timeline(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    let Some(ctx) = context(app) else {
        let mut child = super::padded_body(ui, rect);
        use craft::ui::contract::Show as _;
        super::empty_state(tl!("Select a clip or composition to edit its composition timeline")).show(&mut child);
        return;
    };
    let duration = ctx.duration.max(1);
    let (mut view_start, mut view_span, mut search, mut hide_shy) = (0i64, duration, String::new(), false);
    if ctx.doc.is_some() {
        let stored = STATE.with(|s| {
            let st = s.borrow();
            (st.timeline_target, st.timeline_start, st.timeline_span, st.timeline_search.clone(), st.timeline_hide_shy)
        });
        if stored.0 == Some(ctx.target_id) && stored.2 > 0 {
            view_start = stored.1;
            view_span = stored.2;
            search = stored.3;
            hide_shy = stored.4;
        }
        view_span = view_span.clamp(1, duration);
        view_start = view_start.clamp(0, (duration - view_span).max(0));
    }
    let mut body = super::padded_body(ui, rect);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
        Row::new().fill_width().wrap(true).align(craft::ui::layout::RowAlign::SpaceBetween).show(ui, |ui, _| {
            Text::new(tl!("Composition Timeline")).role(TypeRole::Heading).show(ui);
            if ctx.doc.is_some() {
                let start = view_start as f64 / TICKS_PER_SECOND as f64;
                let end = (view_start + view_span) as f64 / TICKS_PER_SECOND as f64;
                Text::new(tlf!("{start:.2}–{end:.2} s", start = start, end = end)).shade(Shade::Muted).show(ui);
                if Button::new(tl!("Zoom out"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(view_span < duration)
                    .automation_key("compositing.timeline.zoom.out")
                    .show(ui)
                    .clicked()
                {
                    zoom_timeline_view(&mut view_start, &mut view_span, duration, ctx.local_ticks, 2.0);
                }
                if Button::new(tl!("Zoom in"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(view_span > (duration / 128).max(1))
                    .automation_key("compositing.timeline.zoom.in")
                    .show(ui)
                    .clicked()
                {
                    zoom_timeline_view(&mut view_start, &mut view_span, duration, ctx.local_ticks, 0.5);
                }
                if Button::new(tl!("Fit"))
                    .variant(craft::theme::Variant::GHOST)
                    .enabled(view_span < duration)
                    .automation_key("compositing.timeline.zoom.fit")
                    .show(ui)
                    .clicked()
                {
                    view_start = 0;
                    view_span = duration;
                }
            }
        });
        if ctx.doc.is_none() {
            Text::new(tl!("Enable layer compositing to edit the composition timeline.")).shade(Shade::Muted).show(ui);
            return;
        }
        view_span = view_span.clamp(1, duration);
        view_start = view_start.clamp(0, (duration - view_span).max(0));
        let mut key_times: Vec<i64> =
            ctx.props.iter().flat_map(|p| p["keyframes"].as_array().cloned().unwrap_or_default()).filter_map(|k| k["time"].as_i64()).collect();
        key_times.sort_unstable();
        key_times.dedup();
        let prev_key = key_times.iter().rev().copied().find(|t| *t < ctx.local_ticks).or_else(|| key_times.first().copied());
        let next_key = key_times.iter().copied().find(|t| *t > ctx.local_ticks).or_else(|| key_times.last().copied());
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            let out = TextField::new(tl!("Search layers"), Bind::bound(&mut search))
                .placeholder(tl!("Layer or property"))
                .automation_key("compositing.timeline.search")
                .show(ui);
            for event in &out.events {
                if let EditEvent::Update { value, .. } | EditEvent::Set { after: value, .. } | EditEvent::Commit { after: value, .. } = event {
                    search = value.clone();
                }
            }
            let _ = Checkbox::new(Bind::bound(&mut hide_shy)).label(tl!("Hide shy layers")).automation_key("compositing.timeline.hideShy").show(ui);
            if Button::new(tl!("Previous key"))
                .variant(craft::theme::Variant::GHOST)
                .enabled(prev_key.is_some())
                .automation_key("compositing.timeline.key.prev")
                .show(ui)
                .clicked()
                && let Some(t) = prev_key
            {
                run(app, "playhead.set", json!({"time": ctx.clip_start + t}));
            }
            if Button::new(tl!("Next key"))
                .variant(craft::theme::Variant::GHOST)
                .enabled(next_key.is_some())
                .automation_key("compositing.timeline.key.next")
                .show(ui)
                .clicked()
                && let Some(t) = next_key
            {
                run(app, "playhead.set", json!({"time": ctx.clip_start + t}));
            }
        });
        timeline_interp_header(app, ui, &ctx);
        Divider::horizontal().show(ui);
        let width = ui.available_width().max(260.0);
        let label_w = 250.0_f32.min(width * 0.4);
        let bar_w = (width - label_w - 8.0).max(80.0);
        let env = craft::ui::runtime::env::Env::of(ui);
        let tokens = env.tokens.tokens();
        let well = Color32::from_rgba_unmultiplied(
            tokens.color.surface.sunken.0[0],
            tokens.color.surface.sunken.0[1],
            tokens.color.surface.sunken.0[2],
            tokens.color.surface.sunken.0[3],
        );
        let accent = Color32::from_rgba_unmultiplied(
            tokens.color.accent.solid.0[0],
            tokens.color.accent.solid.0[1],
            tokens.color.accent.solid.0[2],
            tokens.color.accent.solid.0[3],
        );
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(vec2(label_w, 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                Text::new(tl!("Layers")).shade(Shade::Muted).show(ui);
            });
            let (ruler, response) = ui.allocate_exact_size(vec2(bar_w, 22.0), Sense::click_and_drag());
            let painter = ui.painter_at(ruler);
            let line = Color32::from_rgba_unmultiplied(255, 255, 255, 50);
            for i in 0..=20 {
                let x = ruler.min.x + ruler.width() * i as f32 / 20.0;
                let h = if i % 5 == 0 { 7.0 } else { 3.0 };
                painter.line_segment([pos2(x, ruler.max.y - h), pos2(x, ruler.max.y)], egui::Stroke::new(1.0, line));
            }
            for i in 0..=4 {
                let frac = i as f32 / 4.0;
                let x = ruler.min.x + ruler.width() * frac;
                let ticks = view_start + (view_span as f64 * f64::from(i) / 4.0).round() as i64;
                let secs = ticks as f64 / TICKS_PER_SECOND as f64;
                painter.text(
                    pos2(x, ruler.min.y),
                    egui::Align2::CENTER_TOP,
                    format!("{secs:.1}s"),
                    egui::FontId::proportional(9.0),
                    Color32::from_rgba_unmultiplied(255, 255, 255, 150),
                );
            }
            if ctx.local_ticks >= view_start && ctx.local_ticks <= view_start + view_span {
                let x = ruler.min.x + ((ctx.local_ticks - view_start) as f32 / view_span as f32) * ruler.width();
                painter.line_segment([pos2(x, ruler.min.y + 3.0), pos2(x, ruler.max.y)], egui::Stroke::new(1.5, Color32::WHITE));
                painter.add(egui::Shape::convex_polygon(
                    vec![pos2(x - 4.0, ruler.min.y), pos2(x + 4.0, ruler.min.y), pos2(x, ruler.min.y + 6.0)],
                    Color32::WHITE,
                    egui::Stroke::NONE,
                ));
            }
            if (response.clicked() || response.dragged())
                && let Some(pointer) = response.interact_pointer_pos()
            {
                let frac = ((pointer.x - ruler.min.x) / ruler.width().max(1.0)).clamp(0.0, 1.0);
                let tick = ((view_start as f64 + frac as f64 * view_span as f64).round() as i64).clamp(0, duration);
                run(app, "playhead.set", json!({"time": ctx.clip_start + tick}));
            }
        });
        if view_span < duration {
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(vec2(label_w, 12.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    Text::new(tl!("Scroll")).shade(Shade::Muted).show(ui);
                });
                let (track, response) = ui.allocate_exact_size(vec2(bar_w, 12.0), Sense::click_and_drag());
                let painter = ui.painter_at(track);
                painter.rect_filled(track, 3.0, well);
                let thumb_w = (((view_span as f32 / duration as f32) * track.width()).max(20.0)).min(track.width());
                let max_start = (duration - view_span).max(1) as f32;
                let frac = (view_start as f32 / max_start).clamp(0.0, 1.0);
                let thumb_x = track.min.x + frac * (track.width() - thumb_w).max(0.0);
                let thumb = Rect::from_min_size(pos2(thumb_x, track.min.y + 1.0), vec2(thumb_w, (track.height() - 2.0).max(1.0)));
                painter.rect_filled(thumb, 3.0, accent);
                if (response.clicked() || response.dragged())
                    && let Some(pointer) = response.interact_pointer_pos()
                {
                    let usable = (track.width() - thumb_w).max(1.0);
                    let rel = ((pointer.x - track.min.x - thumb_w * 0.5) / usable).clamp(0.0, 1.0);
                    view_start = (rel * max_start).round() as i64;
                }
            });
        }
        let needle = search.trim().to_lowercase();
        for layer in &ctx.layers {
            if hide_shy && layer["shy"].as_bool().unwrap_or(false) {
                continue;
            }
            if !needle.is_empty() {
                let name = layer["name"].as_str().unwrap_or("").to_lowercase();
                let kind = layer["kind"].as_str().unwrap_or("").to_lowercase();
                let id = layer["id"].to_string();
                if !name.contains(&needle) && !kind.contains(&needle) && !id.contains(&needle) {
                    continue;
                }
            }
            timeline_layer_row(app, ui, &ctx, layer, label_w, bar_w, TimelineView { start: view_start, span: view_span });
        }
        if let Some(layer_id) = ctx.selected {
            Divider::horizontal().show(ui);
            Text::new(tl!("Keyframes")).shade(Shade::Muted).show(ui);
            let selected_matches = needle.is_empty()
                || layer_by_id(&ctx.layers, layer_id).and_then(|l| l["name"].as_str()).is_none_or(|name| name.to_lowercase().contains(&needle));
            let animated: Vec<&Value> = ctx
                .props
                .iter()
                .filter(|p| p["animated"].as_bool().unwrap_or(false))
                .filter(|p| {
                    selected_matches
                        || p["name"].as_str().unwrap_or("").to_lowercase().contains(&needle)
                        || p["path"].as_str().unwrap_or("").to_lowercase().contains(&needle)
                })
                .collect();
            if animated.is_empty() {
                Text::new(tl!("Key an animatable property at the playhead to see its keys here.")).shade(Shade::Muted).show(ui);
            } else {
                let _ = layer_id;
                for prop in animated {
                    timeline_prop_row(app, ui, &ctx, prop, label_w, bar_w, TimelineView { start: view_start, span: view_span });
                }
            }
        }
    });
    if ctx.doc.is_some() {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.timeline_target = Some(ctx.target_id);
            st.timeline_start = view_start;
            st.timeline_span = view_span;
            st.timeline_search = search;
            st.timeline_hide_shy = hide_shy;
        });
    }
}

pub fn tracker_panel(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    let Some(ctx) = context(app) else {
        let mut child = super::padded_body(ui, rect);
        use craft::ui::contract::Show as _;
        super::empty_state(tl!("Select a clip or composition to track motion")).show(&mut child);
        return;
    };
    let mut body = super::padded_body(ui, rect);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
        Row::new().fill_width().align(craft::ui::layout::RowAlign::SpaceBetween).show(ui, |ui, _| {
            Text::new(tl!("Tracker")).role(TypeRole::Heading).show(ui);
            if let Some(layer) = ctx.selected.and_then(|id| layer_by_id(&ctx.layers, id)) {
                Text::new(layer["name"].as_str().unwrap_or("Layer").to_string()).shade(Shade::Muted).automation_key("compositing.tracker.layer").show(ui);
            }
        });
        let Some(layer_id) = ctx.selected else {
            Text::new(tl!("Select a layer to track.")).shade(Shade::Muted).show(ui);
            return;
        };
        if ctx.doc.is_none() {
            Text::new(tl!("Enable layer compositing to track motion.")).shade(Shade::Muted).show(ui);
            return;
        }
        let kind = STATE.with(|s| s.borrow().tracker_kind.clone());
        let mut track_rotation = STATE.with(|s| s.borrow().tracker_rotation);
        let mut track_scale = STATE.with(|s| s.borrow().tracker_scale);
        let kinds = ["Transform", "Stabilize", "Affine", "Perspective", "Raw"];
        let entries: Vec<Entry<String>> = kinds.iter().map(|k| Entry::new((*k).to_string(), (*k).to_string())).collect();
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            if let Some(pick) =
                Select::new(tl!("Track type"), Bind::given(kind.clone()), &entries).automation_key("compositing.tracker.kind").show(ui).value().cloned()
                && pick != kind
            {
                STATE.with(|s| s.borrow_mut().tracker_kind = pick);
            }
            let shape_supported = matches!(kind.as_str(), "Transform" | "Stabilize");
            let _ = Checkbox::new(Bind::bound(&mut track_rotation))
                .label(tl!("Rotation"))
                .enabled(shape_supported)
                .automation_key("compositing.tracker.rotation")
                .show(ui);
            let _ =
                Checkbox::new(Bind::bound(&mut track_scale)).label(tl!("Scale")).enabled(shape_supported).automation_key("compositing.tracker.scale").show(ui);
            if Button::new(tl!("Add tracker")).variant(craft::theme::Variant::PRIMARY).automation_key("compositing.tracker.add").show(ui).clicked()
                && let Some(v) = run(
                    app,
                    "compositing.tracker.add",
                    target_with(&ctx.target, json!({"layer": layer_id, "kind": kind, "rotation": track_rotation, "scale": track_scale})),
                )
                && let Some(uid) = v["uid"].as_u64()
            {
                STATE.with(|s| s.borrow_mut().selected_tracker = Some(uid));
            }
        });
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.tracker_rotation = track_rotation;
            st.tracker_scale = track_scale;
        });
        if ctx.trackers.is_empty() {
            Text::new(tl!("Add a tracker to follow feature points or stabilize the layer.")).shade(Shade::Muted).show(ui);
            return;
        }
        let selected_tracker = STATE.with(|s| s.borrow().selected_tracker);
        for tracker in &ctx.trackers {
            let uid = tracker["uid"].as_u64().unwrap_or(0);
            let name = tracker["name"].as_str().unwrap_or("Tracker");
            let kind_label = tracker["kindLabel"].as_str().unwrap_or("Transform");
            let points = tracker["points"].as_array().map(Vec::len).unwrap_or(0);
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                if Button::new(tlf!("{name} · {kind}", name = name, kind = kind_label))
                    .variant(if selected_tracker == Some(uid) { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                    .automation_key(format!("compositing.tracker.{uid}"))
                    .show(ui)
                    .clicked()
                {
                    STATE.with(|s| s.borrow_mut().selected_tracker = Some(uid));
                }
                Text::new(tlf!("{n} points", n = points)).shade(Shade::Muted).show(ui);
            });
        }
        if let Some(tracker) = selected_tracker.and_then(|uid| ctx.trackers.iter().find(|t| t["uid"].as_u64() == Some(uid))) {
            let uid = tracker["uid"].as_u64().unwrap_or(0);
            let target = STATE.with(|s| s.borrow().tracker_target).filter(|id| ctx.layers.iter().any(|l| l["id"].as_u64() == Some(*id))).unwrap_or(layer_id);
            let target_entries: Vec<Entry<u64>> = ctx
                .layers
                .iter()
                .filter_map(|l| {
                    let id = l["id"].as_u64()?;
                    let name = l["name"].as_str().unwrap_or("Layer");
                    Some(Entry::new(id, format!("{name} · {}", l["kind"].as_str().unwrap_or("layer"))))
                })
                .collect();
            Row::new().fill_width().wrap(true).show(ui, |ui, _| {
                if let Some(pick) = Select::new(tl!("Target layer"), Bind::given(target), &target_entries)
                    .automation_key("compositing.tracker.target")
                    .show(ui)
                    .value()
                    .copied()
                    && pick != target
                {
                    STATE.with(|s| s.borrow_mut().tracker_target = Some(pick));
                }
                if Button::new(tl!("Track")).variant(craft::theme::Variant::PRIMARY).automation_key("compositing.tracker.track").show(ui).clicked() {
                    run(app, "compositing.tracker.track", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "frames": 8})));
                }
                if Button::new(tl!("Apply to layer")).variant(craft::theme::Variant::GHOST).automation_key("compositing.tracker.apply").show(ui).clicked() {
                    run(app, "compositing.tracker.apply", target_with(&ctx.target, json!({"layer": layer_id, "uid": uid, "target": target})));
                }
                if Button::new(tl!("Add stabilization effect"))
                    .variant(craft::theme::Variant::GHOST)
                    .automation_key("compositing.tracker.stabilize")
                    .show(ui)
                    .clicked()
                {
                    run(app, "compositing.tracker.stabilize", target_with(&ctx.target, json!({"layer": layer_id})));
                }
            });
        }
        let tracker_props: Vec<&Value> = ctx.props.iter().filter(|p| p["path"].as_str().is_some_and(|path| path.starts_with("motionTrackers/"))).collect();
        if !tracker_props.is_empty() {
            Divider::horizontal().show(ui);
            let state_key = format!("compositing:tracker-props:{}:{layer_id}", ctx.target_id);
            let mut open = !app.ui.collapsed_fx.contains(&state_key);
            Section::new(tl!("Track Points")).automation_key("compositing.section.trackPoints").open(Bind::bound(&mut open)).show(ui, |ui, _| {
                for prop in &tracker_props {
                    property_ui(ui, app, &ctx, layer_id, prop);
                }
            });
            if open {
                app.ui.collapsed_fx.retain(|k| k != &state_key);
            } else if !app.ui.collapsed_fx.contains(&state_key) {
                app.ui.collapsed_fx.push(state_key);
            }
        }
    });
}

pub fn effects_browser(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    let mut body = super::padded_body(ui, rect);
    let (mut query, mut category) = STATE.with(|s| {
        let st = s.borrow();
        (st.browser_query.clone(), st.browser_category.clone())
    });
    let cat = catalog();
    let categories: Vec<String> = cat["categories"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
    if category != "All" && !categories.contains(&category) {
        category = "All".to_string();
    }
    let ctx = context(app);
    let ui = &mut body;
    {
        Text::new(tl!("Compositing Effects")).role(TypeRole::Heading).show(ui);
        let search = TextField::search(tl!("Search compositing effects"), Bind::bound(&mut query))
            .placeholder(tl!("Search compositing effects"))
            .sizing(Sizing::FillWidth)
            .automation_key("compositing.effects.search")
            .show(ui);
        let _ = search;
        STATE.with(|s| s.borrow_mut().browser_query = query.clone());
        let mut entries = vec![Entry::new("All".to_string(), tl!("All categories").to_string())];
        entries.extend(categories.iter().map(|name| Entry::new(name.clone(), name.clone())));
        if let Some(pick) = Select::new(tl!("Category"), Bind::given(category.clone()), &entries)
            .sizing(Sizing::FillWidth)
            .automation_key("compositing.effects.category")
            .show(ui)
            .value()
            .cloned()
            && pick != category
        {
            category = pick;
            STATE.with(|s| s.borrow_mut().browser_category = category.clone());
        }
        if let Some(ctx) = ctx.as_ref()
            && let Some(layer) = ctx.selected.and_then(|id| layer_by_id(&ctx.layers, id))
        {
            Text::new(tlf!("Add to {name}", name = layer["name"].as_str().unwrap_or("Layer")))
                .shade(Shade::Muted)
                .automation_key("compositing.effects.target")
                .show(ui);
        } else {
            Text::new(tl!("Select a layer to add an effect.")).shade(Shade::Muted).automation_key("compositing.effects.target").show(ui);
        }
        let needle = query.trim().to_lowercase();
        let mut filtered: Vec<(String, String, String)> = Vec::new();
        if let Some(effects) = cat["effects"].as_array() {
            for fx in effects {
                let id = fx["id"].as_str().unwrap_or("");
                let name = fx["name"].as_str().unwrap_or(id);
                let cat_name = fx["category"].as_str().unwrap_or("");
                if category != "All" && cat_name != category {
                    continue;
                }
                if !needle.is_empty() {
                    let hay = format!("{id} {name} {cat_name}").to_lowercase();
                    if !hay.contains(&needle) {
                        continue;
                    }
                }
                filtered.push((id.to_string(), name.to_string(), cat_name.to_string()));
            }
        }
        Text::new(tlf!("{count} effects", count = filtered.len())).shade(Shade::Muted).automation_key("compositing.effects.count").show(ui);
        let mut clicked: Option<String> = None;
        egui::ScrollArea::vertical().id_salt("compositing.effects.list").auto_shrink([false, false]).show_rows(ui, 26.0, filtered.len(), |ui, range| {
            for i in range {
                let (id, name, cat_name) = &filtered[i];
                let label = format!("{name} · {cat_name}");
                if Button::new(label)
                    .variant(craft::theme::Variant::GHOST)
                    .sizing(Sizing::FillWidth)
                    .automation_key(format!("compositing.effect.item.{id}"))
                    .show(ui)
                    .clicked()
                {
                    clicked = Some(id.clone());
                }
            }
        });
        if let Some(id) = clicked {
            if let Some(ctx) = ctx.as_ref()
                && let Some(layer_id) = ctx.selected
                && ctx.doc.is_some()
            {
                run(app, "compositing.effect.add", target_with(&ctx.target, json!({"layer": layer_id, "effect": id})));
            } else {
                app.ui.status = tl!("Select a compositing layer first").to_string();
            }
        }
    }
}
