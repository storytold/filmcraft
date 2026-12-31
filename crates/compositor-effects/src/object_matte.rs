//! Object Matte (Effect ▸ Matte): isolate one object from a click, and follow it through the
//! shot (After Effects 26.2's Object Matte, from its public description: pick an object with a
//! point, optionally a box around it, and get a matte that tracks it).
//!
//! The prompt is the **Object Point** (layer pixels) and, with **Use Box**, a box around the
//! object. On the **Reference Frame** it is segmented by the same engine as Roto Brush: the
//! trained model chosen in Settings ▸ Roto Brush (MobileSAM, `effectcraft_segment`) when one is
//! installed, the classical graph cut otherwise. The model gets the point as a foreground point
//! and the box as its box prompt; the graph cut gets the point as a foreground stroke and the
//! box's edges (without a box, the layer's border) as background strokes. With **Track Object** the
//! matte is then carried frame by frame up to **Frames Before** / **Frames After** away (optical
//! flow, re-segmented by the model prompted with the carried matte); without it every frame is
//! segmented on its own from the prompt (useful when the point is animated).
//!
//! Like Roto Brush, the segmentation is derived data in Roto Brush's content-keyed cache
//! ([`crate::roto::cached`]): the chain seed holds the engine-maintained Input Key (what the
//! frames are made of), the layer size, the frame rate, the mode and the model, and every
//! frame's key the prompt, so edits upstream or to the prompt recompute it and undo never sees a
//! stale matte. The engine fills that cache in a background job (`objectMatte.propagate`,
//! outward from the reference frame over [`job_frames`]) and **Freeze** (`objectMatte.freeze`)
//! stores the final mattes in the hidden **Frozen** parameter ([`FrozenCache`], as Roto Brush
//! does): they are used, without segmenting, while [`frozen_key`] still matches. **Feather**,
//! **Contrast** and **Shift Edge** shape the matte, **Invert** keeps everything but the object
//! and **View ▸ Matte** shows the matte in grey.

use std::sync::Arc;

use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use effectcraft_raster::Image;
use effectcraft_segment::MaskModel;
use effectcraft_track::roto::refine::MatteParams;
use effectcraft_track::roto::{FrameSeg, RotoData, SegOpts, Stroke, StrokeKind, rle};
use rayon::prelude::*;

use crate::roto::{self, Chain, FROZEN, FrozenCache, INPUT_KEY};
use crate::util::{b, f, fnv, s};
use crate::warp_stab::param;
use crate::{Buf, EffectCtx, EffectSpec, Params, num, p, popup, slider};

/// The effect's id.
pub const ID: &str = "ec.matte.objectmatte";

/// Display names of the instance's parameter groups.
pub const GROUPS: &[(&str, &str)] = &[("objectTracking", "Tracking"), ("objectMatte", "Matte")];

pub const VIEWS: [&str; 2] = ["Final Output", "Matte"];

/// Most frames a matte is carried from the reference frame each way.
pub const MAX_REACH: f64 = 600.0;
/// Default reach each way (frames).
pub const DEFAULT_REACH: f64 = 30.0;

/// Radius (layer pixels) of the foreground stroke the Object Point becomes.
const POINT_RADIUS: f64 = 3.0;
/// Radius (layer pixels) of the background strokes along the box / the layer's border.
const EDGE_RADIUS: f64 = 2.0;

pub fn specs() -> Vec<EffectSpec> {
    vec![EffectSpec {
        id: ID,
        name: "Object Matte",
        category: "Matte",
        params: vec![
            p("objectPoint", "Object Point", Value::Vec2([0.5, 0.5]), ParamUi::Point),
            p("useBox", "Use Box", Value::Bool(false), ParamUi::Checkbox),
            p("boxTopLeft", "Box Top Left", Value::Vec2([0.25, 0.25]), ParamUi::Point),
            p("boxBottomRight", "Box Bottom Right", Value::Vec2([0.75, 0.75]), ParamUi::Point),
            p("objectTracking/trackObject", "Track Object", Value::Bool(true), ParamUi::Checkbox),
            p("objectTracking/referenceFrame", "Reference Frame", num(0.0), ParamUi::Number),
            p("objectTracking/framesBefore", "Frames Before", num(DEFAULT_REACH), slider(0.0, MAX_REACH, 0.0, 120.0, 0)),
            p("objectTracking/framesAfter", "Frames After", num(DEFAULT_REACH), slider(0.0, MAX_REACH, 0.0, 120.0, 0)),
            p("objectMatte/feather", "Feather", num(0.0), slider(0.0, 100.0, 0.0, 20.0, 1)),
            p("objectMatte/contrast", "Contrast", num(0.0), slider(0.0, 100.0, 0.0, 100.0, 0)),
            p("objectMatte/shiftEdge", "Shift Edge", num(0.0), slider(-100.0, 100.0, -100.0, 100.0, 0)),
            p("invert", "Invert", Value::Bool(false), ParamUi::Checkbox),
            p("view", "View", Value::Enum(0), popup(&VIEWS)),
            p(INPUT_KEY, "Input Key", Value::Str(String::new()), ParamUi::Hidden),
            p(FROZEN, "Frozen", Value::Str(String::new()), ParamUi::Hidden),
        ],
        render,
        gpu: false,
        float: true,
    }]
}

fn v2(params: &Params, id: &str) -> Option<[f64; 2]> {
    let v = param(params, id)?.as_vec2();
    v.iter().all(|c| c.is_finite()).then_some(v)
}
/// A frame count parameter (finite, clamped to `lo..=hi`).
fn frames(params: &Params, id: &str, lo: f64, hi: f64) -> i64 {
    let v = f(params, id);
    if v.is_finite() { v.round().clamp(lo, hi) as i64 } else { 0 }
}

/// The reference frame (layer frame).
pub fn reference_frame(params: &Params) -> i64 {
    frames(params, "objectTracking/referenceFrame", -1e9, 1e9)
}

/// Frames Before / After (finite, clamped to `0..=MAX_REACH`).
pub fn reach(params: &Params) -> [i64; 2] {
    [frames(params, "objectTracking/framesBefore", 0.0, MAX_REACH), frames(params, "objectTracking/framesAfter", 0.0, MAX_REACH)]
}

/// Whether the matte is carried from the reference frame (else every frame is segmented on its
/// own).
pub fn tracks(params: &Params) -> bool {
    b(params, "objectTracking/trackObject")
}

/// The prompt as Roto Brush strokes on layer frame `frame`: the Object Point as a foreground
/// stroke; the box as a box stroke (the model's box prompt) with a model, its edges as
/// background strokes for the graph cut without one; without a box, the layer's border when
/// there is no model (the graph cut needs background samples; a model does not, and a border
/// stroke would cut objects touching the frame edge). `None` when the point is unusable.
pub fn prompt_strokes(params: &Params, layer_size: [f64; 2], frame: i64, with_model: bool) -> Option<Vec<Stroke>> {
    let [w, h] = layer_size;
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return None;
    }
    let pt = v2(params, "objectPoint")?;
    let inside = |q: [f64; 2]| q[0] >= 0.0 && q[1] >= 0.0 && q[0] <= w && q[1] <= h;
    if !inside(pt) {
        return None;
    }
    let mut out = vec![Stroke { kind: StrokeKind::Fg, frame, radius: POINT_RADIUS, points: vec![pt], object: 0 }];
    let rect = |x0: f64, y0: f64, x1: f64, y1: f64| vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
    let boxed = b(params, "useBox").then(|| Some((v2(params, "boxTopLeft")?, v2(params, "boxBottomRight")?))).flatten();
    match boxed {
        Some((a, c)) => {
            let (x0, x1) = (a[0].min(c[0]).clamp(0.0, w), a[0].max(c[0]).clamp(0.0, w));
            let (y0, y1) = (a[1].min(c[1]).clamp(0.0, h), a[1].max(c[1]).clamp(0.0, h));
            // The point must lie inside the box, clear of its edges, for the box to mean anything.
            let m = POINT_RADIUS + EDGE_RADIUS;
            if pt[0] - m <= x0 || pt[0] + m >= x1 || pt[1] - m <= y0 || pt[1] + m >= y1 {
                return None;
            }
            out.push(if with_model {
                // The model takes the box itself as its box prompt.
                Stroke { kind: StrokeKind::Box, frame, radius: 0.0, points: vec![[x0, y0], [x1, y1]], object: 0 }
            } else {
                Stroke { kind: StrokeKind::Bg, frame, radius: EDGE_RADIUS, points: rect(x0, y0, x1, y1), object: 0 }
            });
        }
        None if !with_model => {
            let i = EDGE_RADIUS;
            if w <= 4.0 * i || h <= 4.0 * i {
                return None;
            }
            out.push(Stroke { kind: StrokeKind::Bg, frame, radius: EDGE_RADIUS, points: rect(i, i, w - i, h - i), object: 0 });
        }
        None => {}
    }
    Some(out)
}

/// The segmentation data the matte of layer frame `f` comes from: with Track Object, the prompt
/// on the reference frame and the span it is carried over; otherwise the prompt on `f` alone.
pub fn roto_data(params: &Params, layer_size: [f64; 2], f: i64, with_model: bool) -> Option<RotoData> {
    if tracks(params) {
        let base = reference_frame(params);
        let [before, after] = reach(params);
        let strokes = prompt_strokes(params, layer_size, base, with_model)?;
        Some(RotoData { base: Some(base), span: [base.saturating_sub(before), base.saturating_add(after)], strokes })
    } else {
        Some(RotoData { base: Some(f), span: [f, f], strokes: prompt_strokes(params, layer_size, f, with_model)? })
    }
}

/// Seed of the chain keys: what the frames are (the Input Key), the layer size, the frame rate,
/// the mode and the model. The prompt is in each frame's key.
pub fn seed(params: &Params, layer_size: [f64; 2], fps: f64, model: Option<&dyn MaskModel>) -> u64 {
    seed_of(params, layer_size, fps, model.map_or(effectcraft_segment::CLASSICAL, |m| m.info().id), s(params, INPUT_KEY))
}

/// [`seed`] for the model with id `model` ([`effectcraft_segment::CLASSICAL`]: no model).
fn seed_of(params: &Params, layer_size: [f64; 2], fps: f64, model: &str, input_key: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325;
    fnv(&mut h, ID.as_bytes());
    fnv(&mut h, input_key.as_bytes());
    for v in [layer_size[0], layer_size[1], fps] {
        fnv(&mut h, &v.to_bits().to_le_bytes());
    }
    fnv(&mut h, &[tracks(params) as u8]);
    fnv(&mut h, model.as_bytes());
    h
}

/// The layer frames a background job computes, outward from the reference frame: the tracked
/// span (Frames Before / After around it), clipped to `limits` (the layer's frames). Without
/// Track Object, the same frames, each segmented on its own.
pub fn job_frames(params: &Params, limits: [i64; 2]) -> Vec<i64> {
    let base = reference_frame(params);
    let [before, after] = reach(params);
    let (lo, hi) = (base.saturating_sub(before).max(limits[0]), base.saturating_add(after).min(limits[1]));
    if base < limits[0] || base > limits[1] {
        return vec![];
    }
    let mut v = vec![base];
    v.extend(base.saturating_add(1)..=hi);
    v.extend((lo..base).rev());
    v
}

/// The segmentation chain the matte of layer frame `f` comes from (`None`: no usable prompt).
pub fn chain(params: &Params, layer_size: [f64; 2], fps: f64, f: i64, scale: f64, model: Option<Arc<dyn MaskModel>>) -> Option<Chain> {
    let data = roto_data(params, layer_size, f, model.is_some())?;
    let keys = data.chain_keys(seed(params, layer_size, fps, model.as_deref()));
    Some(Chain { data: Arc::new(data), keys, opts: seg_opts(scale), refine_radius: 0.0, model, saved: None, show_object: 0 })
}

/// Frame `f`'s segmentation at full resolution, computing what is missing (the background
/// job's step). `None` outside the tracked span, without a prompt, or when cancelled.
pub fn ensure(
    params: &Params,
    layer_size: [f64; 2],
    fps: f64,
    f: i64,
    model: Option<Arc<dyn MaskModel>>,
    frame: &mut dyn FnMut(i64) -> Option<Arc<Image>>,
    cancel: &dyn Fn() -> bool,
) -> Option<Arc<FrameSeg>> {
    let ch = chain(params, layer_size, fps, f, 1.0, model)?;
    if !ch.data.in_span(f) {
        return None;
    }
    ch.ensure(f, frame, cancel)
}

/// The chain key of each of `frames` (what a computed segmentation is cached under).
pub fn frame_keys(params: &Params, layer_size: [f64; 2], fps: f64, frames: &[i64], model: Option<Arc<dyn MaskModel>>) -> Vec<(i64, u64)> {
    if tracks(params) {
        let Some(ch) = chain(params, layer_size, fps, 0, 1.0, model) else { return vec![] };
        return frames.iter().filter_map(|f| Some((*f, *ch.keys.get(f)?))).collect();
    }
    frames.iter().filter_map(|f| Some((*f, *chain(params, layer_size, fps, *f, 1.0, model.clone())?.keys.get(f)?))).collect()
}

/// What frozen mattes depend on: what the frames are (the seed: Input Key, size, rate, mode,
/// model), the prompt, the tracked span and the matte settings.
pub fn frozen_key(params: &Params, layer_size: [f64; 2], fps: f64, model: Option<&dyn MaskModel>) -> String {
    frozen_key_of(params, layer_size, fps, model.map_or(effectcraft_segment::CLASSICAL, |m| m.info().id), s(params, INPUT_KEY))
}

/// [`frozen_key`] for the model with id `model` ([`effectcraft_segment::CLASSICAL`]: no model).
fn frozen_key_of(params: &Params, layer_size: [f64; 2], fps: f64, model: &str, input_key: &str) -> String {
    let mut h = seed_of(params, layer_size, fps, model, input_key);
    let base = reference_frame(params);
    if let Some(st) = prompt_strokes(params, layer_size, base, model != effectcraft_segment::CLASSICAL) {
        fnv(&mut h, serde_json::to_string(&st).unwrap_or_default().as_bytes());
    }
    for v in [base, reach(params)[0], reach(params)[1]] {
        fnv(&mut h, &v.to_le_bytes());
    }
    fnv(&mut h, format!("{:?}", matte_params(params)).as_bytes());
    format!("{h:016x}")
}

fn known_models() -> impl Iterator<Item = &'static str> {
    std::iter::once(effectcraft_segment::CLASSICAL).chain(effectcraft_segment::MODELS.iter().map(|m| m.id))
}

/// Reassign the Input Key of a freeze whose matte settings and original key still match.
/// The native-project importer does this after reassigning the IDs of otherwise unchanged inputs.
pub fn rekey_frozen_input(params: &Params, layer_size: [f64; 2], fps: f64, input_key: &str, media_fingerprint: &str) -> Option<String> {
    let mut cache = FrozenCache::from_json(s(params, FROZEN))?;
    if cache.media_fingerprint.as_deref().unwrap_or_default() != media_fingerprint {
        return None;
    }
    let old_input = s(params, INPUT_KEY);
    let model = known_models().find(|id| cache.key == frozen_key_of(params, layer_size, fps, id, old_input))?;
    cache.key = frozen_key_of(params, layer_size, fps, model, input_key);
    Some(cache.to_json())
}

/// Whether the instance is frozen (has frozen mattes).
pub fn is_frozen(params: &Params) -> bool {
    !s(params, FROZEN).is_empty()
}

enum FrozenMatch {
    Missing,
    /// The saved key no longer matches, or the payload does not parse or is not on the layer's
    /// grid. A frame whose matte does not decode is found only when that frame is decoded.
    Stale,
    Current(Arc<ParsedFreeze>),
}

fn frozen_match(params: &Params, layer_size: [f64; 2], fps: f64, model: Option<&dyn MaskModel>) -> FrozenMatch {
    let j = s(params, FROZEN);
    if j.is_empty() {
        return FrozenMatch::Missing;
    }
    let Some(saved) = parsed_on_grid(j, layer_size) else { return FrozenMatch::Stale };
    if frozen_key_matches(&saved.cache.key, params, layer_size, fps, model) { FrozenMatch::Current(saved) } else { FrozenMatch::Stale }
}

fn frozen_key_matches(key: &str, params: &Params, layer_size: [f64; 2], fps: f64, model: Option<&dyn MaskModel>) -> bool {
    key == frozen_key(params, layer_size, fps, model) || known_models().any(|id| key == frozen_key_of(params, layer_size, fps, id, s(params, INPUT_KEY)))
}

/// What the Frozen parameter holds for a layer of `layer_size` ([`saved_freeze`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedFreeze {
    /// The instance is not frozen.
    Missing,
    /// The payload cannot be used: it does not parse, it is not on the layer's grid, or a
    /// frame's matte does not decode. The renderer uses a live matte, as for a stale key (for a
    /// frame whose matte does not decode, only for that frame).
    Malformed,
    /// A payload whose mattes all decode on the layer's grid, saved under this key ([`frozen_key`]).
    Key(String),
}

/// Read and check the whole Frozen parameter, for the status of the freeze. The renderer checks
/// less: it decodes only the frame it renders, so a frame that does not decode is a live matte
/// for that frame only. The payload is parsed once per content, and its mattes are decoded once
/// per content, only when it is on the layer's grid; later calls with the same content only hash
/// it. This decodes every frame on first use, so call it off the render path.
pub fn saved_freeze(params: &Params, layer_size: [f64; 2]) -> SavedFreeze {
    let j = s(params, FROZEN);
    if j.is_empty() {
        return SavedFreeze::Missing;
    }
    usable_freeze(j, layer_size).map_or(SavedFreeze::Malformed, |saved| SavedFreeze::Key(saved.cache.key.clone()))
}

/// Whether `saved` ([`saved_freeze`]) cannot be used with the evaluated inputs and matte
/// settings `params`: a malformed payload, or a key that no longer matches.
pub fn saved_freeze_mismatch(saved: &SavedFreeze, params: &Params, layer_size: [f64; 2], fps: f64) -> bool {
    match saved {
        SavedFreeze::Missing => false,
        SavedFreeze::Malformed => true,
        SavedFreeze::Key(key) => !frozen_key_matches(key, params, layer_size, fps, roto::installed_model().as_deref()),
    }
}

/// Whether the renderer makes a live matte for layer frame `f` with `params`, were the saved
/// freeze unusable: the prompt is usable and `f` is inside the tracked span. Outside it, or
/// without a prompt, the frame has no matte (or passes the layer) whatever the freeze holds.
pub fn makes_live_matte(params: &Params, layer_size: [f64; 2], f: i64) -> bool {
    roto_data(params, layer_size, f, roto::installed_model().is_some()).is_some_and(|data| data.in_span(f))
}

/// Whether a saved freeze is malformed or no longer matches the evaluated inputs and matte settings.
pub fn frozen_settings_mismatch(params: &Params, layer_size: [f64; 2], fps: f64) -> bool {
    saved_freeze_mismatch(&saved_freeze(params, layer_size), params, layer_size, fps)
}

/// Frame `f`'s frozen matte on a `w`×`h` grid, when the instance is frozen, the mattes still
/// match ([`frozen_key`]) and `f` is one of them. The mattes match under the session's `model`
/// or under the model that froze them (which this session may not have loaded, e.g. a fresh
/// headless render): frozen mattes need no segmentation.
pub fn frozen_alpha(params: &Params, layer_size: [f64; 2], fps: f64, f: i64, w: usize, h: usize, model: Option<&dyn MaskModel>) -> Option<Vec<f32>> {
    let FrozenMatch::Current(saved) = frozen_match(params, layer_size, fps, model) else { return None };
    decode_frozen(&saved.cache, layer_size, f, w, h)
}

/// The pixels of one frozen plane (`None` when the stored size cannot be a plane).
fn frozen_plane_len(fc: &FrozenCache) -> Option<usize> {
    let [fw, fh] = fc.size;
    let n = fw.checked_mul(fh)?;
    (fw > 0 && fh > 0 && n <= rle::MAX_PLANE_BYTES).then_some(n)
}

fn decode_frozen(fc: &FrozenCache, layer_size: [f64; 2], f: i64, w: usize, h: usize) -> Option<Vec<f32>> {
    let fr = fc.frames.get(&f)?;
    let [fw, fh] = fc.size;
    let expected = frozen_plane_len(fc)?;
    // Only the layer's own full-resolution grid (see Roto Brush's frozen mattes).
    if fc.size != roto::frozen_grid(layer_size) {
        return None;
    }
    let a = rle::decode_bounded(&fr.a, expected)?;
    if a.len() != expected {
        return None;
    }
    let af: Vec<f32> = a.iter().map(|v| *v as f32 / 255.0).collect();
    if fw == w && fh == h {
        return Some(af);
    }
    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let (sx, sy) = ((x as f64 + 0.5) * fw as f64 / w as f64, (y as f64 + 0.5) * fh as f64 / h as f64);
            out[y * w + x] = effectcraft_track::roto::matting::sample(&af, fw, fh, sx, sy);
        }
    }
    Some(out)
}

/// A parsed Frozen parameter and, once checked, whether every frame's matte decodes to one
/// plane of its stored size. The check is the status path's ([`usable_freeze`]) and only runs
/// for a freeze on the layer's grid, so the size a project file claims never sets how much is decoded.
struct ParsedFreeze {
    cache: FrozenCache,
    frames_decode: std::sync::OnceLock<bool>,
}

/// The parsed Frozen parameter (parsed once per content, nothing decoded).
fn parsed_freeze(j: &str) -> Option<Arc<ParsedFreeze>> {
    static C: crate::util::JsonCache<ParsedFreeze> = std::sync::OnceLock::new();
    crate::util::parsed(&C, j, 8, |j| Some(ParsedFreeze { cache: FrozenCache::from_json(j)?, frames_decode: Default::default() }))
}

/// The parsed Frozen parameter `j` when it holds no frames or its frames are on the layer's grid
/// (`None`: malformed). Nothing is decoded: this is the check of the render, which decodes (and
/// so checks) only the frame it uses ([`decode_frozen`]), never every frame of the freeze.
fn parsed_on_grid(j: &str, layer_size: [f64; 2]) -> Option<Arc<ParsedFreeze>> {
    let saved = parsed_freeze(j)?;
    if !saved.cache.frames.is_empty() && saved.cache.size != roto::frozen_grid(layer_size) {
        return None;
    }
    Some(saved)
}

/// The Frozen parameter `j` when all its mattes can be used on the layer's grid (`None`:
/// malformed), for the status of the freeze. A freeze that holds no frames has no grid to
/// check. Any other size than the layer's grid is refused before a plane is decoded, and the
/// mattes are decoded once per content. The render does not call this ([`parsed_on_grid`]).
fn usable_freeze(j: &str, layer_size: [f64; 2]) -> Option<Arc<ParsedFreeze>> {
    let saved = parsed_on_grid(j, layer_size)?;
    if saved.cache.frames.is_empty() {
        return Some(saved);
    }
    let decodes = *saved.frames_decode.get_or_init(|| {
        frozen_plane_len(&saved.cache).is_some_and(|n| saved.cache.frames.par_iter().all(|(_, fr)| rle::decode_bounded(&fr.a, n).is_some_and(|a| a.len() == n)))
    });
    decodes.then_some(saved)
}

/// Segmentation settings at `scale` (Roto Brush's defaults).
fn seg_opts(scale: f64) -> SegOpts {
    SegOpts { scale, search_radius: 15.0, motion_threshold: 10.0, motion_damping: 20.0, best: false }
}

/// Matte settings: Feather, Contrast, Shift Edge (no Refine Edge band).
pub fn matte_params(params: &Params) -> MatteParams {
    let num = |id: &str| {
        let v = f(params, id);
        if v.is_finite() { v } else { 0.0 }
    };
    MatteParams {
        rb_feather: num("objectMatte/feather").clamp(0.0, 100.0),
        rb_contrast: num("objectMatte/contrast").clamp(0.0, 100.0),
        rb_shift: num("objectMatte/shiftEdge").clamp(-100.0, 100.0),
        decontaminate: false,
        ..MatteParams::default()
    }
}

/// What a frame's matte is: the object's alpha on the layer grid, or why there is none.
#[derive(Clone, Debug, PartialEq)]
pub enum FrameMatte {
    /// The object's alpha (0–1) on the frame's layer grid.
    Alpha(Vec<f32>),
    /// The prompt is unusable (point outside the layer, outside the box…): the layer passes.
    NoPrompt,
    /// The frame is beyond the tracked range, or its matte could not be computed.
    Outside,
}

/// The layer grid and timing used to compute one object matte.
pub struct MatteFrame<'a> {
    pub layer_size: [f64; 2],
    pub fps: f64,
    pub frame: i64,
    pub scale: f64,
    pub img: &'a Image,
}

/// Compute the object's alpha for one layer frame, loading other frames on the same grid as needed.
pub fn frame_matte(
    params: &Params,
    input: &MatteFrame<'_>,
    model: Option<Arc<dyn MaskModel>>,
    frame: &mut dyn FnMut(i64) -> Option<Arc<Image>>,
    cancel: &dyn Fn() -> bool,
) -> FrameMatte {
    let MatteFrame { layer_size, fps, frame: f, scale, img } = *input;
    let Some(chain) = chain(params, layer_size, fps, f, scale, model) else { return FrameMatte::NoPrompt };
    if !chain.data.in_span(f) {
        return FrameMatte::Outside;
    }
    let Some(seg) = chain.ensure(f, frame, cancel) else { return FrameMatte::Outside };
    let (w, h) = (img.width as usize, img.height as usize);
    let seg = if seg.w == w && seg.h == h { (*seg).clone() } else { roto::resample(&seg, w, h) };
    FrameMatte::Alpha(roto::final_alpha(img, &seg, None, None, &matte_params(params), 0.0, scale))
}

fn render(ctx: &EffectCtx, buf: Buf) -> Buf {
    if ctx.adjustment {
        return buf;
    }
    let fps = ctx.fps();
    let f = roto::frame_of(ctx.time, fps);
    let sc = if buf.scale > 0.0 { buf.scale } else { 1.0 };
    let img = Arc::new(roto::layer_grid(&buf, ctx.layer_size));
    let (w, h) = (img.width as usize, img.height as usize);
    let host = ctx.env.host;
    let effects = ctx.env.effect_index;
    let layer_size = ctx.layer_size;
    let me = img.clone();
    let mut frame = |g: i64| -> Option<Arc<Image>> {
        if g == f {
            return Some(me.clone());
        }
        let other = host?.self_at(g as f64 / fps, effects)?;
        let im = roto::layer_grid(&other, layer_size);
        (im.width as usize == w && im.height as usize == h).then(|| Arc::new(im))
    };
    let model = roto::installed_model();
    // Frozen mattes are used as they are (no segmentation). `saved_unusable`: a saved matte
    // exists for this frame but cannot be used, so a live matte would stand in for it.
    let (frozen, saved_unusable) = match frozen_match(ctx.params, layer_size, fps, model.as_deref()) {
        FrozenMatch::Current(saved) => {
            let alpha = decode_frozen(&saved.cache, layer_size, f, w, h);
            let unusable = alpha.is_none() && saved.cache.frames.contains_key(&f);
            (alpha, unusable)
        }
        FrozenMatch::Missing => (None, false),
        FrozenMatch::Stale => (None, true),
    };
    if let Some(a) = frozen {
        return compose(&buf, Some(&a), w, h, b(ctx.params, "invert"), param(ctx.params, "view").map(Value::as_enum).unwrap_or(0) == 1);
    }
    let alpha = match frame_matte(ctx.params, &MatteFrame { layer_size, fps, frame: f, scale: sc, img: &img }, model, &mut frame, &|| false) {
        FrameMatte::Alpha(a) if a.len() == w * h => {
            // Only a live matte actually used in place of the saved one is reported: outside
            // the tracked span or without a usable prompt there is none.
            if saved_unusable && let Some(host) = host {
                host.note_object_matte_mismatch();
            }
            Some(a)
        }
        FrameMatte::NoPrompt => return buf,
        _ => None,
    };
    compose(&buf, alpha.as_deref(), w, h, b(ctx.params, "invert"), param(ctx.params, "view").map(Value::as_enum).unwrap_or(0) == 1)
}

/// The output: the input keyed by the matte (`None`: no object, all zero), or the matte itself.
fn compose(buf: &Buf, alpha: Option<&[f32]>, w: usize, h: usize, invert: bool, view_matte: bool) -> Buf {
    let (ox, oy) = (buf.offset[0].round() as i64, buf.offset[1].round() as i64);
    let mut out = Buf { img: Image::new(buf.img.width, buf.img.height), offset: buf.offset, scale: buf.scale };
    out.img.rows_mut().for_each(|(by, row)| {
        for (bx, px) in row.iter_mut().enumerate() {
            let (x, y) = (bx as i64 - ox, by as i64 - oy);
            let a = if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
                alpha.and_then(|a| a.get(y as usize * w + x as usize)).copied().unwrap_or(0.0)
            } else {
                0.0
            };
            let a = if invert { 1.0 - a } else { a }.clamp(0.0, 1.0);
            let src = buf.img.get(bx as i64, by as i64);
            *px = if view_matte {
                let v = a * src[3];
                [v, v, v, 1.0]
            } else {
                [src[0] * a, src[1] * a, src[2] * a, src[3] * a]
            };
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectEnv, EffectHost, LayerPixels};

    /// The saved key is read from the serialized payload; a key that is not one this instance
    /// could have written reads as a freeze that needs replacing.
    #[test]
    fn reads_the_frozen_key_from_the_serialized_header() {
        let mut p = params(&[]);
        let cache = FrozenCache { key: "0123456789abcdef".into(), ..Default::default() };
        p.values.insert(FROZEN.into(), Value::Str(cache.to_json()));
        assert_eq!(saved_freeze(&p, [100.0, 80.0]), SavedFreeze::Key(cache.key.clone()));
        p.values.insert(FROZEN.into(), Value::Str(r#"{"key":"not a hex key"}"#.into()));
        assert!(frozen_settings_mismatch(&p, [100.0, 80.0], 25.0));
    }

    /// A red disk of radius 15 moving 2 px a frame right over a textured blue background
    /// (100×80, 25 fps), plus a still green square in the corner.
    fn frame_at(fi: i64) -> Image {
        let c = [40.0 + 2.0 * fi as f64, 40.0];
        let mut img = Image::new(100, 80);
        for y in 0..80 {
            for x in 0..100 {
                let d = ((x as f64 + 0.5 - c[0]).hypot(y as f64 + 0.5 - c[1])) - 15.0;
                let a = (0.5 - d).clamp(0.0, 1.0) as f32;
                let tex = ((x * 7 + y * 13) % 9) as f32 / 60.0;
                let bg = if x >= 80 && y >= 60 { [0.1, 0.8, 0.2] } else { [0.1, 0.4 + tex, 0.7] };
                let fg = [0.85 + tex, 0.2, 0.1];
                img.set(x, y, [fg[0] * a + bg[0] * (1.0 - a), fg[1] * a + bg[1] * (1.0 - a), fg[2] * a + bg[2] * (1.0 - a), 1.0]);
            }
        }
        img
    }
    fn frame_of_time(t: f64) -> Image {
        frame_at((t * 25.0 + 1e-6).floor() as i64)
    }

    #[derive(Default)]
    struct Seq {
        mismatch: std::sync::atomic::AtomicBool,
    }
    impl EffectHost for Seq {
        fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
            None
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
        fn self_at(&self, t: f64, _: usize) -> Option<Buf> {
            Some(Buf { img: frame_of_time(t), offset: [0.0; 2], scale: 1.0 })
        }
        fn note_object_matte_mismatch(&self) {
            self.mismatch.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn params(vals: &[(&str, Value)]) -> Params {
        let s = &specs()[0];
        let mut p = Params { values: s.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, [100.0, 80.0]))).collect() };
        for (k, v) in vals {
            p.values.insert(k.to_string(), v.clone());
        }
        p
    }

    fn run(p: &Params, fi: i64) -> Image {
        run_with_host(p, fi, &Seq::default())
    }

    fn run_with_host(p: &Params, fi: i64, host: &Seq) -> Image {
        let t = fi as f64 / 25.0 + 0.001;
        let ctx = EffectCtx {
            params: p,
            time: t,
            layer_size: [100.0, 80.0],
            seed: 1,
            adjustment: false,
            env: EffectEnv { host: Some(host), frame_rate: 25.0, ..Default::default() },
        };
        crate::apply(&specs()[0], &ctx, Buf { img: frame_of_time(t), offset: [0.0; 2], scale: 1.0 }).img
    }

    #[test]
    fn a_truncated_freeze_needs_replacing_and_render_reports_it() {
        let mut p = params(&[("objectPoint", Value::Vec2([40.0, 40.0]))]);
        let key = frozen_key(&p, [100.0, 80.0], 25.0, None);
        let mut cache = FrozenCache { key, size: [100, 80], ..Default::default() };
        for with_frame in [false, true] {
            if with_frame {
                cache.frames.insert(0, roto::freeze_frame(&[1.0; 100 * 80], &[]));
            }
            let mut truncated = cache.to_json();
            truncated.pop();
            p.values.insert(FROZEN.into(), Value::Str(truncated));
            assert!(frozen_settings_mismatch(&p, [100.0, 80.0], 25.0));

            let host = Seq::default();
            run_with_host(&p, 0, &host);
            assert!(host.mismatch.load(std::sync::atomic::Ordering::Relaxed));
        }
    }

    /// A payload that parses but cannot be used is not a valid freeze: the status asks for a
    /// refreeze and the render reports the live matte it uses instead, the same as for a stale key.
    #[test]
    fn a_malformed_freeze_needs_replacing_and_render_reports_it() {
        let mut p = params(&[("objectPoint", Value::Vec2([40.0, 40.0]))]);
        let key = frozen_key(&p, [100.0, 80.0], 25.0, None);
        let valid = FrozenCache { key, size: [100, 80], frames: [(0, roto::freeze_frame(&[1.0; 100 * 80], &[]))].into(), ..Default::default() };
        let json = valid.to_json();
        // Damage in the middle: the key at the start and the end of the frame map are intact.
        let broken_syntax = json.replacen("\"size\":", "\"size\";", 1);
        assert!(broken_syntax.starts_with(&json[..24]) && broken_syntax.ends_with(&json[json.len() - 8..]));
        let mut bad_base64 = valid.clone();
        bad_base64.frames.insert(0, roto::FrozenFrame { a: "!!!!".into(), b: String::new() });
        let mut short_plane = valid.clone();
        short_plane.frames.insert(0, roto::FrozenFrame { a: rle::encode(&[255; 10]), b: String::new() });
        // A plane that decodes, on another grid than the layer's.
        let wrong_grid = FrozenCache { size: [50, 40], frames: [(0, roto::freeze_frame(&[1.0; 50 * 40], &[]))].into(), ..valid.clone() };
        for (case, frozen) in [
            ("broken syntax", broken_syntax),
            ("invalid base64", bad_base64.to_json()),
            ("short RLE plane", short_plane.to_json()),
            ("wrong grid", wrong_grid.to_json()),
        ] {
            p.values.insert(FROZEN.into(), Value::Str(frozen));
            assert!(is_frozen(&p), "{case}");
            assert_eq!(saved_freeze(&p, [100.0, 80.0]), SavedFreeze::Malformed, "{case}");
            assert!(frozen_settings_mismatch(&p, [100.0, 80.0], 25.0), "{case}: the status must not read as a valid freeze");
            let host = Seq::default();
            run_with_host(&p, 0, &host);
            assert!(host.mismatch.load(std::sync::atomic::Ordering::Relaxed), "{case}: the render uses a live matte and says so");
        }
        // The intact payload is a valid freeze, used without a warning.
        p.values.insert(FROZEN.into(), Value::Str(json));
        assert!(matches!(saved_freeze(&p, [100.0, 80.0]), SavedFreeze::Key(_)));
        assert!(!frozen_settings_mismatch(&p, [100.0, 80.0], 25.0));
        let host = Seq::default();
        assert!(run_with_host(&p, 0, &host).data.iter().all(|px| px[3] > 0.99), "the frozen matte is used");
        assert!(!host.mismatch.load(std::sync::atomic::Ordering::Relaxed));
    }

    /// The render decodes only the frame it renders. Another frame that does not decode makes the
    /// status ask for a refreeze, but renders the good frame from the freeze without a warning,
    /// and the bad frame as a live matte with one.
    #[test]
    fn a_render_decodes_only_its_own_frame() {
        let mut p = params(&[("objectPoint", Value::Vec2([40.0, 40.0])), ("objectTracking/framesAfter", Value::Scalar(1.0))]);
        let key = frozen_key(&p, [100.0, 80.0], 25.0, None);
        let bad = roto::FrozenFrame { a: "!!!!".into(), b: String::new() };
        let frames = [(0, roto::freeze_frame(&[1.0; 100 * 80], &[])), (1, bad)].into();
        let json = FrozenCache { key, size: [100, 80], frames, ..Default::default() }.to_json();
        p.values.insert(FROZEN.into(), Value::Str(json.clone()));
        let host = Seq::default();
        assert!(run_with_host(&p, 0, &host).data.iter().all(|px| px[3] > 0.99), "the good frame is the frozen matte");
        assert!(!host.mismatch.load(std::sync::atomic::Ordering::Relaxed));
        assert!(parsed_freeze(&json).is_some_and(|saved| saved.frames_decode.get().is_none()), "the render checked no other frame");
        let host = Seq::default();
        run_with_host(&p, 1, &host);
        assert!(host.mismatch.load(std::sync::atomic::Ordering::Relaxed), "the bad frame is a live matte, and says so");
        assert_eq!(saved_freeze(&p, [100.0, 80.0]), SavedFreeze::Malformed);
    }

    /// The size a payload claims never decides how much is decoded: a freeze that is not on the
    /// layer's grid is refused before any plane is read, even when its one frame is a single run
    /// that would expand to the largest plane the format allows.
    #[test]
    fn a_freeze_off_the_layer_grid_is_refused_without_decoding() {
        // Declared length 2^28 (16384 × 16384) as one run of 255: LEB128 varints, then base64.
        let varint = [0x80, 0x80, 0x80, 0x80, 0x01];
        let plane: Vec<u8> = varint.iter().copied().chain([255]).chain(varint).collect();
        assert_eq!(1usize << 28, rle::MAX_PLANE_BYTES, "the claimed plane is the largest the format allows");
        let mut p = params(&[("objectPoint", Value::Vec2([40.0, 40.0]))]);
        let key = frozen_key(&p, [100.0, 80.0], 25.0, None);
        let frame = roto::FrozenFrame { a: rle::base64_encode(&plane), b: String::new() };
        let json = FrozenCache { key, size: [16384, 16384], frames: [(0, frame)].into(), ..Default::default() }.to_json();
        p.values.insert(FROZEN.into(), Value::Str(json.clone()));
        assert_eq!(saved_freeze(&p, [100.0, 80.0]), SavedFreeze::Malformed);
        assert!(frozen_settings_mismatch(&p, [100.0, 80.0], 25.0));
        assert!(parsed_freeze(&json).is_some_and(|saved| saved.frames_decode.get().is_none()), "no frame was decoded");
        let host = Seq::default();
        run_with_host(&p, 0, &host);
        assert!(host.mismatch.load(std::sync::atomic::Ordering::Relaxed), "the render falls back to a live matte and says so");
        assert!(parsed_freeze(&json).is_some_and(|saved| saved.frames_decode.get().is_none()), "the render decoded nothing either");
    }

    /// A stale freeze is reported only where a live matte replaces it. Outside the tracked span
    /// and without a usable prompt no live matte is made, so there is nothing to warn about.
    #[test]
    fn a_stale_freeze_warns_only_where_a_live_matte_is_used() {
        let mut p = params(&[("objectPoint", Value::Vec2([40.0, 40.0])), ("objectTracking/framesAfter", Value::Scalar(3.0))]);
        let frames = (0..=3).map(|f| (f, roto::freeze_frame(&[1.0; 100 * 80], &[]))).collect();
        let cache = FrozenCache { key: frozen_key(&p, [100.0, 80.0], 25.0, None), size: [100, 80], frames, ..Default::default() };
        p.values.insert(FROZEN.into(), Value::Str(cache.to_json()));
        let warns = |p: &Params, frame: i64| {
            let host = Seq::default();
            run_with_host(p, frame, &host);
            host.mismatch.load(std::sync::atomic::Ordering::Relaxed)
        };
        let mut stale = p.clone();
        stale.values.insert("objectMatte/feather".into(), Value::Scalar(1.0));
        assert!(frozen_settings_mismatch(&stale, [100.0, 80.0], 25.0));
        assert!(warns(&stale, 0), "inside the span the live matte stands in for the saved one");
        assert!(!warns(&stale, 6), "beyond Frames After there is no live matte either");
        let mut no_prompt = p.clone();
        no_prompt.values.insert("objectPoint".into(), Value::Vec2([-5.0, 40.0]));
        assert!(frozen_settings_mismatch(&no_prompt, [100.0, 80.0], 25.0));
        assert!(!warns(&no_prompt, 0), "an unusable prompt passes the layer through");
    }

    /// Pixels whose alpha disagrees with the disk centred at `cx` (1 px of slack at the edge).
    fn wrong(out: &Image, cx: f64) -> usize {
        let mut n = 0;
        for y in 0..80u32 {
            for x in 0..100u32 {
                let d = (x as f64 + 0.5 - cx).hypot(y as f64 + 0.5 - 40.0);
                let a = out.data[(y * 100 + x) as usize][3];
                if (d < 14.0 && a < 0.5) || (d > 16.0 && a > 0.5) {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn a_click_isolates_the_object_and_tracks_it() {
        let p = params(&[("objectPoint", Value::Vec2([40.0, 40.0]))]);
        // The reference frame: the disk, nothing else.
        let out = run(&p, 0);
        assert!(wrong(&out, 40.0) < 20, "{} wrong pixels on the reference frame", wrong(&out, 40.0));
        // Six frames on (carried through frames 1–5), the disk has moved 12 px and the matte with it.
        let out = run(&p, 6);
        assert!(wrong(&out, 52.0) < 30, "{} wrong pixels on frame 6", wrong(&out, 52.0));
        // Beyond Frames After: no matte.
        let p2 = params(&[("objectPoint", Value::Vec2([40.0, 40.0])), ("objectTracking/framesAfter", Value::Scalar(3.0))]);
        assert!(run(&p2, 6).data.iter().all(|px| px[3] == 0.0));
        // Invert keeps everything but the disk; View ▸ Matte shows it in grey, opaque.
        let inv = run(&params(&[("objectPoint", Value::Vec2([40.0, 40.0])), ("invert", Value::Bool(true))]), 0);
        assert!(inv.data[40 * 100 + 40][3] < 0.5 && inv.data[5 * 100 + 95][3] > 0.5);
        let m = run(&params(&[("objectPoint", Value::Vec2([40.0, 40.0])), ("view", Value::Enum(1))]), 0);
        assert!(m.data[40 * 100 + 40][0] > 0.5 && m.data[5 * 100 + 95][0] < 0.5 && m.data.iter().all(|px| px[3] == 1.0));
    }

    #[test]
    fn without_tracking_every_frame_follows_the_prompt() {
        // The point animated onto the disk at frame 9: frame 9 is segmented from it alone.
        let p = params(&[("objectPoint", Value::Vec2([58.0, 40.0])), ("objectTracking/trackObject", Value::Bool(false))]);
        let out = run(&p, 9);
        assert!(wrong(&out, 58.0) < 20, "{} wrong pixels", wrong(&out, 58.0));
    }

    #[test]
    fn a_box_and_bad_prompts() {
        // A box around the green square, the point in it: the square, not the disk.
        let p = params(&[
            ("objectPoint", Value::Vec2([90.0, 70.0])),
            ("useBox", Value::Bool(true)),
            ("boxTopLeft", Value::Vec2([74.0, 54.0])),
            ("boxBottomRight", Value::Vec2([100.0, 80.0])),
        ]);
        let out = run(&p, 0);
        assert!(out.data[70 * 100 + 90][3] > 0.5 && out.data[40 * 100 + 40][3] < 0.5);
        // Unusable prompts pass the layer through instead of failing: a point off the layer, a
        // non-finite point, a point outside its box.
        let src = frame_at(0);
        for vals in [
            vec![("objectPoint", Value::Vec2([-5.0, 40.0]))],
            vec![("objectPoint", Value::Vec2([f64::NAN, 40.0]))],
            vec![
                ("objectPoint", Value::Vec2([40.0, 40.0])),
                ("useBox", Value::Bool(true)),
                ("boxTopLeft", Value::Vec2([60.0, 10.0])),
                ("boxBottomRight", Value::Vec2([90.0, 30.0])),
            ],
        ] {
            let p = params(&vals);
            assert_eq!(run(&p, 0).data, src.data, "{vals:?}");
        }
        // A huge reference frame or reach doesn't overflow.
        let p = params(&[("objectTracking/referenceFrame", Value::Scalar(1e300)), ("objectTracking/framesBefore", Value::Scalar(f64::INFINITY))]);
        assert!(run(&p, 0).data.iter().all(|px| px[3] == 0.0));
    }

    /// A stand-in model (the weights are an optional download): a disk around the first
    /// foreground point, radius 15, so the test sees the model's answer in the matte.
    #[derive(Default)]
    struct Stub {
        calls: std::sync::atomic::AtomicUsize,
        /// The box prompt of the last call.
        bbox: std::sync::Mutex<Option<[f32; 4]>>,
    }
    impl MaskModel for Stub {
        fn info(&self) -> &'static effectcraft_segment::ModelInfo {
            &effectcraft_segment::MOBILE_SAM
        }
        fn segment(&self, _: &[[f32; 3]], w: usize, h: usize, prompt: &effectcraft_segment::Prompt) -> effectcraft_segment::Result<Vec<f32>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            *self.bbox.lock().unwrap() = prompt.bbox;
            let Some(([cx, cy], _)) = prompt.points.iter().find(|(_, fg)| *fg) else { return Err("no point".into()) };
            Ok((0..w * h).map(|i| (((i % w) as f32 + 0.5 - cx).hypot((i / w) as f32 + 0.5 - cy) < 15.0) as u8 as f32).collect())
        }
    }

    #[test]
    fn segments_with_the_installed_model_without_a_border_stroke() {
        let p = params(&[("objectPoint", Value::Vec2([40.0, 40.0]))]);
        // With a model, no border stroke: an object touching the frame edge stays whole.
        assert_eq!(prompt_strokes(&p, [100.0, 80.0], 0, true).map(|s| s.len()), Some(1));
        assert_eq!(prompt_strokes(&p, [100.0, 80.0], 0, false).map(|s| s.len()), Some(2));
        // The model's answer is part of the cache key, and drives the matte.
        let stub = Arc::new(Stub::default());
        assert_ne!(seed(&p, [100.0, 80.0], 25.0, Some(stub.as_ref())), seed(&p, [100.0, 80.0], 25.0, None));
        let img = frame_at(0);
        let mut frame = |g: i64| Some(Arc::new(frame_at(g)));
        let FrameMatte::Alpha(a) =
            frame_matte(&p, &MatteFrame { layer_size: [100.0, 80.0], fps: 25.0, frame: 0, scale: 1.0, img: &img }, Some(stub.clone()), &mut frame, &|| false)
        else {
            panic!("no matte")
        };
        assert!(a[40 * 100 + 40] > 0.5 && a[5 * 100 + 5] < 0.5);
        assert_eq!(stub.calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(*stub.bbox.lock().unwrap(), None);
    }

    #[test]
    fn the_box_reaches_the_model_as_a_box_prompt() {
        let p = params(&[
            ("objectPoint", Value::Vec2([90.0, 70.0])),
            ("useBox", Value::Bool(true)),
            ("boxTopLeft", Value::Vec2([100.0, 80.0])),
            ("boxBottomRight", Value::Vec2([74.0, 54.0])),
        ]);
        // With a model: the point and a box stroke (corners ordered); without: the box's edges
        // as a background stroke, as before.
        let with = prompt_strokes(&p, [100.0, 80.0], 0, true).unwrap();
        assert_eq!(with.iter().map(|s| s.kind).collect::<Vec<_>>(), [StrokeKind::Fg, StrokeKind::Box]);
        assert_eq!(with[1].points, [[74.0, 54.0], [100.0, 80.0]]);
        let without = prompt_strokes(&p, [100.0, 80.0], 0, false).unwrap();
        assert_eq!(without.iter().map(|s| s.kind).collect::<Vec<_>>(), [StrokeKind::Fg, StrokeKind::Bg]);
        // The model is called with the box itself (matte pixels at scale 1) and only one
        // foreground point: no background points along the edges.
        let stub = Arc::new(Stub::default());
        let img = frame_at(0);
        let mut frame = |g: i64| Some(Arc::new(frame_at(g)));
        let FrameMatte::Alpha(a) =
            frame_matte(&p, &MatteFrame { layer_size: [100.0, 80.0], fps: 25.0, frame: 0, scale: 1.0, img: &img }, Some(stub.clone()), &mut frame, &|| false)
        else {
            panic!("no matte")
        };
        assert_eq!(*stub.bbox.lock().unwrap(), Some([74.0, 54.0, 100.0, 80.0]));
        assert!(a[70 * 100 + 90] > 0.5 && a[40 * 100 + 40] < 0.5);
        // At half resolution the box is scaled with the frame (another Input Key, so the
        // full-resolution result above is not reused).
        let mut p = p;
        p.values.insert(INPUT_KEY.into(), Value::Str("half".into()));
        let half = effectcraft_raster::resample(&img, 50, 40);
        let mut frame = |g: i64| Some(Arc::new(effectcraft_raster::resample(&frame_at(g), 50, 40)));
        let _ =
            frame_matte(&p, &MatteFrame { layer_size: [100.0, 80.0], fps: 25.0, frame: 0, scale: 0.5, img: &half }, Some(stub.clone()), &mut frame, &|| false);
        assert_eq!(*stub.bbox.lock().unwrap(), Some([37.0, 27.0, 50.0, 40.0]));
    }

    #[test]
    fn job_frames_go_outward_from_the_reference_frame_inside_the_layer() {
        let p = params(&[
            ("objectTracking/referenceFrame", Value::Scalar(5.0)),
            ("objectTracking/framesBefore", Value::Scalar(2.0)),
            ("objectTracking/framesAfter", Value::Scalar(3.0)),
        ]);
        assert_eq!(job_frames(&p, [0, 100]), [5, 6, 7, 8, 4, 3]);
        assert_eq!(job_frames(&p, [4, 6]), [5, 6, 4]);
        assert!(job_frames(&p, [10, 20]).is_empty());
        let huge = params(&[("objectTracking/referenceFrame", Value::Scalar(1e300)), ("objectTracking/framesAfter", Value::Scalar(f64::INFINITY))]);
        assert!(job_frames(&huge, [0, 100]).is_empty());
    }

    /// Frozen mattes are used as stored while their key matches (no segmentation: a stored
    /// pattern the segmentation could never produce comes out), and ignored once it doesn't.
    #[test]
    fn frozen_mattes_are_used_while_their_key_matches() {
        let mut p = params(&[("objectPoint", Value::Vec2([40.0, 40.0])), ("objectTracking/framesAfter", Value::Scalar(3.0))]);
        p.values.insert(INPUT_KEY.into(), Value::Str("frozen-test".into()));
        // Left half opaque on frame 2.
        let alpha: Vec<f32> = (0..100 * 80).map(|i| ((i % 100) < 50) as u8 as f32).collect();
        let mut fc = FrozenCache { key: frozen_key(&p, [100.0, 80.0], 25.0, None), size: [100, 80], ..Default::default() };
        fc.frames.insert(2, roto::freeze_frame(&alpha, &[]));
        p.values.insert(FROZEN.into(), Value::Str(fc.to_json()));
        assert!(is_frozen(&p));
        let out = run(&p, 2);
        assert!(out.data[40 * 100 + 10][3] > 0.99 && out.data[40 * 100 + 90][3] < 0.01, "the frozen matte is used");
        // At half resolution too.
        assert_eq!(frozen_alpha(&p, [100.0, 80.0], 25.0, 2, 50, 40, None).map(|a| (a[20 * 50 + 5], a[20 * 50 + 45])), Some((1.0, 0.0)));
        // A frame without a frozen matte is computed (the disk).
        assert!(wrong(&run(&p, 1), 42.0) < 30);
        // Another prompt: the frozen mattes no longer apply.
        p.values.insert("objectPoint".into(), Value::Vec2([41.0, 40.0]));
        assert_eq!(frozen_alpha(&p, [100.0, 80.0], 25.0, 2, 100, 80, None), None);
        assert!(wrong(&run(&p, 2), 44.0) < 30);
        // Damaged frozen data is ignored, not a crash.
        p.values.insert(FROZEN.into(), Value::Str("{\"key\": 3, \"frames\": [".into()));
        assert_eq!(frozen_alpha(&p, [100.0, 80.0], 25.0, 2, 100, 80, None), None);
        let mut fc2 = fc.clone();
        fc2.size = [usize::MAX, 2];
        p.values.insert("objectPoint".into(), Value::Vec2([40.0, 40.0]));
        p.values.insert(FROZEN.into(), Value::Str(fc2.to_json()));
        assert_eq!(frozen_alpha(&p, [100.0, 80.0], 25.0, 2, 100, 80, None), None);
        // A compact plane claiming a size other than the layer's grid is not decoded.
        let mut fc3 = fc.clone();
        fc3.size = [4000, 4000];
        fc3.frames.insert(2, roto::freeze_frame(&vec![1.0; 4000 * 4000], &[]));
        p.values.insert(FROZEN.into(), Value::Str(fc3.to_json()));
        assert_eq!(frozen_alpha(&p, [100.0, 80.0], 25.0, 2, 100, 80, None), None);
    }

    /// Mattes frozen with a model stay usable in a session where that model is not loaded (a
    /// fresh headless render): they are used as stored, not re-segmented with another model.
    #[test]
    fn frozen_mattes_survive_a_session_without_their_model() {
        let mut p = params(&[
            ("objectPoint", Value::Vec2([40.0, 40.0])),
            ("useBox", Value::Bool(true)),
            ("boxTopLeft", Value::Vec2([10.0, 10.0])),
            ("boxBottomRight", Value::Vec2([90.0, 70.0])),
            ("objectTracking/framesAfter", Value::Scalar(3.0)),
        ]);
        p.values.insert(INPUT_KEY.into(), Value::Str("frozen-model-test".into()));
        let stub = Stub::default();
        let alpha: Vec<f32> = (0..100 * 80).map(|i| ((i % 100) < 50) as u8 as f32).collect();
        let mut fc = FrozenCache { key: frozen_key(&p, [100.0, 80.0], 25.0, Some(&stub)), size: [100, 80], ..Default::default() };
        fc.frames.insert(2, roto::freeze_frame(&alpha, &[]));
        p.values.insert(FROZEN.into(), Value::Str(fc.to_json()));
        assert!(is_frozen(&p));
        assert!(frozen_alpha(&p, [100.0, 80.0], 25.0, 2, 100, 80, Some(&stub)).is_some());
        assert_eq!(frozen_alpha(&p, [100.0, 80.0], 25.0, 2, 50, 40, None).map(|a| (a[20 * 50 + 5], a[20 * 50 + 45])), Some((1.0, 0.0)));
        let out = run(&p, 2);
        assert!(out.data[40 * 100 + 10][3] > 0.99 && out.data[40 * 100 + 90][3] < 0.01, "the frozen matte is used");
    }
}
