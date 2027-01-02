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
//! * **Frame Blending and Optical Flow**, where the clip's frames do not fall one on each of the sequence's: the CPU
//!   layer path, the decode twice, [`IN_BETWEEN_MS`] plus [`IN_BETWEEN_MP_MS`] a megapixel of the picture made, and
//!   for Optical Flow [`FLOW_MS`] plus [`FLOW_WORK_MS`] a megapixel it looks for the movement on;
//! * **transitions**: dissolves/dips 1 ms (GPU), any other transition renders both sides on the
//!   CPU: 12 ms plus the CPU path of both layers;
//! * **adjustment layers**: whole-frame CPU render (10 ms) plus their effects.
//!
//! A segment is **red** when the estimate exceeds [`REALTIME_BUDGET`] × the frame duration,
//! **yellow** when it plays in real time but is not "native", and has **no bar** when it is a single
//! clip with no standard effects, untouched Motion/Opacity, normal speed, and a source whose frame
//! size and rate match the sequence. Green (a valid preview exists) is decided by the preview
//! store, which knows which hashes have files.

use filmcraft_project::{ClipId, ItemId, ItemKind, Project, Sequence, TimeInterpolation, TrackItem, TrackKind, Transition};
use filmcraft_time::{FrameRate, Tick};
use serde::Serialize;

/// Bump when the hash layout or the preview format changes (invalidates every preview).
pub const HASH_VERSION: &str = "filmcraft-preview-v1";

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
        let cost_ms = estimate_cost(project, seq, &layers);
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
                }
            }
        }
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

/// `pace` is the seconds of `id` that pass for each frame shown, which a nested sequence hands on to its clips.
fn decode_cost_ms(project: &Project, id: ItemId, depth: u32, pace: f64) -> f64 {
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
        ItemKind::Subclip { parent, .. } => decode_cost_ms(project, *parent, depth + 1, pace),
        ItemKind::AdjustmentLayer { .. } => 0.0,
        ItemKind::Script(_) => 0.0,
        // vector layers are drawn on the CPU (cached while static)
        ItemKind::Graphic { .. } => 1.5,
        ItemKind::Sequence(s) => {
            if depth > 8 {
                return 0.0;
            }
            // a nested sequence renders its worst segment on the CPU
            let id_cost = s
                .video_tracks
                .iter()
                .filter(|t| t.enabled)
                .flat_map(|t| t.items.iter())
                .filter(|it| it.enabled)
                .map(|it| {
                    let inner = pace * it.speed.abs();
                    let decode = decode_cost_ms(project, it.item, depth + 1, inner);
                    decode + in_between_cost(project, s, it, inner).map_or(0.0, |mix| decode + mix) + item_fx_cost(it, 1.0)
                })
                .fold(0.0, f64::max);
            10.0 + id_cost
        }
    }
}

fn item_fx_cost(it: &TrackItem, px: f64) -> f64 {
    it.effects.iter().filter(|e| e.enabled && e.def().is_some_and(|d| !d.intrinsic)).map(|e| effect_cost_ms(&e.effect) * px).sum()
}

fn cpu_layer(project: &Project, it: &TrackItem) -> bool {
    let fx = it.effects.iter().any(|e| e.enabled && e.def().is_some_and(|d| !d.intrinsic)) || it.has_opacity_masks();
    let blend = crate::opacity_blend(it, it.source_in).1 != crate::Blend::Normal;
    let nested = project.item(it.item).is_some_and(|p| matches!(p.kind, ItemKind::Sequence(_)));
    fx || blend || nested
}

/// What it costs to make an in-between frame on the processor (both source frames converted, mixed, and the result
/// placed), in ms: a fixed part and a part per megapixel of the picture made. Set by playing one 30 fps clip in a
/// 1080p25 sequence on an M5 Pro: Frame Blending dropped frames at full resolution from 720p up, much the same at
/// every size, though not in every run.
const IN_BETWEEN_MS: f64 = 40.0;
const IN_BETWEEN_MP_MS: f64 = 12.0;
/// What Optical Flow adds to that, in ms: a fixed part and a part per megapixel of the reduced copy it finds the
/// movement on ([`crate::flow::WORK_W`]). From `interpolation_times` on the same machine.
const FLOW_MS: f64 = 35.0;
const FLOW_WORK_MS: f64 = 130.0;

/// What making the in-between frames of `it` adds to the decode of one frame and the CPU layer path, in ms. `None`
/// for a clip that shows whole frames: Frame Sampling, a held frame, a still, a nested sequence, 100 % at its
/// sequence's rate, or a whole number of clip frames for each frame shown when it plays forward. `pace` is the seconds
/// of the clip's source that pass for each frame shown. Decided once a segment, from the rates and the speed; a file with uneven
/// picture times counts by its stated rate.
fn in_between_cost(project: &Project, seq: &Sequence, it: &TrackItem, pace: f64) -> Option<f64> {
    if it.time_interpolation == TimeInterpolation::FrameSampling || it.frame_hold.is_some() {
        return None;
    }
    let (_, media, _) = project.resolve_media(it.item)?;
    // as `interpolation_blend` has it: 100 % at the rate of the clip's own sequence mixes nothing
    let exempt = (it.speed.abs() - 1.0).abs() < 1e-9 && media.frame_rate().frame_duration() == seq.settings.frame_rate.frame_duration();
    // source frames passed for each frame shown
    let step = media.frame_rate().as_f64() * pace;
    let whole = step.round() >= 1.0 && (step - step.round()).abs() < 1e-9;
    // a reversed clip is read a tick before each frame, so it mixes even on whole steps
    if media.info.kind == filmcraft_media::MediaKind::Still || exempt || (whole && !it.reverse) || !step.is_finite() {
        return None;
    }
    // the size the two frames are converted and mixed at: the source's, halved while it stays at least as large as
    // the clip is drawn (`media_frame`), as it is at its start
    let (w, h) = crate::source_size(project, it.item)?;
    let m = crate::motion_matrix(seq, it, (w, h), crate::source_par(project, it.item), it.effect_time_at(it.start));
    let drawn = m.a.hypot(m.b).max(m.c.hypot(m.d)).clamp(1.0 / 64.0, 1.0) as f32;
    let n = crate::decimation(w as f32, w as f32 * drawn);
    let (w, h) = ((w as usize / n).max(1), (h as usize / n).max(1));
    let made = (w * h) as f64 / 1e6;
    // on whole steps the weight is all but one, and no movement is looked for
    let flow = if it.time_interpolation == TimeInterpolation::OpticalFlow && !whole {
        let by = w.div_ceil(crate::flow::WORK_W).max(1);
        FLOW_MS + FLOW_WORK_MS * (w.div_ceil(by) * h.div_ceil(by)) as f64 / 1e6
    } else {
        0.0
    };
    Some(IN_BETWEEN_MS + IN_BETWEEN_MP_MS * made + flow)
}

fn layer_cost(project: &Project, seq: &Sequence, it: &TrackItem, px: f64, force_cpu: bool) -> f64 {
    if project.item(it.item).is_some_and(|p| matches!(p.kind, ItemKind::AdjustmentLayer { .. })) {
        return 10.0 * px + item_fx_cost(it, px);
    }
    let pace = it.speed.abs() / seq.settings.frame_rate.as_f64();
    let decode = decode_cost_ms(project, it.item, 0, pace);
    let mix = in_between_cost(project, seq, it, pace);
    let path = if force_cpu || mix.is_some() || cpu_layer(project, it) { 10.0 * px } else { 0.5 };
    // an in-between frame needs a second source frame
    let second = mix.map_or(0.0, |mix| decode + mix);
    decode + second + path + item_fx_cost(it, px)
}

fn estimate_cost(project: &Project, seq: &Sequence, layers: &[Layer]) -> f64 {
    let px = (seq.settings.width as f64 * seq.settings.height as f64) / HD_PIXELS;
    let mut total = 0.0;
    for l in layers {
        total += match l {
            Layer::Item(_, it) => layer_cost(project, seq, it, px, false),
            Layer::Transition(_, x, a, b) => {
                let simple = matches!(x.effect.effect.as_str(), "cross_dissolve" | "dip_to_black" | "dip_to_white" | "non_additive_dissolve");
                let sides: f64 = [a, b].iter().filter_map(|s| s.map(|it| layer_cost(project, seq, it, px, !simple))).sum();
                sides + if simple { 1.0 } else { 12.0 * px }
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
