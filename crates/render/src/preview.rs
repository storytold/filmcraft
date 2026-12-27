//! Render-bar segments: where a sequence's video changes structure, what each stretch costs to
//! play, and a content hash that names its render preview.
//!
//! # Segments
//! The timeline is cut at every edge of every clip and transition on the enabled video tracks
//! (snapped up to the sequence frame grid). Between two cuts the *structure* of the picture is
//! constant: the same clips and transitions are visible on the same tracks. Each such stretch with
//! at least one visible layer is a [`Segment`]; gaps produce no segment (no bar, nothing to render).
//!
//! # Content hash
//! [`Segment::hash`] is a 128-bit FNV-1a hash of everything that affects the segment's pixels,
//! expressed *relative to the segment start*: sequence settings, the frame count, and for each
//! visible layer (bottom to top, with its track index) the track item (source in, speed, reverse,
//! frame hold, effects with every keyframe…, its timeline offset from the segment start) and its
//! source (the media reference and stream info, interpretation, nested sequences recursively,
//! adjustment layer settings; of media, what [`filmcraft_project::MediaClip::content`] holds).
//! Ids, names, labels, markers, link/group membership, source In/Out marks and proxies are
//! excluded because they don't change pixels (previews are rendered from the original media).
//! Because positions are relative, a ripple edit that moves a segment along the timeline keeps
//! its hash (and its preview); only the segments whose content changed get a new hash. Effects
//! that print absolute sequence time (the Timecode effect) also hash the absolute start frame.
//! The hash is computed from the serde JSON form of those values, so it is stable across
//! save/load and across processes.
//!
//! # Cost estimate (yellow vs red)
//! [`Segment::cost_ms`] estimates the milliseconds one frame takes on the playback path, at full
//! sequence resolution, as the sum over visible layers of:
//! * **decode**: per source codec at 1080p — H.264 3 ms, HEVC 6 ms, ProRes 2.5 ms, MJPEG 4 ms,
//!   other files 4 ms, stills/generators 1 ms — scaled by source pixels / 1080p pixels;
//! * **CPU layer path**: a layer with standard effects or a non-Normal blend mode leaves the GPU
//!   fast path and pays 10 ms (1080p) for linear conversion, transform and compositing;
//! * **effects**: per enabled standard effect, a measured tier cost at 1080p (6 / 20 / 50 ms, see
//!   [`effect_cost_ms`]), scaled by sequence pixels / 1080p pixels;
//! * **transitions**: dissolves/dips 1 ms (GPU), any other transition renders both sides on the
//!   CPU: 12 ms plus the CPU path of both layers;
//! * **adjustment layers**: whole-frame CPU render (10 ms) plus their effects.
//!
//! A segment is **red** when the estimate exceeds [`REALTIME_BUDGET`] × the frame duration,
//! **yellow** when it plays in real time but is not "native", and has **no bar** when it is a single
//! clip with no standard effects, untouched Motion/Opacity, normal speed, and a source whose frame
//! size and rate match the sequence. Green (a valid preview exists) is decided by the preview
//! store, which knows which hashes have files.

use filmcraft_project::{ClipId, ItemId, ItemKind, Project, Sequence, TrackItem, TrackKind, Transition};
use filmcraft_time::{FrameRate, Tick};
use serde::Serialize;

/// Bump when the hash layout or the preview format changes (invalidates every preview).
pub const HASH_VERSION: &str = "filmcraft-preview-v1";

/// Bump when motion-blurred pictures change. It goes only into the hash of a segment that draws a
/// shutter, so every other preview stays valid. 2: a real shutter replaced the stack of copies. 3: also in Block
/// Motion, Motion Camera, Move and Camera Shake. 4: capped samples are spread over the gap between them.
/// 5: the capped samples of Block Motion and Motion Camera too. 6: the shutter of Motion Camera and Earthquake no
/// longer mixes the two shots of a cut without a dissolve.
const SHUTTER_VERSION: u32 = 6;

/// Multiple of the frame duration a frame may take before a segment is marked red. Playback
/// renders ahead on several worker threads (2–6), so a frame can take somewhat longer than its
/// display duration and still keep up.
///
/// Calibration (M4 Pro, shared with other jobs; 1080p 23.976 sequence, Full playback resolution,
/// 8 s of playback ≈ 192 frames, counted by the Program monitor's dropped-frame stats):
/// * 1080p H.264 High clip, no effects (no bar, est. 3.5 ms): 11 dropped;
/// * same clip + Color Grading, Sharpen, Levels, Tint (red, est. 183 ms): 189–191 dropped, ≤ 17 on time;
/// * after Render Effects In to Out (green; ProRes preview rendered at ~3 fps): 25–46 dropped on
///   the first play right after the render (frame workers still busy with live renders queued
///   before it), then 0–1 dropped on every later play.
pub const REALTIME_BUDGET: f64 = 1.5;

const HD_PIXELS: f64 = 1920.0 * 1080.0;

/// How a segment plays without a preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Need {
    /// Plays natively (no bar).
    None,
    /// Should play in real time (yellow).
    Realtime,
    /// Probably drops frames (red).
    Render,
}

/// A stretch of the timeline with a constant set of visible layers.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Segment {
    /// First frame (sequence frame index) and number of frames.
    pub first_frame: i64,
    pub frames: i64,
    /// Timeline range (frame-aligned).
    pub start: Tick,
    pub end: Tick,
    /// Content hash (32 hex digits) naming the preview file.
    pub hash: String,
    pub need: Need,
    /// Estimated per-frame playback cost at full resolution, in milliseconds.
    pub cost_ms: f64,
    /// Visible clips (including both sides of transitions), for Render Selection.
    pub clips: Vec<ClipId>,
}

impl Segment {
    pub fn contains_frame(&self, f: i64) -> bool {
        f >= self.first_frame && f < self.first_frame + self.frames
    }
}

/// First frame whose start is at or after `t`.
fn frame_ceil(rate: FrameRate, t: Tick) -> i64 {
    let f = rate.frame_at(t);
    if rate.tick_of(f) < t { f + 1 } else { f }
}

enum Layer<'a> {
    Item(usize, &'a TrackItem),
    Transition(usize, &'a Transition, Option<&'a TrackItem>, Option<&'a TrackItem>),
}

fn layers_at<'a>(seq: &'a Sequence, t: Tick) -> Vec<Layer<'a>> {
    let mut out = Vec::new();
    for (ti, tr) in seq.video_tracks.iter().enumerate() {
        if !tr.enabled {
            continue;
        }
        if let Some(x) = tr.transitions.iter().find(|x| x.range().contains(t)) {
            let a = x.from.and_then(|id| tr.item(id)).filter(|i| i.enabled);
            let b = x.to.and_then(|id| tr.item(id)).filter(|i| i.enabled);
            if a.is_some() || b.is_some() {
                out.push(Layer::Transition(ti, x, a, b));
            }
            continue;
        }
        if let Some(it) = tr.item_at(t).filter(|i| i.enabled) {
            out.push(Layer::Item(ti, it));
        }
    }
    out
}

/// Compute the render-bar segments of sequence `seq_id`.
pub fn video_segments(project: &Project, seq_id: ItemId) -> Vec<Segment> {
    let Some(seq) = project.sequence(seq_id) else { return Vec::new() };
    let loads = ShutterLoads::default();
    let rate = seq.settings.frame_rate;
    let mut cuts: Vec<i64> = Vec::new();
    for tr in seq.video_tracks.iter().filter(|t| t.enabled) {
        for it in &tr.items {
            cuts.push(frame_ceil(rate, it.start));
            cuts.push(frame_ceil(rate, it.end()));
        }
        for x in &tr.transitions {
            cuts.push(frame_ceil(rate, x.start));
            cuts.push(frame_ceil(rate, x.end()));
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let (fa, fb) = (w[0], w[1]);
        if fb <= fa {
            continue;
        }
        let t = rate.tick_of(fa);
        let layers = layers_at(seq, t);
        if layers.is_empty() {
            continue;
        }
        let mut h = Fnv128::new();
        h.json(&HASH_VERSION);
        h.json(&seq.settings);
        h.json(&(fb - fa));
        let mut clips = Vec::new();
        let mut absolute = false;
        for l in &layers {
            match l {
                Layer::Item(ti, it) => {
                    h.json(&("item", ti));
                    hash_item(&mut h, project, it, t, TrackKind::Video, 0);
                    absolute |= prints_time(it);
                    clips.push(it.id);
                }
                Layer::Transition(ti, x, a, b) => {
                    let mut xc = (*x).clone();
                    xc.id = Default::default();
                    xc.start -= t;
                    xc.from = None;
                    xc.to = None;
                    h.json(&("transition", ti, &xc));
                    hash_shutter(&mut h, x.effect.f64_at("motion_blur", Tick::ZERO) > 0.0);
                    for side in [a, b] {
                        match side {
                            Some(it) => {
                                hash_item(&mut h, project, it, t, TrackKind::Video, 0);
                                absolute |= prints_time(it);
                                clips.push(it.id);
                            }
                            None => h.json(&"none"),
                        }
                    }
                }
            }
        }
        if absolute {
            h.json(&("absolute", fa));
        }
        let cost_ms = estimate_cost(project, seq, &layers, fa..fb, &loads);
        let budget = rate.frame_duration().seconds() * 1000.0 * REALTIME_BUDGET;
        let need = if cost_ms > budget {
            Need::Render
        } else if layers.len() == 1 && matches!(layers[0], Layer::Item(_, it) if native(project, seq, it)) {
            Need::None
        } else {
            Need::Realtime
        };
        out.push(Segment { first_frame: fa, frames: fb - fa, start: t, end: rate.tick_of(fb), hash: h.hex(), need, cost_ms, clips });
    }
    out
}

/// The segment containing frame `f` (segments are sorted and disjoint).
pub fn segment_at(segments: &[Segment], f: i64) -> Option<&Segment> {
    let i = segments.partition_point(|s| s.first_frame <= f);
    i.checked_sub(1).map(|i| &segments[i]).filter(|s| s.contains_frame(f))
}

/// A stretch of sequence audio with constant structure (Render Audio), in sequence samples.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AudioSegment {
    pub first_sample: i64,
    pub samples: i64,
    pub hash: String,
}

/// Audio segments of sequence `seq_id`: cut at every audio clip and audio transition edge. The
/// hash covers the mix-wide state (master volume/effects, every track's mute/solo/volume/pan/
/// effects) and, per track, the clip or transition heard, relative to the segment start. Effect
/// tails (delay, reverb) carried across a cut from the previous segment are not part of the hash.
pub fn audio_segments(project: &Project, seq_id: ItemId) -> Vec<AudioSegment> {
    let Some(seq) = project.sequence(seq_id) else { return Vec::new() };
    let sr = seq.settings.sample_rate.max(1) as i64;
    let ceil = |t: Tick| {
        let s = t.to_units_floor(sr);
        if Tick::from_units(s, sr) < t { s + 1 } else { s }
    };
    let mut cuts: Vec<i64> = Vec::new();
    for tr in &seq.audio_tracks {
        for it in &tr.items {
            cuts.push(ceil(it.start));
            cuts.push(ceil(it.end()));
        }
        for x in &tr.transitions {
            cuts.push(ceil(x.start));
            cuts.push(ceil(x.end()));
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    let any_solo = seq.audio_tracks.iter().any(|t| t.solo);
    let mut global = Fnv128::new();
    global.json(&(HASH_VERSION, "audio", sr, seq.master_volume_db, &seq.master_effects, &seq.master_mixer, any_solo));
    for (ti, tr) in seq.audio_tracks.iter().enumerate() {
        global.json(&(ti, tr.muted, tr.solo, tr.volume_db, tr.pan, tr.channels, &tr.effects, &tr.mixer));
    }
    // submixes (routing, inserts, automation) affect every segment
    global.json(&seq.submix_tracks);
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b <= a {
            continue;
        }
        let t = Tick::from_units(a, sr);
        let mut h = Fnv128(global.0);
        h.json(&(b - a));
        let mut heard = false;
        for (ti, tr) in seq.audio_tracks.iter().enumerate() {
            if tr.muted || (any_solo && !tr.solo) {
                continue;
            }
            if let Some(x) = tr.transitions.iter().find(|x| x.range().contains(t)) {
                let mut xc = x.clone();
                xc.id = Default::default();
                xc.start -= t;
                xc.from = None;
                xc.to = None;
                h.json(&("transition", ti, &xc));
                for side in [x.from, x.to] {
                    match side.and_then(|id| tr.item(id)).filter(|i| i.enabled) {
                        Some(it) => {
                            hash_item(&mut h, project, it, t, TrackKind::Audio, 0);
                            heard = true;
                        }
                        None => h.json(&"none"),
                    }
                }
            } else if let Some(it) = tr.item_at(t).filter(|i| i.enabled) {
                h.json(&("item", ti));
                hash_item(&mut h, project, it, t, TrackKind::Audio, 0);
                heard = true;
            }
        }
        if heard {
            out.push(AudioSegment { first_sample: a, samples: b - a, hash: h.hex() });
        }
    }
    out
}

fn prints_time(it: &TrackItem) -> bool {
    it.effects.iter().any(|e| e.enabled && e.effect == "timecode")
}

/// Hash a clip and its source as heard (`kind` Audio) or seen (`kind` Video): a nested sequence
/// contributes only the tracks of that kind, so editing its picture keeps its sound's previews.
fn hash_item(h: &mut Fnv128, project: &Project, it: &TrackItem, origin: Tick, kind: TrackKind, depth: u32) {
    let mut c = it.clone();
    c.id = Default::default();
    c.start -= origin;
    c.label = filmcraft_project::Label::ALL[0];
    c.markers.clear();
    c.link = None;
    c.group = None;
    if !c.effects.iter().any(|e| e.effect == "clip_name") {
        c.name.clear();
    }
    h.json(&c);
    hash_shutter(h, kind == TrackKind::Video && it.effects.iter().any(|e| shutter_samples_covered(e).is_some()));
    hash_source(h, project, it.item, kind, depth);
}

fn hash_source(h: &mut Fnv128, project: &Project, id: ItemId, kind: TrackKind, depth: u32) {
    let Some(pi) = project.item(id) else {
        h.json(&"missing");
        return;
    };
    if depth > 8 {
        h.json(&"deep");
        return;
    }
    match &pi.kind {
        ItemKind::Media(m) => {
            h.json(&("media", m.content()));
            if matches!(m.media, filmcraft_project::MediaRef::Generator(_)) {
                // generators may draw their name (demo footage)
                h.json(&pi.name);
            }
        }
        ItemKind::Subclip { parent, range, .. } => {
            h.json(&("subclip", range));
            hash_source(h, project, *parent, kind, depth + 1);
        }
        ItemKind::AdjustmentLayer { .. } => h.json(&("adjustment", &pi.kind)),
        ItemKind::Graphic { .. } => h.json(&("graphic", &pi.kind)),
        ItemKind::Script(_) => h.json(&"script-not-media"),
        ItemKind::Sequence(s) => {
            h.json(&("sequence", &s.settings));
            if kind == TrackKind::Audio {
                // the nest's sound is the nested sequence's whole mix (see `audio_segments`)
                h.json(&("mix", s.master_volume_db, &s.master_effects, &s.master_mixer, &s.submix_tracks, &s.multicam));
                for (ti, tr) in s.audio_tracks.iter().enumerate() {
                    h.json(&("track", ti, tr.muted, tr.solo, tr.volume_db, tr.pan, tr.channels, &tr.effects, &tr.mixer, tr.items.len()));
                    for it in &tr.items {
                        hash_item(h, project, it, Tick::ZERO, kind, depth + 1);
                    }
                    for x in &tr.transitions {
                        let mut xc = x.clone();
                        xc.id = Default::default();
                        h.json(&xc);
                    }
                }
                return;
            }
            // a nested sequence's captions are drawn into its picture
            h.json(&("captions", &s.caption_tracks));
            for (ti, tr) in s.video_tracks.iter().enumerate() {
                h.json(&("track", ti, tr.enabled, tr.items.len()));
                for it in &tr.items {
                    hash_item(h, project, it, Tick::ZERO, kind, depth + 1);
                }
                for x in &tr.transitions {
                    let mut xc = x.clone();
                    xc.id = Default::default();
                    h.json(&xc);
                    hash_shutter(h, x.effect.f64_at("motion_blur", Tick::ZERO) > 0.0);
                }
            }
        }
    }
}

/// Mark a hash as one of a picture drawn with a shutter (see [`SHUTTER_VERSION`]).
fn hash_shutter(h: &mut Fnv128, draws_shutter: bool) {
    if draws_shutter {
        h.json(&("shutter", SHUTTER_VERSION));
    }
}

/// The blur samples the cost estimate of an effect holds, where the effect draws a shutter of its own: Transform with
/// its shutter on (seven), and Move and Camera Shake with some Motion Blur (the five copies they drew before).
fn shutter_samples_covered(e: &filmcraft_project::EffectInstance) -> Option<f64> {
    if !e.enabled {
        return None;
    }
    match e.effect.as_str() {
        "transform" => matches!(e.param("shutter_override").map(|p| &p.value), Some(filmcraft_project::ParamValue::Bool(true))).then_some(7.0),
        "move" | "camera_shake" => {
            let blurs = e.param("motion_blur").is_some_and(filmcraft_project::Param::is_animated) || e.f64_at("motion_blur", Tick::ZERO) > 0.0;
            blurs.then_some(5.0)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- cost

/// Estimated cost of one standard video effect on a 1080p frame (CPU reference), in ms.
///
/// Three tiers from timing every effect at its defaults on a 1920×1080 frame on an M4 Pro
/// (`cargo test -p filmcraft-render --release -- --ignored effect_costs --nocapture` prints the
/// table): heavy ≥ 30 ms (blurs/sharpen at real radii, Color Grading, Levels, keyers…), medium 10–30 ms,
/// light < 10 ms. Unknown ids count as medium.
pub fn effect_cost_ms(id: &str) -> f64 {
    match id {
        "sharpen"
        | "unsharp_mask"
        | "posterize"
        | "leave_color"
        | "levels"
        | "drop_shadow"
        | "emboss"
        | "invert"
        | "ultra_key"
        | "four_color_gradient"
        | "lumetri"
        | "color_balance"
        | "gamma_correction"
        | "wave_warp"
        | "gaussian_blur"
        | "directional_blur"
        | "camera_blur"
        | "median"
        // M5.11 (multi-pass, multi-frame or analysis effects)
        | "bokeh_blur"
        | "compound_blur"
        | "focus_blur"
        | "channel_blur"
        | "turbulent_displace"
        | "warp_stabilizer"
        | "auto_reframe"
        | "echo"
        | "echo_glow"
        | "glint"
        | "wonder_glow"
        | "edge_glow"
        | "volumetric_rays"
        | "brush_strokes"
        | "roughen_edges"
        | "lighting_effects"
        | "vr_blur"
        | "vr_glow"
        | "vr_denoise"
        | "vr_sharpen" => 50.0,
        "vertical_flip" | "horizontal_flip" | "crop" | "timecode" | "black_white" | "extract" | "clip_name" | "strobe" | "mosaic" | "mirror"
        | "simple_text" | "track_matte" => 6.0,
        _ => 20.0,
    }
}

/// Source references [`decode_cost_ms`] follows before giving up (nested sequences stop at 8).
const MAX_COST_DEPTH: u32 = 64;

fn decode_cost_ms(project: &Project, id: ItemId, depth: u32, loads: &ShutterLoads) -> f64 {
    // every source kind, not only sequences: subclip parents can form a cycle in a damaged project
    if depth > MAX_COST_DEPTH {
        return 0.0;
    }
    let Some(pi) = project.item(id) else { return 0.0 };
    match &pi.kind {
        ItemKind::Media(m) => {
            let Some(v) = &m.info.video else { return 0.0 };
            let px = (v.width as f64 * v.height as f64) / HD_PIXELS;
            let c = v.codec.to_ascii_lowercase();
            let base = if matches!(m.info.kind, filmcraft_media::MediaKind::Still | filmcraft_media::MediaKind::Synthetic)
                || matches!(m.media, filmcraft_project::MediaRef::Generator(_))
            {
                1.0
            } else if c.contains("264") || c.contains("avc") {
                3.0
            } else if c.contains("hevc") || c.contains("265") {
                6.0
            } else if c.contains("prores") {
                2.5
            } else {
                // MJPEG and anything else
                4.0
            };
            base * px
        }
        ItemKind::Subclip { parent, .. } => decode_cost_ms(project, *parent, depth + 1, loads),
        ItemKind::AdjustmentLayer { .. } => 0.0,
        ItemKind::Script(_) => 0.0,
        // vector layers are drawn on the CPU (cached while static)
        ItemKind::Graphic { .. } => 1.5,
        ItemKind::Sequence(s) => {
            if depth > 8 {
                return 0.0;
            }
            // a nested sequence renders its worst segment on the CPU
            let tracks = || s.video_tracks.iter().filter(|t| t.enabled);
            let items = tracks().flat_map(|t| &t.items).map(|it| decode_cost_ms(project, it.item, depth + 1, loads) + item_fx_cost(project, it, 1.0, s, loads));
            let blurs = tracks().flat_map(|t| &t.transitions).map(|x| blur_load(x, s, true)).filter(|load| *load > 1.0).map(|load| 12.0 * load);
            let id_cost = items.chain(blurs).fold(0.0, f64::max);
            10.0 + id_cost
        }
    }
}

fn item_fx_cost(project: &Project, it: &TrackItem, px: f64, seq: &Sequence, loads: &ShutterLoads) -> f64 {
    it.effects
        .iter()
        .filter(|e| e.enabled && e.def().is_some_and(|d| !d.intrinsic))
        .map(|e| effect_cost_ms(&e.effect) * px * loads.of(e, || shutter_load(project, it, e, seq)))
        .sum()
}

/// The [`shutter_load`] of each effect met while one sequence's segments are cut. A load is the same for every segment
/// its clip crosses (it looks at the whole clip), and finding it reads the clip's placement at many times, so it is
/// found once. An effect is told by where it lies in the project, which stays put while the project is borrowed.
#[derive(Default)]
struct ShutterLoads(std::cell::RefCell<std::collections::HashMap<usize, f64>>);

impl ShutterLoads {
    fn of(&self, e: &filmcraft_project::EffectInstance, find: impl FnOnce() -> f64) -> f64 {
        let key = std::ptr::from_ref(e) as usize;
        if let Some(load) = self.0.borrow().get(&key) {
            return *load;
        }
        // found with the map free: the search reads nested sequences through this same table
        let load = find();
        self.0.borrow_mut().insert(key, load);
        load
    }
}

/// How many times the blur samples its estimate covers an effect with a shutter of its own takes, at the fastest of
/// some times in its clip and of the frames at its keyframes. 1 for every other effect.
fn shutter_load(project: &Project, it: &TrackItem, e: &filmcraft_project::EffectInstance, seq: &Sequence) -> f64 {
    let Some(covered) = shutter_samples_covered(e) else { return 1.0 };
    let adjustment = project.item(it.item).is_some_and(|p| matches!(p.kind, ItemKind::AdjustmentLayer { .. }));
    let own = if adjustment { None } else { crate::source_size(project, it.item) };
    let size = own.unwrap_or((seq.settings.width, seq.settings.height));
    let samples = |at: Tick| {
        let t = it.effect_time_at(at);
        // the effect runs on the clip's own picture, before Motion, read smaller where Motion shrinks it
        let scale = if own.is_some() {
            let m = crate::motion_matrix(seq, it, size, crate::source_par(project, it.item), t);
            m.a.hypot(m.b).max(m.c.hypot(m.d)).clamp(1.0 / 64.0, 1.0)
        } else {
            1.0
        };
        // the size places the picture's corners; no pixel is read
        let side = |v: u32| (f64::from(v) * scale).round().max(1.0) as usize;
        let frame = crate::Image { w: side(size.0), h: side(size.1), px: Vec::new() };
        let cx = crate::effects::FxCtx {
            t,
            px_scale: scale as f32,
            mask_scale: scale as f32,
            seconds: (at - it.start).seconds(),
            timecode: "",
            clip_name: "",
            project: None,
            env: None,
            frame_rate: seq.settings.frame_rate.as_f64(),
            working: seq.settings.color.working,
        };
        match e.effect.as_str() {
            "move" => {
                let length = it.duration.seconds();
                let progress = if length <= 1e-9 { 0.0 } else { (cx.seconds / length).clamp(0.0, 1.0) };
                // an adjustment layer's Move has no clip length in the renderer, so it draws one sample
                let clip_frames = if adjustment { 0.0 } else { cx.frame_rate * length };
                crate::vfx::distort::move_samples(&frame, e, &cx, (progress, clip_frames))
            }
            "camera_shake" => crate::vfx::distort::camera_shake_samples(&frame, e, &cx, cx.frame_rate),
            _ => crate::vfx::distort::transform_samples(&frame, e, &cx),
        }
    };
    // a shake is fast at no time that its settings tell: more times of it are looked at
    let times = if e.effect == "camera_shake" { 32 } else { 8 };
    let even = (0..=times).map(|i| it.start + Tick((it.duration.0 as f64 * f64::from(i) / f64::from(times)) as i64));
    let n = even.chain(keyframe_frames(it, e, seq.settings.frame_rate)).map(samples).max().unwrap_or(1);
    (n as f64 / covered).max(1.0)
}

/// The frames of a clip on both sides of each keyframe of `e`, and the one in the middle between two keyframes, where
/// an eased move is fastest. At most `MOST_KEYFRAME_FRAMES`, spread over them all.
fn keyframe_frames(it: &TrackItem, e: &filmcraft_project::EffectInstance, rate: FrameRate) -> Vec<Tick> {
    const MOST_KEYFRAME_FRAMES: usize = 256;
    let speed = it.speed.abs();
    // the other way round of `TrackItem::effect_time_at`; a held clip shows one time of its effects
    if speed == 0.0 || (it.frame_hold.is_some() && it.hold_filters) {
        return Vec::new();
    }
    let shown = |media: Tick| {
        let rel = Tick(((media - it.source_in).0 as f64 / speed).round() as i64);
        if it.reverse { it.end() - rel } else { it.start + rel }
    };
    let mut frames = std::collections::BTreeSet::new();
    for param in e.params.values() {
        let keys: Vec<Tick> = param.keyframes.iter().map(|k| shown(k.time)).collect();
        for &at in &keys {
            let frame = rate.frame_at(at);
            frames.extend([frame, frame + 1]);
        }
        frames.extend(keys.windows(2).map(|w| rate.frame_at(Tick(w[0].0 / 2 + w[1].0 / 2))));
    }
    let within = frame_ceil(rate, it.start)..frame_ceil(rate, it.end());
    frames.retain(|f| within.contains(f));
    let every = frames.len().div_ceil(MOST_KEYFRAME_FRAMES).max(1);
    frames.into_iter().step_by(every).map(|f| rate.tick_of(f)).collect()
}

fn cpu_layer(project: &Project, it: &TrackItem) -> bool {
    let fx = it.effects.iter().any(|e| e.enabled && e.def().is_some_and(|d| !d.intrinsic)) || it.has_opacity_masks();
    let blend = crate::opacity_blend(it, it.source_in).1 != crate::Blend::Normal;
    let nested = project.item(it.item).is_some_and(|p| matches!(p.kind, ItemKind::Sequence(_)));
    fx || blend || nested
}

fn layer_cost(project: &Project, seq: &Sequence, it: &TrackItem, px: f64, force_cpu: bool, loads: &ShutterLoads) -> f64 {
    if project.item(it.item).is_some_and(|p| matches!(p.kind, ItemKind::AdjustmentLayer { .. })) {
        return 10.0 * px + item_fx_cost(project, it, px, seq, loads);
    }
    let decode = decode_cost_ms(project, it.item, 0, loads);
    let path = if force_cpu || cpu_layer(project, it) { 10.0 * px } else { 0.5 };
    decode + path + item_fx_cost(project, it, px, seq, loads)
}

/// How many times the six blur samples behind the base estimate a transition's shutter takes.
/// Push is drawn on the GPU, where the samples cost little, unless the whole frame is the CPU's (`on_cpu`).
fn blur_load(x: &Transition, seq: &Sequence, on_cpu: bool) -> f64 {
    if x.effect.effect == "push" && !on_cpu {
        return 1.0;
    }
    let n = crate::transitions::peak_blur_samples(&x.effect, crate::transition_frames(x, seq), seq.settings.width as usize, seq.settings.height as usize);
    (n as f64 / 6.0).max(1.0)
}

/// The cost of a frame of the segment that covers the sequence's `frames`.
fn estimate_cost(project: &Project, seq: &Sequence, layers: &[Layer], frames: std::ops::Range<i64>, loads: &ShutterLoads) -> f64 {
    let px = (seq.settings.width as f64 * seq.settings.height as f64) / HD_PIXELS;
    // an HDR or wide-gamut sequence is composited on the CPU, and so is a frame with one layer the GPU cannot draw
    // (`plan::plan_frame`). A segment has the same layers from end to end, so one frame tells that. Only an animated
    // adjustment layer can change within it, at any frame. Only a blurred Push costs more for it.
    let rate = seq.settings.frame_rate;
    let layered = || crate::plan::layered_at(project, seq, rate.tick_of(frames.start), 1.0, crate::plan::DeviceCaps::ALL);
    let stays = |it: &TrackItem| {
        let animated = it.effects.iter().any(|e| e.params.values().any(|p| p.keyframes.len() > 1));
        !animated || frames.clone().all(|f| crate::plan::adjusts_on_gpu(project, seq, it, rate.tick_of(f)))
    };
    let push = layers.iter().any(|l| matches!(l, Layer::Transition(_, x, ..) if x.effect.effect == "push" && x.effect.f64_at("motion_blur", Tick::ZERO) > 0.0));
    let on_cpu = push && (!seq.settings.color.is_plain() || !layered() || layers.iter().any(|l| matches!(l, Layer::Item(_, it) if !stays(it))));
    let mut total = 0.0;
    for l in layers {
        total += match l {
            Layer::Item(_, it) => layer_cost(project, seq, it, px, false, loads),
            Layer::Transition(_, x, a, b) => {
                let simple = matches!(x.effect.effect.as_str(), "cross_dissolve" | "dip_to_black" | "dip_to_white" | "non_additive_dissolve");
                let sides: f64 = [a, b].iter().filter_map(|s| s.map(|it| layer_cost(project, seq, it, px, !simple, loads))).sum();
                sides + if simple { 1.0 } else { 12.0 * px * blur_load(x, seq, on_cpu) }
            }
        };
    }
    total
}

/// A single clip that plays natively: no standard effects, untouched fixed effects, normal speed,
/// source frame size and rate equal to the sequence's.
fn native(project: &Project, seq: &Sequence, it: &TrackItem) -> bool {
    if it.has_standard_effects() || it.has_modified_intrinsics() || (it.speed - 1.0).abs() > 1e-9 || it.reverse || it.frame_hold.is_some() {
        return false;
    }
    match project.item(it.item).map(|p| &p.kind) {
        Some(ItemKind::Media(m)) => {
            m.info.video.as_ref().is_some_and(|v| v.width == seq.settings.width && v.height == seq.settings.height && m.frame_rate() == seq.settings.frame_rate)
        }
        _ => false,
    }
}

// ---------------------------------------------------------------- hashing

/// 128-bit FNV-1a over the serde JSON form of values.
struct Fnv128(u128);

impl Fnv128 {
    const OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
    const PRIME: u128 = 0x0000000001000000000000000000013B;
    fn new() -> Self {
        Self(Self::OFFSET)
    }
    fn json<T: Serialize + ?Sized>(&mut self, v: &T) {
        let _ = serde_json::to_writer(&mut *self, v);
        self.0 ^= 0xff; // value separator
        self.0 = self.0.wrapping_mul(Self::PRIME);
    }
    fn hex(&self) -> String {
        format!("{:032x}", self.0)
    }
}

impl std::io::Write for Fnv128 {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for &b in buf {
            self.0 ^= b as u128;
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
