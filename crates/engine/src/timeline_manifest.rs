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
    #[allow(dead_code)]
    transition_in: Option<Value>,
    #[serde(default, alias = "narrationText")]
    narration_text: Option<String>,
    #[serde(default, alias = "directorNotes")]
    director_notes: Option<String>,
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
        let (has_video, has_audio) = {
            let pi = s.project.item(item).ok_or_else(|| bad(CMD, format!("entry {entry_no}: imported item vanished")))?;
            (pi.has_video(), pi.has_audio())
        };
        let video_track = if has_video { Some(find_track(s, TrackKind::Video, entry.track.as_deref(), entry_no)?) } else { None };
        let audio_track = if has_audio { Some(find_track(s, TrackKind::Audio, entry.audio_track.as_deref(), entry_no)?) } else { None };
        let at = entry.start_seconds.map(Tick::from_seconds_f64).unwrap_or_else(|| {
            let mut at = Tick::ZERO;
            for t in [video_track, audio_track].into_iter().flatten() {
                at = at.max(cursors.get(&t).copied().unwrap_or(Tick::ZERO));
            }
            at
        });
        let mut params = json!({"item": item.0, "time": at.0, "insert": false});
        if let Some(t) = video_track {
            params["track"] = json!(t.0);
        }
        if let Some(t) = audio_track {
            params["audioTrack"] = json!(t.0);
        }
        if let Some(v) = entry.source_in_seconds {
            params["sourceIn"] = json!({"seconds": v});
        }
        if let Some(v) = entry.duration_seconds {
            params["duration"] = json!({"seconds": v});
        }
        let placed_now = s.execute("timeline.place", params).map_err(|e| bad(CMD, format!("entry {entry_no}: {e}")))?;
        let clips: Vec<ClipId> = placed_now["clips"].as_array().map(|a| a.iter().filter_map(Value::as_u64).map(ClipId).collect()).unwrap_or_default();
        if clips.is_empty() {
            return Err(bad(CMD, format!("entry {entry_no}: nothing was placed")));
        }
        if let Some(speed) = entry.speed {
            s.execute("clip.speedDuration", json!({"clips": clips, "speed": speed * 100.0, "ripple": false}))
                .map_err(|e| bad(CMD, format!("entry {entry_no}: {e}")))?;
        }
        // Read back where the clips landed (after any speed change) and advance the cursors.
        let (start, duration) = {
            let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
            let primary_id = primary_clip(&clips, seq);
            let mut primary: Option<(Tick, Tick)> = None;
            for clip in &clips {
                let Some((track_id, it)) = seq.find_item(*clip) else { continue };
                let end = cursors.entry(track_id).or_insert(Tick::ZERO);
                *end = (*end).max(it.end());
                if *clip == primary_id {
                    primary = Some((it.start, it.duration));
                }
            }
            primary.ok_or_else(|| bad(CMD, format!("entry {entry_no}: placed clips not found")))?
        };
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
        placed.push(json!({"entry": entry_no, "item": item.0, "clips": clips.iter().map(|c| c.0).collect::<Vec<_>>(), "start": start.0, "duration": duration.0, "speed": entry.speed.unwrap_or(1.0), "marker": marker}));
    }
    Ok(json!({"sequence": sequence.0, "imported": imported, "placed": placed, "markers": markers}))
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
