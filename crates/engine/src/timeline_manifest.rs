//! Deterministic timeline assembly from a manifest (`timeline.assemble`).
//!
//! A manifest names media files in a fixed order; the command imports each distinct path once,
//! places every entry explicitly (track and time always passed, never the playhead/targeting
//! defaults), and reports exactly what it placed. Same manifest + same starting project ⇒ same
//! timeline: entry order is import and placement order, sequential entries append at a per-track
//! cursor, and the whole assembly is one undo step that rolls back on any failure. Per clip it
//! can also stamp a marker carrying the entry's narration/director notes (feature: note
//! injection), so the marker row above each clip says what the shot is for while editing.
//!
//! Manifest (JSON, `version` 1; unknown fields are refused):
//!
//! ```json
//! {"version":1,
//!  "sequence":{"name":"Assembly","width":1920,"height":1080,"fps":30},
//!  "clips":[{"path":"a.mp4","track":"V1","audioTrack":"A1",
//!            "sourceInSeconds":0,"durationSeconds":4.5,"startSeconds":12,
//!            "speed":1.0,"fitSeconds":4.2,"transitionIn":{"type":"cross-dissolve","frames":4},
//!            "narration_text":"…","director_notes":"…"}]}
//! ```
//!
//! Relative media paths resolve against the manifest file's folder. The file is read through the
//! host `Services`, so every host (desktop, CLI, web) reads it the same way.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use filmcraft_project::{BinId, ClipId, ItemId, TrackId, TrackKind};
use filmcraft_time::Tick;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, u64_p};
use crate::{EngineError, Result, Session};

const CMD: &str = "timeline.assemble";
/// A manifest is a small text file; refuse absurd ones before they fill memory.
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    sequence: Option<SequenceSpec>,
    clips: Vec<ClipSpec>,
}

#[derive(Clone, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct SequenceSpec {
    name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<f64>,
    video: Option<usize>,
    audio: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClipSpec {
    path: String,
    #[serde(default)]
    track: Option<String>,
    #[serde(default, rename = "audioTrack")]
    audio_track: Option<String>,
    #[serde(default, rename = "sourceInSeconds")]
    source_in_seconds: Option<f64>,
    #[serde(default, rename = "durationSeconds")]
    duration_seconds: Option<f64>,
    #[serde(default, rename = "startSeconds")]
    start_seconds: Option<f64>,
    #[serde(default, rename = "fitSeconds")]
    fit_seconds: Option<f64>,
    #[serde(default)]
    speed: Option<f64>,
    #[serde(default, rename = "transitionIn")]
    transition_in: Option<TransitionSpec>,
    #[serde(default, alias = "narrationText")]
    narration_text: Option<String>,
    #[serde(default, alias = "directorNotes")]
    director_notes: Option<String>,
}

/// `transitionIn`: the transition on the edit into this clip. `type` is a transition id or
/// display name (`cross-dissolve`/`cross_dissolve`/`Cross Dissolve` …), `frames` its duration.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransitionSpec {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    frames: Option<i64>,
}

/// The micro-stretch band: a clip whose natural duration is within ±5% of its `fitSeconds`
/// slot is played at exactly the ratio that fills the slot; outside the band it plays natural
/// and the edit into it gets a dissolve instead. Returns the stretch ratio, or `None` outside.
pub(crate) fn stretch_ratio(natural: Tick, fit: Tick) -> Option<f64> {
    if fit.0 <= 0 {
        return None;
    }
    let ratio = natural.0 as f64 / fit.0 as f64;
    (0.95..=1.05).contains(&ratio).then_some(ratio)
}

fn check_seconds(entry: usize, field: &str, value: Option<f64>, allow_zero: bool) -> Result<()> {
    if let Some(v) = value
        && (!v.is_finite() || v < 0.0 || (!allow_zero && v == 0.0))
    {
        return Err(bad(CMD, format!("entry {entry}: `{field}` must be a {} number", if allow_zero { "non-negative" } else { "positive" })));
    }
    Ok(())
}

/// Everything that can be refused before anything is placed. Track existence is checked during
/// placement, but the assembly runs in one `edit_group`, so a failure there rolls the whole
/// thing (imports included) back.
fn validate(m: &Manifest) -> Result<()> {
    if let Some(v) = m.version
        && v != 1
    {
        return Err(bad(CMD, format!("unsupported manifest version {v} (this build reads version 1)")));
    }
    if m.clips.is_empty() {
        return Err(bad(CMD, "manifest has no `clips`"));
    }
    for (i, c) in m.clips.iter().enumerate() {
        let entry = i + 1;
        if c.path.trim().is_empty() {
            return Err(bad(CMD, format!("entry {entry}: `path` is empty")));
        }
        check_seconds(entry, "sourceInSeconds", c.source_in_seconds, true)?;
        check_seconds(entry, "durationSeconds", c.duration_seconds, false)?;
        check_seconds(entry, "startSeconds", c.start_seconds, true)?;
        check_seconds(entry, "fitSeconds", c.fit_seconds, false)?;
        check_seconds(entry, "speed", c.speed, false)?;
        if let Some(t) = &c.transition_in {
            if t.kind.as_deref().is_some_and(|k| k.trim().is_empty()) {
                return Err(bad(CMD, format!("entry {entry}: `transitionIn.type` is empty")));
            }
            if t.frames.is_some_and(|f| f <= 0) {
                return Err(bad(CMD, format!("entry {entry}: `transitionIn.frames` must be positive")));
            }
        }
    }
    Ok(())
}

/// The manifest from `{manifest: <object>}`, `{manifest: <path>}` or `{path: <path>}`, plus the
/// folder relative media paths resolve against (the manifest file's parent, when there is one).
fn load_manifest(s: &Session, p: &Value) -> Result<(Manifest, Option<PathBuf>)> {
    let from = p.get("manifest").filter(|v| !v.is_null()).or_else(|| p.get("path"));
    let Some(from) = from else {
        return Err(bad(CMD, "need `manifest` (an object or a manifest file path)"));
    };
    if let Some(text) = from.as_str() {
        let bytes = s.services.read_file_bounded(text, MAX_MANIFEST_BYTES).map_err(|e| EngineError::Other(format!("{text}: {e}")))?;
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|e| bad(CMD, format!("manifest: {e}")))?;
        let base = Path::new(text).parent().filter(|d| !d.as_os_str().is_empty()).map(Path::to_path_buf);
        return Ok((manifest, base));
    }
    let manifest: Manifest = serde_json::from_value(from.clone()).map_err(|e| bad(CMD, format!("manifest: {e}")))?;
    Ok((manifest, None))
}

/// The trailing `1` of `V1`/`A1` — how many tracks of that kind a manifest asks for.
fn track_index(spec: &str) -> Option<usize> {
    let digits: String = spec.trim().chars().skip_while(|c| c.is_ascii_alphabetic()).collect();
    digits.parse::<usize>().ok().filter(|n| *n > 0)
}

fn needed_tracks(m: &Manifest, video: bool) -> usize {
    m.clips
        .iter()
        .map(|c| {
            let spec = if video { c.track.as_deref() } else { c.audio_track.as_deref() };
            spec.and_then(track_index).unwrap_or(1)
        })
        .max()
        .unwrap_or(1)
        .max(1)
}

fn resolve_sequence(s: &mut Session, m: &Manifest) -> Result<ItemId> {
    if m.sequence.is_none()
        && let Some(id) = s.state.active_sequence
    {
        return Ok(id);
    }
    let spec = m.sequence.clone().unwrap_or_default();
    let mut params = json!({"name": spec.name.clone().unwrap_or_else(|| "Assembly".to_string())});
    if let Some(w) = spec.width {
        params["width"] = json!(w);
    }
    if let Some(h) = spec.height {
        params["height"] = json!(h);
    }
    if let Some(fps) = spec.fps {
        params["fps"] = json!(fps);
    }
    params["video"] = json!(spec.video.unwrap_or_else(|| needed_tracks(m, true)));
    params["audio"] = json!(spec.audio.unwrap_or_else(|| needed_tracks(m, false)));
    let made = s.execute("file.newSequence", params)?;
    made["sequence"].as_u64().map(ItemId).ok_or_else(|| EngineError::Other("file.newSequence reported no sequence".into()))
}

fn find_track(s: &Session, kind: TrackKind, spec: Option<&str>, entry: usize) -> Result<TrackId> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (tracks, label) = match kind {
        TrackKind::Video => (&seq.video_tracks, "video"),
        TrackKind::Audio => (&seq.audio_tracks, "audio"),
    };
    if let Some(name) = spec {
        if let Some(t) = tracks.iter().find(|t| t.name == name) {
            return Ok(t.id);
        }
        if let Some(i) = track_index(name)
            && let Some(t) = tracks.get(i - 1)
        {
            return Ok(t.id);
        }
        return Err(bad(CMD, format!("entry {entry}: no {label} track named `{name}`")));
    }
    tracks.first().map(|t| t.id).ok_or_else(|| bad(CMD, format!("entry {entry}: the sequence has no {label} track")))
}

fn resolve_path(base: Option<&Path>, raw: &str) -> String {
    let p = Path::new(raw);
    match base {
        Some(dir) if !p.is_absolute() => dir.join(p).to_string_lossy().into_owned(),
        _ => raw.to_string(),
    }
}

/// The marker comment for an entry, or `None` when it carries no notes.
fn note_comment(entry: &ClipSpec) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(n) = entry.narration_text.as_deref().filter(|t| !t.trim().is_empty()) {
        lines.push(format!("Narration: {n}"));
    }
    if let Some(n) = entry.director_notes.as_deref().filter(|t| !t.trim().is_empty()) {
        lines.push(format!("Director notes: {n}"));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn marker_name(entry: usize, raw_path: &str) -> String {
    let file = Path::new(raw_path).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| raw_path.to_string());
    format!("#{entry} {file}")
}

/// Import one resolved path (each distinct path once per assembly) and return its item id.
fn import_once(s: &mut Session, resolved: &str, bin: Option<BinId>, entry: usize) -> Result<ItemId> {
    // Refuse non-media before `file.import` can dispatch it elsewhere: a preset file would be
    // persisted into the preset library (a side effect `edit_group` cannot roll back) before
    // the missing media item is noticed.
    if !filmcraft_media::is_importable(Path::new(resolved)) {
        return Err(bad(CMD, format!("entry {entry}: `{resolved}` is not a media file")));
    }
    let mut params = json!({"paths": [resolved]});
    if let Some(b) = bin {
        params["bin"] = json!(b.0);
    }
    // One call per entry: a batched import's `items` skips paths that divert to other buckets
    // (projects, captions, presets), which would break the path→item mapping.
    let imported = s.execute("file.import", params).map_err(|e| bad(CMD, format!("entry {entry}: {e}")))?;
    if let Some(errors) = imported["errors"].as_array().filter(|a| !a.is_empty()) {
        let why: Vec<String> = errors.iter().filter_map(Value::as_str).map(str::to_string).collect();
        return Err(bad(CMD, format!("entry {entry}: {}", why.join("; "))));
    }
    imported["items"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(Value::as_u64)
        .map(ItemId)
        .ok_or_else(|| bad(CMD, format!("entry {entry}: `{resolved}` did not import as media")))
}

/// What one placement landed, read back after the fact (and again after any speed change):
/// the picture clip defines the reported span; the first sound clip is the audio counterpart.
struct PlacedInfo {
    primary_track: TrackId,
    start: Tick,
    duration: Tick,
    video_clip: Option<ClipId>,
    audio_clip: Option<ClipId>,
    audio_track: Option<TrackId>,
    audio_start: Option<Tick>,
    audio_duration: Option<Tick>,
    ends: Vec<(TrackId, Tick)>,
}

fn placed_info(s: &Session, clips: &[ClipId], entry_no: usize) -> Result<PlacedInfo> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let primary_id = primary_clip(clips, seq);
    let (mut primary_track, mut start, mut duration) = (TrackId(0), Tick::ZERO, Tick::ZERO);
    let (mut video_clip, mut audio_clip, mut audio_track, mut audio_start, mut audio_duration) = (None, None, None, None, None);
    let mut ends = Vec::new();
    for clip in clips {
        let Some((track_id, it)) = seq.find_item(*clip) else { continue };
        ends.push((track_id, it.end()));
        if seq.video_tracks.iter().any(|t| t.id == track_id) {
            if video_clip.is_none() {
                video_clip = Some(*clip);
            }
        } else if audio_clip.is_none() {
            audio_clip = Some(*clip);
            audio_track = Some(track_id);
            audio_start = Some(it.start);
            audio_duration = Some(it.duration);
        }
        if *clip == primary_id {
            primary_track = track_id;
            start = it.start;
            duration = it.duration;
        }
    }
    if duration == Tick::ZERO && primary_id != ClipId(0) {
        return Err(bad(CMD, format!("entry {entry_no}: placed clips not found")));
    }
    Ok(PlacedInfo { primary_track, start, duration, video_clip, audio_clip, audio_track, audio_start, audio_duration, ends })
}

/// The video effect a `transitionIn` names, normalized to the registry's id spelling.
fn transition_effect(entry: &ClipSpec) -> String {
    entry
        .transition_in
        .as_ref()
        .and_then(|t| t.kind.as_deref())
        .map(|k| k.trim().to_ascii_lowercase().replace('-', "_"))
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| "cross_dissolve".to_string())
}

/// Put the entry's head transition on its first picture/sound clips: the explicit
/// `transitionIn` when present, otherwise the fit policy's default 4-frame cross-dissolve
/// (only where a previous clip actually meets this one — there is no cut to dissolve at the
/// head of the sequence or across a gap). Returns the transition ids created.
fn apply_head_transitions(
    s: &mut Session,
    entry: &ClipSpec,
    info: &PlacedInfo,
    adjacent_video: bool,
    adjacent_audio: bool,
    auto_dissolve: bool,
    entry_no: usize,
) -> Result<Vec<u64>> {
    let explicit = entry.transition_in.is_some();
    if !explicit && !auto_dissolve {
        return Ok(Vec::new());
    }
    let effect = transition_effect(entry);
    let frames = entry.transition_in.as_ref().and_then(|t| t.frames).unwrap_or(4);
    let mut ids = Vec::new();
    if let Some(clip) = info.video_clip
        && (explicit || adjacent_video)
    {
        let made = s
            .execute("sequence.applyVideoTransition", json!({"clip": clip.0, "edge": "in", "effect": effect, "frames": frames, "align": "center"}))
            .map_err(|e| bad(CMD, format!("entry {entry_no}: {e}")))?;
        ids.push(made["transition"].as_u64().unwrap_or_default());
    }
    // A dissolve's sound counterpart is the constant-power crossfade. Other picture effects
    // (dip to black, wipe, …) have no audio transition of the same name in the registry, so
    // they get none rather than failing the whole assembly on the audio lookup.
    let audio_effect = (effect.contains("dissolve") || effect == "constant_power").then_some("constant_power");
    if let (Some(clip), Some(audio_effect)) = (info.audio_clip, audio_effect)
        && (explicit || adjacent_audio)
    {
        let made = s
            .execute("sequence.applyAudioTransition", json!({"clip": clip.0, "edge": "in", "effect": audio_effect, "frames": frames, "align": "center"}))
            .map_err(|e| bad(CMD, format!("entry {entry_no}: {e}")))?;
        ids.push(made["transition"].as_u64().unwrap_or_default());
    }
    Ok(ids)
}

fn assemble_inner(s: &mut Session, m: &Manifest, base: Option<&Path>, bin: Option<BinId>) -> Result<Value> {
    let sequence = resolve_sequence(s, m)?;
    // Sequential placement appends after whatever the sequence already holds on each track.
    let mut cursors: HashMap<TrackId, Tick> = HashMap::new();
    {
        let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
        for t in seq.video_tracks.iter().chain(&seq.audio_tracks) {
            cursors.insert(t.id, t.items.iter().map(|it| it.end()).max().unwrap_or(Tick::ZERO));
        }
    }
    let mut by_path: HashMap<String, ItemId> = HashMap::new();
    let mut imported: Vec<Value> = Vec::new();
    let mut placed: Vec<Value> = Vec::new();
    let mut markers: Vec<u64> = Vec::new();
    let mut all_transitions: Vec<u64> = Vec::new();
    // The previous entry's picture/sound clip ends, for telling a true cut (where the fit
    // policy's dissolve belongs) from a gap or the sequence head.
    let mut prev_video: Option<(TrackId, Tick)> = None;
    let mut prev_audio: Option<(TrackId, Tick)> = None;

    for (index, entry) in m.clips.iter().enumerate() {
        let entry_no = index + 1;
        let resolved = resolve_path(base, &entry.path);
        let item = match by_path.get(&resolved) {
            Some(id) => *id,
            None => {
                let id = import_once(s, &resolved, bin, entry_no)?;
                by_path.insert(resolved.clone(), id);
                imported.push(json!({"path": resolved, "item": id.0}));
                id
            }
        };
        let (has_video, has_audio) = s.project.source_streams(item);
        let video_track = if has_video { Some(find_track(s, TrackKind::Video, entry.track.as_deref(), entry_no)?) } else { None };
        let audio_track = if has_audio { Some(find_track(s, TrackKind::Audio, entry.audio_track.as_deref(), entry_no)?) } else { None };
        // Every lane this placement can touch, before choosing the append time: multi-stream
        // sound splits onto the audio tracks below its destination (the same specs `place_item`
        // uses), so a sequential entry must append after material on all of them, not just the
        // first. Lanes the sequence does not have yet are grown empty by the placement.
        let lanes = {
            let mut lanes: Vec<TrackId> = video_track.into_iter().collect();
            if let Some(adest) = audio_track {
                let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
                let clips =
                    s.project.resolve_media(item).and_then(|(_, m, _)| m.interpret.audio_channels.as_ref()).map(|m| m.clips.clone()).unwrap_or_default();
                let streams = s.project.resolve_media(item).map_or(1, |(_, m, _)| m.info.audio_streams.len());
                let specs = crate::commands::audio_placement_specs(&clips, streams);
                match seq.audio_tracks.iter().position(|t| t.id == adest) {
                    Some(first) => {
                        for spec in &specs {
                            if let Some(t) = seq.audio_tracks.get(first + spec.track_offset) {
                                lanes.push(t.id);
                            }
                        }
                    }
                    None => lanes.push(adest),
                }
            }
            lanes
        };
        let at = entry
            .start_seconds
            .map(Tick::from_seconds_f64)
            .unwrap_or_else(|| lanes.iter().map(|t| cursors.get(t).copied().unwrap_or(Tick::ZERO)).max().unwrap_or(Tick::ZERO));
        // The source range, with `timeline.place`'s defaults (marks, then the item's full run).
        let (sin, dur_source) = {
            let pi = s.project.item(item).ok_or_else(|| bad(CMD, format!("entry {entry_no}: imported item vanished")))?;
            let full = crate::commands::full_duration(s, pi);
            let (mi, mo) = match &pi.kind {
                filmcraft_project::ItemKind::Media(m) => (m.mark_in, m.mark_out.map(|o| o + pi.frame_rate().frame_duration())),
                filmcraft_project::ItemKind::Subclip { range, .. } => (Some(range.start), Some(range.end())),
                _ => (None, None),
            };
            let sin = entry.source_in_seconds.map(Tick::from_seconds_f64).or(mi).unwrap_or_default();
            let dur = entry.duration_seconds.map(Tick::from_seconds_f64).unwrap_or_else(|| mo.unwrap_or(full) - sin);
            (sin, dur)
        };
        if sin < Tick::ZERO || dur_source <= Tick::ZERO {
            return Err(bad(CMD, format!("entry {entry_no}: source range is empty")));
        }
        // On the frame grid, as `timeline.place` snaps: start and end each to the nearest frame.
        let rate = s.sequence_rate();
        let at = rate.snap_nearest(at);
        let natural = rate.snap_nearest(Tick(at.0.saturating_add(dur_source.0))) - at;
        if natural <= Tick::ZERO {
            return Err(bad(CMD, format!("entry {entry_no}: source range is empty at the sequence frame rate")));
        }
        // Fit policy, decided before placement: an explicit speed wins; otherwise `fitSeconds`
        // either stretches the clip at exactly the ratio that fills its slot (natural duration
        // within ±5%) or leaves it natural and dissolves the edit into it. The speed is applied
        // by the placement itself, so only the final span is ever overwritten on the destination
        // tracks and nothing downstream can clamp it afterwards.
        let (effective_speed, mut fit_mode) = if let Some(speed) = entry.speed {
            (Some(speed), "explicit")
        } else if let Some(fit) = entry.fit_seconds {
            let fit_tick = rate.snap_nearest(Tick::from_seconds_f64(fit));
            match stretch_ratio(natural, fit_tick) {
                Some(ratio) => (Some(ratio), "stretch"),
                None => (None, "dissolve"),
            }
        } else {
            (None, "natural")
        };
        let clips = crate::commands::place_item(
            s,
            crate::commands::ItemPlacement {
                item,
                range: filmcraft_time::TimeRange::new(sin, natural),
                at,
                vdest: video_track,
                adest: audio_track,
                insert: false,
                label: "Assemble Timeline From Manifest",
                audio_split: None,
                speed: effective_speed,
            },
        )
        .map_err(|e| bad(CMD, format!("entry {entry_no}: {e}")))?;
        if clips.is_empty() {
            return Err(bad(CMD, format!("entry {entry_no}: nothing was placed")));
        }
        // Read back where the clips landed (after any speed change).
        let post = placed_info(s, &clips, entry_no)?;
        let adjacent_video = prev_video.is_some_and(|(t, end)| t == post.primary_track && end == post.start);
        let adjacent_audio = match (prev_audio, post.audio_track, post.audio_start) {
            (Some((pt, pe)), Some(at), Some(ast)) => pt == at && pe == ast,
            _ => false,
        };
        let transitions = apply_head_transitions(s, entry, &post, adjacent_video, adjacent_audio, fit_mode == "dissolve", entry_no)?;
        all_transitions.extend(transitions.iter().copied());
        if fit_mode == "dissolve" && transitions.is_empty() {
            fit_mode = "natural";
        }
        let (start, duration) = (post.start, post.duration);
        for (track_id, end) in &post.ends {
            let cursor = cursors.entry(*track_id).or_insert(Tick::ZERO);
            *cursor = (*cursor).max(*end);
        }
        if post.video_clip.is_some() {
            prev_video = Some((post.primary_track, start + duration));
        }
        if let (Some(tid), Some(astart), Some(adur)) = (post.audio_track, post.audio_start, post.audio_duration) {
            prev_audio = Some((tid, astart + adur));
        }
        let marker = match note_comment(entry) {
            Some(comment) => {
                let rate = s.sequence_rate();
                let frames = rate.frame_at(start + duration) - rate.frame_at(start);
                let made = s
                    .execute("markers.add", json!({"time": start.0, "name": marker_name(entry_no, &entry.path), "comment": comment, "durationFrames": frames}))
                    .map_err(|e| bad(CMD, format!("entry {entry_no}: {e}")))?;
                let id = made["marker"].as_u64().unwrap_or_default();
                markers.push(id);
                json!(id)
            }
            None => Value::Null,
        };
        placed.push(json!({"entry": entry_no, "item": item.0, "clips": clips.iter().map(|c| c.0).collect::<Vec<_>>(), "start": start.0, "duration": duration.0, "speed": effective_speed.unwrap_or(1.0), "fitMode": fit_mode, "transitions": transitions, "marker": marker}));
    }
    Ok(json!({"sequence": sequence.0, "imported": imported, "placed": placed, "markers": markers, "transitions": all_transitions}))
}

/// The first clip id of the placed set that sits on a video track (the picture defines the
/// marker span and the reported start), or the first clip overall.
fn primary_clip(clips: &[ClipId], seq: &filmcraft_project::Sequence) -> ClipId {
    clips.iter().copied().find(|c| seq.find_item(*c).is_some_and(|(tid, _)| seq.video_tracks.iter().any(|t| t.id == tid))).unwrap_or(clips[0])
}

fn assemble(s: &mut Session, p: &Value) -> Result<Value> {
    let (manifest, base) = load_manifest(s, p)?;
    validate(&manifest)?;
    let bin = u64_p(p, "bin").map(BinId);
    s.edit_group("Assemble Timeline From Manifest", |s| assemble_inner(s, &manifest, base.as_deref(), bin))
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Assemble Timeline From Manifest",
        menu: &[],
        shortcut: None,
        params: r#"{"manifest":str|{"version":1,"sequence":{"name":str,"width":u32?,"height":u32?,"fps":f64?,"video":usize?,"audio":usize?}?,"clips":[{"path":str,"track":str?,"audioTrack":str?,"sourceInSeconds":f64?,"durationSeconds":f64?,"startSeconds":f64?,"fitSeconds":f64?,"speed":f64?,"transitionIn":{"type":str,"frames":i64}?,"narration_text":str?,"director_notes":str?}]},"bin":binId?}"#,
        enabled: always,
        run: assemble,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}
