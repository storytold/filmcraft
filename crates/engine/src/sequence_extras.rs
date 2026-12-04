//! Sequence / Markers menu long tail (M3.11).
//!
//! | Id | Menu | Notes |
//! |---|---|---|
//! | `sequence.applyDefaultTransitionsToSelection` | Sequence ▸ Apply Default Transitions to Selection (⇧D) | selected clips' edges; selected edit points |
//! | `sequence.normalizeMixTrack` | Sequence ▸ Normalize Mix Track… | Mix fader so the mix peaks at the target |
//! | `sequence.transcribe` | Sequence ▸ Transcribe Sequence… | `transcript.generate` on the sequence's audio clips |
//! | `sequence.simplify` | Sequence ▸ Simplify Sequence… | a simplified copy of the sequence |
//! | `captions.showActiveOnly` | Sequence ▸ Captions ▸ Show Active Caption Tracks Only | |
//! | `markers.addFlashCue` | Markers ▸ Add Flash Cue Marker… | `MarkerKind::FlashCue` |
//!
//! **Simplify Sequence** (Premiere 26): makes a copy named "<name> (Simplified)" and opens it;
//! the original is untouched. Options: remove disabled clips, remove empty tracks, close gaps (spans
//! where no track has a clip), move video clips down to the lowest free track, remove video / audio
//! effects (standard effects; Motion, Opacity, Volume… are kept), remove text (graphic clips and
//! caption tracks), keep only video or only audio.

use filmcraft_edit as edit;
use filmcraft_project::{ClipId, ItemKind, Label, Marker, MarkerId, MarkerKind, Sequence, TrackId, TrackKind};
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, bool_p, f64_p, has_seq, marker_color_p, sequence_time_p, str_p, u64_p};
use crate::{EngineError, Result, Session};

type Run = fn(&mut Session, &Value) -> Result<Value>;
type Enabled = fn(&Session) -> std::result::Result<(), String>;

fn spec(
    id: &'static str,
    label: &'static str,
    menu: &'static [&'static str],
    shortcut: Option<&'static str>,
    params: &'static str,
    enabled: Enabled,
    run: Run,
) -> CommandSpec {
    CommandSpec { id, label, menu, shortcut, params, enabled, run, journal: true, named: crate::commands::NamedKeys::NONE }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "sequence.applyDefaultTransitionsToSelection",
            "Apply Default Transitions to Selection",
            &["Sequence"],
            // ⇧D comes from the Premiere shortcut audit (`shortcut_presets::PREMIERE`)
            None,
            r#"{"clips":[id]?}"#,
            has_clips_or_edit_points,
            apply_default_transitions,
        ),
        spec("sequence.normalizeMixTrack", "Normalize Mix Track…", &["Sequence"], None, r#"{"db":f64=0}"#, has_audio_clips, normalize_mix),
        spec(
            "sequence.transcribe",
            "Transcribe Sequence…",
            &["Sequence"],
            None,
            r#"{"track":"mix"|"A1"|id?,"language":"en|auto"?,"diarize":bool?,"maxSpeakers":n?,"model":str?}"#,
            can_transcribe_sequence,
            transcribe,
        ),
        spec(
            "sequence.simplify",
            "Simplify Sequence…",
            &["Sequence"],
            None,
            r#"{"name":str?,"removeDisabled":bool=true,"removeEmptyTracks":bool=true,"closeGaps":bool=false,"moveClipsDown":bool=false,"removeVideoEffects":bool=false,"removeAudioEffects":bool=false,"removeText":bool=false,"keep":"both|video|audio"?}"#,
            has_seq,
            simplify,
        ),
        spec(
            "sequence.autoReframe",
            "Auto Reframe Sequence…",
            &["Sequence"],
            None,
            r#"{"aspect":"9:16|1:1|4:5|16:9"="9:16","preset":"slower|default|faster"?,"name":str?}"#,
            has_video_clips,
            auto_reframe,
        ),
        spec(
            "captions.showActiveOnly",
            "Show Active Caption Tracks Only",
            &["Sequence", "Captions"],
            None,
            r#"{"track":id|"C1"?}"#,
            has_caption_track,
            show_active_only,
        ),
        spec(
            "markers.addFlashCue",
            "Add Flash Cue Marker…",
            &["Markers"],
            None,
            r#"{"time":ticks?,"name":str?,"comment":str?,"color":label_or_hex?,"author":str?}"#,
            has_seq,
            add_flash_cue,
        ),
    ]
}

// ---------------------------------------------------------------------------------------------
// enablement
// ---------------------------------------------------------------------------------------------

fn has_clips_or_edit_points(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.state.selection.is_empty() && s.state.edit_points.is_empty() { Err("select clips or edit points".into()) } else { Ok(()) }
}

fn has_audio_clips(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    let q = s.active_sequence().ok_or("no sequence is open")?;
    if q.audio_tracks.iter().any(|t| !t.items.is_empty()) { Ok(()) } else { Err("the sequence has no audio clips".into()) }
}

/// Transcribe Sequence runs `transcript.generate`: disabled like it in a build without
/// speech-to-text (#97), and when the sequence has no sound.
fn can_transcribe_sequence(s: &Session) -> std::result::Result<(), String> {
    crate::transcript::can_transcribe(s)?;
    has_audio_clips(s)
}

fn has_video_clips(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    let q = s.active_sequence().ok_or("no sequence is open")?;
    if q.video_tracks.iter().any(|t| !t.items.is_empty()) { Ok(()) } else { Err("the sequence has no video clips".into()) }
}

fn has_caption_track(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.active_sequence().is_some_and(|q| !q.caption_tracks.is_empty()) { Ok(()) } else { Err("the sequence has no caption track".into()) }
}

// ---------------------------------------------------------------------------------------------
// Apply Default Transitions to Selection
// ---------------------------------------------------------------------------------------------

/// Premiere applies the default video / audio transition at each edge of the selected clips
/// (centred on cuts between two clips, starting / ending at a clip's free edge). Edges that
/// already have a transition keep it. With edit points selected (trim mode) and no clips, the
/// transitions go at the edit points.
fn apply_default_transitions(s: &mut Session, p: &Value) -> Result<Value> {
    let clips: Vec<ClipId> = match p.get("clips").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(|v| v.as_u64().map(ClipId)).collect(),
        None => s.state.selection.clone(),
    };
    if clips.is_empty() {
        return crate::trim::apply_default_transitions(s);
    }
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let edges = clip_edges(q, &clips);
    apply_at_edges(s, edges, &Value::Null, "Apply Default Transitions")
}

/// Apply Video / Audio Transition (⌘D / ⇧⌘D) with clips or edit points of `kind` selected: the
/// transition goes at the selected clips' edges (as Apply Default Transitions to Selection), or at
/// the selected edit points, instead of at the playhead (#1124). `None` when nothing of `kind` is
/// selected. `p`'s settings (`effect`, `frames`, `params`, `reverse`) apply to every edge.
pub(crate) fn apply_to_selection(s: &mut Session, p: &Value, kind: TrackKind) -> Result<Option<Value>> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let on_kind = |c: ClipId| q.find_item(c).and_then(|(t, _)| q.track(t)).is_some_and(|t| t.kind == kind);
    let clips: Vec<ClipId> = s.state.selection.iter().copied().filter(|c| on_kind(*c)).collect();
    let edges = if clips.is_empty() {
        s.state.edit_points.iter().filter(|e| on_kind(e.clip)).map(|e| (kind, e.clip, if e.out { "out" } else { "in" })).collect()
    } else {
        clip_edges(q, &clips)
    };
    // an explicit `edge` keeps only that side of each selected clip
    let edges: Vec<_> = match p.get("edge").and_then(Value::as_str) {
        Some(only) => edges.into_iter().filter(|e| e.2 == only).collect(),
        None => edges,
    };
    if clips.is_empty() && edges.is_empty() {
        return Ok(None);
    }
    let label = if kind == TrackKind::Video { "Apply Video Transition" } else { "Apply Audio Transition" };
    apply_at_edges(s, edges, p, label).map(Some)
}

/// The In and Out edges of `clips`, one per cut; edges that already have a transition keep it.
fn clip_edges(q: &Sequence, clips: &[ClipId]) -> Vec<(TrackKind, ClipId, &'static str)> {
    // (track, clip, edge) per distinct cut
    let mut edges: Vec<(TrackKind, ClipId, &'static str, Tick, TrackId)> = Vec::new();
    for c in clips {
        let Some((tid, it)) = q.find_item(*c) else { continue };
        let Some(tr) = q.track(tid) else { continue };
        for (edge, at) in [("in", it.start), ("out", it.end())] {
            if edges.iter().any(|e| e.4 == tid && e.3 == at) {
                continue;
            }
            // an existing transition at this cut stays
            if tr.transitions.iter().any(|x| x.start <= at && x.end() >= at && (x.from == Some(*c) || x.to == Some(*c))) {
                continue;
            }
            edges.push((tr.kind, *c, edge, at, tid));
        }
    }
    edges.into_iter().map(|(kind, clip, edge, _, _)| (kind, clip, edge)).collect()
}

/// Apply a transition at each (track kind, clip, edge) with `settings`, as one undo step `label`.
fn apply_at_edges(s: &mut Session, edges: Vec<(TrackKind, ClipId, &'static str)>, settings: &Value, label: &str) -> Result<Value> {
    let n0 = s.history.undo.len();
    let mut ids = Vec::new();
    let mut errors = Vec::new();
    for (kind, clip, edge) in edges {
        let cmd = if kind == TrackKind::Video { "sequence.applyVideoTransition" } else { "sequence.applyAudioTransition" };
        let mut args = settings.as_object().cloned().unwrap_or_default();
        args.insert("clip".into(), json!(clip.0));
        args.insert("edge".into(), json!(edge));
        match s.execute(cmd, Value::Object(args)) {
            Ok(r) => ids.push(r["transition"].clone()),
            Err(e) => errors.push(e.to_string()),
        }
    }
    crate::clip_ops::collapse_history(s, n0, label);
    if ids.is_empty() {
        return Err(EngineError::Other(errors.into_iter().next().unwrap_or_else(|| "no transition could be applied to the selection".into())));
    }
    Ok(json!({"transitions": ids}))
}

// ---------------------------------------------------------------------------------------------
// Normalize Mix Track
// ---------------------------------------------------------------------------------------------

/// Peak (dBFS) of the active sequence's mix over its whole duration, rendered through the mixer
/// graph exactly like playback and export.
pub fn mix_peak_db(s: &Session) -> Result<f64> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let q = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let sr = q.settings.sample_rate.max(1);
    let total = q.duration().to_units_floor(sr as i64);
    let provider = s.media.full_res_provider(s.project.clone(), s.services.clone());
    let mut peak = 0f32;
    let mut pos = 0i64;
    while pos < total {
        let n = (total - pos).min(sr as i64) as usize;
        let b = filmcraft_render::audio::mix_sequence(&s.project, q, pos, n, &provider);
        peak = b.peaks().into_iter().fold(peak, f32::max);
        pos += n as i64;
    }
    Ok(if peak > 0.0 { 20.0 * (peak as f64).log10() } else { f64::NEG_INFINITY })
}

/// Sequence ▸ Normalize Mix Track…: set the Mix fader so the mix peaks at `db` (default 0 dBFS).
/// The mix is measured, the fader moved by the difference, and measured again (post-fader
/// effects such as a limiter are not linear), up to three times. One undo step.
fn normalize_mix(s: &mut Session, p: &Value) -> Result<Value> {
    let target = f64_p(p, "db").unwrap_or(0.0);
    if !(-96.0..=24.0).contains(&target) {
        return Err(bad("sequence.normalizeMixTrack", "the target must be between -96 and +24 dB"));
    }
    let before = s.active_sequence().map(|q| q.master_volume_db).unwrap_or(0.0);
    let first = mix_peak_db(s)?;
    if !first.is_finite() {
        return Err(EngineError::Other("the mix is silent: nothing to normalize".into()));
    }
    let n0 = s.history.undo.len();
    let mut peak = first;
    for _ in 0..3 {
        let delta = target - peak;
        if delta.abs() < 0.01 {
            break;
        }
        s.edit_sequence("Normalize Mix Track", |q, _, _| {
            q.master_volume_db = (q.master_volume_db + delta).clamp(-96.0, 48.0);
            Ok(())
        })?;
        peak = mix_peak_db(s)?;
    }
    crate::clip_ops::collapse_history(s, n0, "Normalize Mix Track");
    let after = s.active_sequence().map(|q| q.master_volume_db).unwrap_or(0.0);
    Ok(json!({"peakBeforeDb": first, "peakDb": peak, "gainDb": after - before, "masterVolumeDb": after}))
}

// ---------------------------------------------------------------------------------------------
// Transcribe Sequence
// ---------------------------------------------------------------------------------------------

/// Sequence ▸ Transcribe Sequence…: transcribe the media of the sequence's audio clips (all audio
/// tracks — "Mix" — or one track) with `transcript.generate`.
fn transcribe(s: &mut Session, p: &Value) -> Result<Value> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let track = match p.get("track") {
        None => None,
        Some(Value::String(t)) if t.eq_ignore_ascii_case("mix") => None,
        Some(_) => Some(crate::commands::track_p(s, p, "track", "sequence.transcribe")?.ok_or_else(|| bad("sequence.transcribe", "unknown `track`"))?),
    };
    let mut items = Vec::new();
    for t in q.audio_tracks.iter().filter(|t| track.is_none_or(|x| x == t.id)) {
        for it in t.items.iter().filter(|i| i.enabled) {
            if !items.contains(&it.item.0) {
                items.push(it.item.0);
            }
        }
    }
    if items.is_empty() {
        return Err(EngineError::Other("there are no audio clips to transcribe".into()));
    }
    let mut params = json!({"items": items});
    for k in ["language", "diarize", "maxSpeakers", "model"] {
        if let Some(v) = p.get(k) {
            params[k] = v.clone();
        }
    }
    s.execute("transcript.generate", params)
}

// ---------------------------------------------------------------------------------------------
// Auto Reframe Sequence
// ---------------------------------------------------------------------------------------------

/// The frame size of `aspect` ("9:16", "1:1", "4:5", "16:9") built on the short side of a
/// `w`×`h` sequence (1920×1080 → 1080×1920 for 9:16), even and within the encoders' limits.
pub fn reframe_size(w: u32, h: u32, aspect: &str) -> Option<(u32, u32)> {
    let (aw, ah) = match aspect {
        "9:16" => (9u64, 16u64),
        "1:1" => (1, 1),
        "4:5" => (4, 5),
        "16:9" => (16, 9),
        _ => return None,
    };
    // the largest short side that keeps the long side within 16384 for this aspect
    let short = u64::from(w.min(h)).clamp(2, 16384 * aw.min(ah) / aw.max(ah));
    // the short side of the new frame is the old one; the long side follows the ratio
    let (nw, nh) = if aw <= ah { (short, short * ah / aw) } else { (short * aw / ah, short) };
    let even = |v: u64| u32::try_from((v / 2 * 2).clamp(2, 16384)).ok();
    Some((even(nw)?, even(nh)?))
}

/// Sequence ▸ Auto Reframe Sequence…: a copy of the open sequence in another aspect (9:16 for
/// TikTok / Reels / Shorts by default), every picture clip carrying Auto Reframe so the subject
/// stays in frame. The original is untouched; the copy opens. One undo step.
fn auto_reframe(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "sequence.autoReframe";
    let aspect = str_p(p, "aspect").unwrap_or("9:16");
    let preset = match str_p(p, "preset").unwrap_or("default") {
        "slower" => 0,
        "default" => 1,
        "faster" => 2,
        other => return Err(bad(cmd, format!("unknown preset `{other}` (slower, default or faster)"))),
    };
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let src = s.project.item(seq_id).cloned().ok_or(EngineError::NoSequence)?;
    let ItemKind::Sequence(orig) = &src.kind else { return Err(EngineError::NoSequence) };
    // the old frame as it is seen (its display size: wider than its pixels with wide pixels); the
    // copy has square pixels, so it is seen at the aspect asked for
    let seq_par = filmcraft_project::sane_par(orig.settings.par);
    let seq_q = filmcraft_project::par_ratio(seq_par);
    let (old_w, old_h) = (f64::from(orig.settings.width.max(1)) * seq_q, f64::from(orig.settings.height.max(1)));
    // display width in whole pixels (a float-to-integer `as` saturates; the size is checked below)
    let (w, h) = reframe_size(old_w.round() as u32, orig.settings.height, aspect)
        .ok_or_else(|| bad(cmd, format!("unknown aspect `{aspect}` (9:16, 1:1, 4:5 or 16:9)")))?;
    let def = filmcraft_project::find_effect("auto_reframe").ok_or_else(|| EngineError::Other("the Auto Reframe effect is missing".into()))?;
    // The effect follows the subject inside a window of the target shape in the layer's own
    // frame; Motion then scales that window up to cover the new frame and centres it there.
    // (With "Sequence" as its target the effect zoomed inside the 16:9 layer instead, which the
    // copy's Motion, still at the old frame's centre and scale, left in the top of a 9:16 frame.)
    let target = match aspect {
        "9:16" => 1,
        "1:1" => 2,
        "4:5" => 3,
        _ => 4,
    };
    let (new_w, new_h) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let cover = (new_w / old_w).max(new_h / old_h);
    let fit = (new_w / old_w).min(new_h / old_h);
    let name = str_p(p, "name").map(str::to_string).unwrap_or_else(|| format!("{} ({aspect})", src.name));
    let (id, reframed) = s.edit("Auto Reframe Sequence", |pr, st| {
        let mut q = (**orig).clone();
        q.settings.width = w;
        q.settings.height = h;
        q.settings.par = (1, 1);
        let mut reframed = 0usize;
        for t in &mut q.video_tracks {
            for it in &mut t.items {
                // pictures only: titles and shapes are laid out for the new frame already, and a
                // clip reframed by hand keeps what was chosen
                let picture = pr.item(it.item).is_some_and(|x| matches!(x.kind, ItemKind::Media(_) | ItemKind::Subclip { .. } | ItemKind::Sequence(_)));
                if !picture || it.effects.iter().any(|e| e.effect == "auto_reframe") {
                    continue;
                }
                let mut inst = def.instance();
                if let Some(v) = inst.params.get_mut("preset") {
                    v.value = filmcraft_project::ParamValue::Choice(preset);
                }
                if let Some(v) = inst.params.get_mut("aspect") {
                    v.value = filmcraft_project::ParamValue::Choice(target);
                }
                // the picture grows by `cover`. A clip scaled to the frame is first fitted into each
                // frame from its own display size, as the renderer does, so its Scale also makes up
                // for the change of fit (for a source shaped like the old frame, cover / fit).
                let grow = if it.scale_to_frame {
                    match (pr.source_size(it.item), pr.source_par(it.item)) {
                        (Some((sw, sh)), par) => {
                            let p = filmcraft_project::par_ratio(par.map_or(seq_par, filmcraft_project::sane_par));
                            let (dw, dh) = (f64::from(sw.max(1)) * p, f64::from(sh.max(1)));
                            // `fw` is a display width: the old frame's already counts its pixels' shape
                            let fit_in = |fw: f64, fh: f64| (fw / dw).min(fh / dh);
                            cover * fit_in(old_w, old_h) / fit_in(new_w, new_h)
                        }
                        (None, _) => cover / fit,
                    }
                } else {
                    cover
                };
                if let Some(m) = it.effects.iter_mut().find(|e| e.effect == "motion") {
                    // Position is in sequence pixels: an old offset is `seq_q` times wider on screen
                    let old_c = (f64::from(orig.settings.width.max(1)) / 2.0, old_h / 2.0);
                    reframe_motion(m, grow, (cover * seq_q, cover), old_c, (new_w / 2.0, new_h / 2.0));
                }
                it.effects.push(inst);
                reframed += 1;
            }
        }
        q.check().map_err(EngineError::Other)?;
        let bin = pr.root.parent_of(seq_id).filter(|b| b.0 != 0);
        let id = pr.add_item(&name, src.label, ItemKind::Sequence(std::sync::Arc::new(q)), bin);
        st.active_sequence = Some(id);
        if !st.open_sequences.contains(&id) {
            st.open_sequences.push(id);
        }
        st.selection.clear();
        st.project_selection = vec![id];
        Ok((id, reframed))
    })?;
    s.events.push(crate::Event::OpenSequence(id));
    Ok(json!({"sequence": id.0, "name": name, "width": w, "height": h, "reframed": reframed}))
}

/// Motion of a clip copied into a reframed sequence: its Scale grows by `grow` and its position,
/// taken from the old frame's centre, moves to the new one, its offset growing by `offset_grow`
/// across and down (the picture's own growth, in the two frames' pixels: Position is in sequence
/// pixels, which Scale to Frame Size does not touch). Auto positions (NaN, "the centre") stay auto; every keyframe moves the same way.
fn reframe_motion(m: &mut filmcraft_project::EffectInstance, grow: f64, offset_grow: (f64, f64), old_c: (f64, f64), new_c: (f64, f64)) {
    use filmcraft_project::ParamValue;
    let ok = |v: f64| v.is_finite() && v > 0.0;
    if !ok(grow) || !ok(offset_grow.0) || !ok(offset_grow.1) {
        return;
    }
    let scale = |v: &mut ParamValue| {
        if let ParamValue::Float(f) = v {
            *f *= grow;
        }
    };
    let place = |v: &mut ParamValue| {
        if let ParamValue::Vec2(p) = v
            && p.x.is_finite()
            && p.y.is_finite()
        {
            p.x = (p.x - old_c.0) * offset_grow.0 + new_c.0;
            p.y = (p.y - old_c.1) * offset_grow.1 + new_c.1;
        }
    };
    for (name, param) in &mut m.params {
        let f: &dyn Fn(&mut ParamValue) = match name.as_str() {
            "scale" | "scale_width" => &scale,
            "position" => &place,
            _ => continue,
        };
        f(&mut param.value);
        for k in &mut param.keyframes {
            f(&mut k.value);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Simplify Sequence
// ---------------------------------------------------------------------------------------------

/// What Simplify Sequence does to the copy.
#[derive(Clone, Debug)]
pub struct SimplifyOptions {
    pub remove_disabled: bool,
    pub remove_empty_tracks: bool,
    pub close_gaps: bool,
    pub move_clips_down: bool,
    pub remove_video_effects: bool,
    pub remove_audio_effects: bool,
    pub remove_text: bool,
    /// `both`, `video` or `audio`.
    pub keep: String,
}

impl SimplifyOptions {
    pub fn from_params(p: &Value) -> Result<Self> {
        let keep = str_p(p, "keep").unwrap_or("both").to_ascii_lowercase();
        if !matches!(keep.as_str(), "both" | "video" | "audio") {
            return Err(bad("sequence.simplify", "`keep` is both, video or audio"));
        }
        Ok(SimplifyOptions {
            remove_disabled: bool_p(p, "removeDisabled").unwrap_or(true),
            remove_empty_tracks: bool_p(p, "removeEmptyTracks").unwrap_or(true),
            close_gaps: bool_p(p, "closeGaps").unwrap_or(false),
            move_clips_down: bool_p(p, "moveClipsDown").unwrap_or(false),
            remove_video_effects: bool_p(p, "removeVideoEffects").unwrap_or(false),
            remove_audio_effects: bool_p(p, "removeAudioEffects").unwrap_or(false),
            remove_text: bool_p(p, "removeText").unwrap_or(false),
            keep,
        })
    }
}

fn is_text(p: &filmcraft_project::Project, it: &filmcraft_project::TrackItem) -> bool {
    p.item(it.item).is_some_and(|x| matches!(x.kind, ItemKind::Graphic { .. }))
}

/// Apply Simplify Sequence to `q` (a copy). Returns what changed.
pub fn simplify_sequence(proj: &filmcraft_project::Project, q: &mut Sequence, o: &SimplifyOptions) -> Value {
    let mut removed_clips = 0usize;
    // keep only video / audio
    if o.keep == "video" {
        q.audio_tracks.clear();
    } else if o.keep == "audio" {
        q.video_tracks.clear();
    }
    let mut drop: Vec<ClipId> = Vec::new();
    for t in q.video_tracks.iter().chain(q.audio_tracks.iter()) {
        for it in &t.items {
            if (o.remove_disabled && !it.enabled) || (o.remove_text && is_text(proj, it)) {
                drop.push(it.id);
            }
        }
    }
    removed_clips += edit::delete_items(q, &drop);
    // linked partners removed with "keep" lose their link
    let mut links: std::collections::BTreeMap<u64, usize> = Default::default();
    for t in q.all_tracks() {
        for it in &t.items {
            if let Some(l) = it.link {
                *links.entry(l).or_default() += 1;
            }
        }
    }
    for t in q.video_tracks.iter_mut().chain(q.audio_tracks.iter_mut()) {
        for it in &mut t.items {
            if it.link.is_some_and(|l| links.get(&l).copied().unwrap_or(0) < 2) {
                it.link = None;
            }
        }
    }
    if o.remove_text {
        q.caption_tracks.clear();
    }
    // effects (standard ones; intrinsic Motion / Opacity / Volume… and Essential Sound stay)
    let mut removed_effects = 0usize;
    for (video, tracks) in [(true, &mut q.video_tracks), (false, &mut q.audio_tracks)] {
        if (video && !o.remove_video_effects) || (!video && !o.remove_audio_effects) {
            continue;
        }
        for t in tracks.iter_mut() {
            for it in &mut t.items {
                let n = it.effects.len();
                it.effects.retain(|e| e.def().is_none_or(|d| d.intrinsic || filmcraft_project::graphic::is_layer_id(d.id)) || e.essential);
                removed_effects += n - it.effects.len();
            }
            if !video {
                let n = t.effects.len();
                t.effects.clear();
                removed_effects += n;
            }
        }
    }
    // move video clips down to the lowest track where they fit (clips with transitions stay)
    let mut moved = 0usize;
    if o.move_clips_down {
        for ti in 1..q.video_tracks.len() {
            let ids: Vec<ClipId> = q.video_tracks[ti].items.iter().map(|i| i.id).collect();
            for id in ids {
                let Some(pos) = q.video_tracks[ti].items.iter().position(|i| i.id == id) else { continue };
                let it = q.video_tracks[ti].items[pos].clone();
                if q.video_tracks[ti].transitions.iter().any(|x| x.from == Some(id) || x.to == Some(id)) {
                    continue;
                }
                let Some(dest) = (0..ti).find(|&d| !q.video_tracks[d].locked && edit::track_range_empty(&q.video_tracks[d], it.range())) else { continue };
                q.video_tracks[ti].items.remove(pos);
                q.video_tracks[dest].items.push(it);
                q.video_tracks[dest].sort();
                moved += 1;
            }
        }
    }
    // close gaps: spans where no track has anything
    let mut closed = Tick::ZERO;
    if o.close_gaps {
        for g in sequence_gaps(q, None).iter().rev() {
            close_sequence_gap(q, *g, true);
            closed += g.duration;
        }
    }
    // empty tracks (one video and one audio track always stay unless "keep" dropped the kind)
    let mut removed_tracks = 0usize;
    if o.remove_empty_tracks {
        for tracks in [&mut q.video_tracks, &mut q.audio_tracks] {
            // all empty: the first track stays so the sequence remains editable
            let all_empty = tracks.iter().all(|t| t.items.is_empty());
            let n = tracks.len();
            let mut first = true;
            tracks.retain(|t| {
                let keep = !t.items.is_empty() || (all_empty && first);
                first = false;
                keep
            });
            removed_tracks += n - tracks.len();
        }
    }
    json!({"removedClips": removed_clips, "removedEffects": removed_effects, "movedClips": moved, "closedGaps": closed.0, "removedTracks": removed_tracks})
}

/// Spans where no track has anything (clips or captions), in time order: the gaps before, between
/// and inside the material, never the open time after the last clip. With `within`, only the gaps
/// that lie entirely inside it (Close Gap between In and Out).
pub(crate) fn sequence_gaps(q: &Sequence, within: Option<TimeRange>) -> Vec<TimeRange> {
    let mut spans: Vec<TimeRange> = q.all_tracks().flat_map(|t| t.items.iter().map(|i| i.range())).collect();
    spans.extend(q.caption_tracks.iter().flat_map(|t| t.captions.iter().map(|c| c.range())));
    spans.sort_by_key(|r| r.start);
    let mut gaps: Vec<TimeRange> = Vec::new();
    let mut cursor = Tick::ZERO;
    for r in &spans {
        if r.start > cursor {
            gaps.push(TimeRange::from_bounds(cursor, r.start));
        }
        cursor = cursor.max(r.end());
    }
    if let Some(w) = within {
        gaps.retain(|g| g.start >= w.start && g.end() <= w.end());
    }
    gaps
}

/// Ripple one of [`sequence_gaps`] closed: everything after it, on every track, moves left by its
/// length (it is empty on all of them, so nothing can collide). Close later gaps first.
pub(crate) fn close_sequence_gap(q: &mut Sequence, g: TimeRange, markers: bool) {
    for t in q.video_tracks.iter_mut().chain(q.audio_tracks.iter_mut()) {
        edit::shift_track_from(t, g.end(), Tick::ZERO - g.duration);
    }
    for t in &mut q.caption_tracks {
        for c in t.captions.iter_mut().filter(|c| c.start >= g.end()) {
            c.start -= g.duration;
        }
    }
    if markers {
        crate::sequence_tools::ripple_markers(&mut q.markers, g.end(), Tick::ZERO - g.duration);
    }
}

fn simplify(s: &mut Session, p: &Value) -> Result<Value> {
    let o = SimplifyOptions::from_params(p)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let src = s.project.item(seq_id).cloned().ok_or(EngineError::NoSequence)?;
    let name = str_p(p, "name").map(str::to_string).unwrap_or_else(|| format!("{} (Simplified)", src.name));
    let (id, report) = s.edit("Simplify Sequence", |pr, st| {
        let ItemKind::Sequence(q) = &src.kind else { return Err(EngineError::NoSequence) };
        let mut q = (**q).clone();
        let report = simplify_sequence(pr, &mut q, &o);
        // the copy's tracks, clips and markers get ids of their own (see `edit.duplicate`)
        q.reassign_ids(&mut || pr.alloc_id());
        q.check().map_err(EngineError::Other)?;
        let bin = pr.root.parent_of(seq_id).filter(|b| b.0 != 0);
        let id = pr.add_item(&name, src.label, ItemKind::Sequence(std::sync::Arc::new(q)), bin);
        st.active_sequence = Some(id);
        if !st.open_sequences.contains(&id) {
            st.open_sequences.push(id);
        }
        st.selection.clear();
        st.project_selection = vec![id];
        Ok((id, report))
    })?;
    s.events.push(crate::Event::OpenSequence(id));
    let mut out = report;
    out["sequence"] = json!(id.0);
    out["name"] = json!(name);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Captions ▸ Show Active Caption Tracks Only
// ---------------------------------------------------------------------------------------------

/// The active caption track: the one named by `track`, else the track of the selected caption,
/// else a targeted caption track, else the top one.
fn active_caption_track(s: &Session, p: &Value) -> Option<TrackId> {
    let q = s.active_sequence()?;
    if let Some(v) = p.get("track") {
        if let Some(id) = v.as_u64() {
            return q.caption_track(TrackId(id)).map(|t| t.id);
        }
        let n: usize = v.as_str()?.trim_start_matches(['C', 'c']).parse().ok()?;
        return q.caption_tracks.get(n.checked_sub(1)?).map(|t| t.id);
    }
    if let Some(t) = s.state.caption_selection.iter().find_map(|c| q.find_caption(*c).map(|x| x.0)) {
        return Some(t);
    }
    let tg = s.targeting().targeted;
    q.caption_tracks.iter().find(|t| tg.contains(&t.id)).or(q.caption_tracks.first()).map(|t| t.id)
}

fn show_active_only(s: &mut Session, p: &Value) -> Result<Value> {
    let active = active_caption_track(s, p).ok_or_else(|| bad("captions.showActiveOnly", "no such caption track"))?;
    s.edit("Show Active Caption Tracks Only", |pr, st| {
        let seq = st.active_sequence.ok_or(EngineError::NoSequence)?;
        for t in &mut pr.sequence_mut(seq).ok_or(EngineError::NoSequence)?.caption_tracks {
            t.enabled = t.id == active;
        }
        Ok(())
    })?;
    Ok(json!({"track": active.0}))
}

// ---------------------------------------------------------------------------------------------
// Markers ▸ Add Flash Cue Marker…
// ---------------------------------------------------------------------------------------------

fn add_flash_cue(s: &mut Session, p: &Value) -> Result<Value> {
    let t = s.sequence_rate().snap(sequence_time_p(s, p, "", "markers.addFlashCue")?.unwrap_or(s.playhead()));
    let n = s.active_sequence().map(|q| q.markers.iter().filter(|m| m.kind == MarkerKind::FlashCue).count()).unwrap_or(0) + 1;
    let name = str_p(p, "name").map(str::to_string).unwrap_or_else(|| format!("Cue Point {n}"));
    let comment = str_p(p, "comment").unwrap_or("").to_string();
    let (color, custom_color) = marker_color_p(p, "markers.addFlashCue")?.unwrap_or((Label::Green, None));
    let author = crate::commands::marker_author_p(p, "markers.addFlashCue")?.unwrap_or_default();
    let dur = u64_p(p, "durationFrames").map(|f| s.sequence_rate().tick_of(f as i64)).unwrap_or(Tick::ZERO);
    let id = s.edit_sequence("Add Flash Cue Marker", |q, ctx, _| {
        let id = MarkerId(ctx.alloc());
        q.markers.push(Marker { url: String::new(), author, custom_color, id, start: t, duration: dur, name, comment, kind: MarkerKind::FlashCue, color });
        q.markers.sort_by_key(|m| m.start);
        Ok(id)
    })?;
    Ok(json!({"marker": id.0}))
}

#[cfg(test)]
mod tests;
