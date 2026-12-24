//! Markers ▸ Detect Audio Beats: a sequence marker on every beat of an audio clip (#1816).
//!
//! The clip's own sound is analysed, with its speed, Remix, clip gain and effects but without Volume, by the beat
//! tracker of [`crate::remix`]. Beats that it finds between the kicks move onto them. Each marker sits on the
//! sequence frame nearest to its beat.

use std::collections::HashSet;

use filmcraft_audio_dsp::beat_phase::beats_on_the_bass;
use filmcraft_audio_dsp::remix::{self as dsp, RemixError};
use filmcraft_project::{ClipId, Label, Marker, MarkerId, MarkerKind, TrackItem, TrackKind};
use filmcraft_render::SourceProvider;
use filmcraft_render::remix::{Remix, is_remixed};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, bad, has_seq, u64_p};
use crate::remix::selected_audio;
use crate::{EngineError, Result, Session};

const ID: &str = "markers.detectBeats";
/// Rate the clip is analysed at.
const RATE: u32 = 48_000;
/// Silence read before the clip, so an attack on its first sample counts as one.
const LEAD_IN: i64 = RATE as i64 / 2;

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: ID,
        label: "Detect Audio Beats",
        menu: &["Markers"],
        shortcut: None,
        params: r#"{"clip":id?}"#,
        enabled: |s| {
            has_seq(s)?;
            selected_audio(s).map(|_| ()).ok_or_else(|| "select an audio clip".into())
        },
        run: detect,
        journal: true,
        named: NamedKeys::NONE,
    }]
}

fn detect(s: &mut Session, p: &Value) -> Result<Value> {
    let clip = u64_p(p, "clip").map(ClipId).or_else(|| selected_audio(s)).ok_or_else(|| bad(ID, "select an audio clip or pass `clip`"))?;
    let item = audio_clip(s, clip)?;
    // Reversed attacks are hard to hear as beats: a reversed clip is analysed forwards and its beats are mirrored.
    let (sound, start) = clip_sound(s, &TrackItem { reverse: false, ..item.clone() })?;
    let analysis = dsp::analyze(&[&sound[0], &sound[1]], RATE).map_err(|e| bad(ID, no_beats_reason(e)))?;
    let mono: Vec<f32> = sound[0].iter().zip(&sound[1]).map(|(l, r)| (l + r) / 2.0).collect();
    let beats = beats_on_the_bass(&mono, RATE, &analysis.beats);
    let attack = |beat: &i64| Tick::from_units(start + beat + dsp::beat_lead(RATE), i64::from(RATE));
    let mirrored = plays_backwards(&item);
    let played = |at: Tick| if mirrored { item.start + (item.end() - at) } else { at };
    let markers = add_markers(s, frames_in_clip(beats.iter().map(attack).map(played), &item, s.sequence_rate()))?;
    Ok(json!({"clip": clip.0, "bpm": analysis.bpm, "count": markers.len(), "markers": markers}))
}

/// Reverse does not apply to a remixed clip.
fn plays_backwards(item: &TrackItem) -> bool {
    item.reverse && !is_remixed(item)
}

/// The audio clip `clip` of the active sequence.
fn audio_clip(s: &Session, clip: ClipId) -> Result<TrackItem> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (track, item) = seq.find_item(clip).ok_or_else(|| bad(ID, "no such clip"))?;
    if seq.track(track).is_none_or(|t| t.kind != TrackKind::Audio) {
        return Err(bad(ID, "beats are detected in audio clips"));
    }
    match s.project.resolve_media(item.item) {
        Some((_, media, _)) if media.info.has_audio() => Ok(item.clone()),
        _ => Err(bad(ID, "beats are detected in clips of audio media, not in nested sequences")),
    }
}

/// The stereo sound `item` plays at [`RATE`], from up to [`LEAD_IN`] before its start, and the timeline sample it begins at.
fn clip_sound(s: &Session, item: &TrackItem) -> Result<([Vec<f32>; 2], i64)> {
    let clip_start = item.start.to_units_floor(i64::from(RATE));
    let end = item.end().to_units_floor(i64::from(RATE));
    let room = i64::from(RATE) * dsp::MAX_ANALYSIS_SECONDS as i64 - (end - clip_start);
    if room < 0 {
        return Err(bad(ID, no_beats_reason(RemixError::TooLong)));
    }
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    check_readable(&provider, item)?;
    let start = clip_start - LEAD_IN.min(room);
    let mut sound = [Vec::new(), Vec::new()];
    for (at, frames) in blocks(start, end) {
        let block = filmcraft_render::audio::clip_signal(item, at, frames, RATE, &provider).ok_or_else(|| bad(ID, "the clip's media is offline"))?;
        for (channel, samples) in sound.iter_mut().zip(block) {
            channel.extend(samples);
        }
    }
    Ok((sound, start))
}

/// Fails when any of the media `item` plays can't be read: the mixer plays silence there, which would pass for music
/// without a beat.
fn check_readable(provider: &dyn SourceProvider, item: &TrackItem) -> Result<()> {
    let source = provider.source(item.item).filter(|source| !source.is_offline_slate()).ok_or_else(|| bad(ID, "the clip's media is offline"))?;
    let source_out = Remix::of(item).map_or_else(|| item.source_out(), |remix| item.source_in + remix.original);
    for (at, frames) in blocks(item.source_in.to_units_floor(i64::from(RATE)), source_out.to_units_floor(i64::from(RATE))) {
        source.audio_stream(item.audio_stream, at, frames, RATE).map_err(|e| bad(ID, format!("cannot read the clip's audio: {e}")))?;
    }
    Ok(())
}

/// The samples from `start` to `end` in blocks of a second: where each begins, and its length.
fn blocks(start: i64, end: i64) -> impl Iterator<Item = (i64, usize)> {
    let second = i64::from(RATE);
    (start..end).step_by(RATE as usize).map(move |at| (at, second.min(end - at) as usize))
}

fn no_beats_reason(e: RemixError) -> String {
    match e {
        RemixError::NoBeat => "no steady beat found in this clip".into(),
        RemixError::TooShort => "the clip is too short to find its beat: use one of at least 10 beats".into(),
        RemixError::TooLong => format!("the clip is too long: beats are detected in clips of up to {} minutes", dsp::MAX_ANALYSIS_SECONDS / 60),
        e => e.to_string(),
    }
}

/// The frames of `item` nearest to the `beats` it plays, each once.
fn frames_in_clip(beats: impl Iterator<Item = Tick>, item: &TrackItem, rate: FrameRate) -> Vec<Tick> {
    let first = first_frame(item, rate);
    let mut frames: Vec<Tick> = beats.map(|t| rate.snap_nearest(t).max(first)).filter(|t| *t < item.end()).collect();
    frames.sort();
    frames.dedup();
    frames
}

/// The first frame boundary inside `item`, which can start between two frames.
fn first_frame(item: &TrackItem, rate: FrameRate) -> Tick {
    let frame = rate.snap(item.start);
    if frame < item.start { rate.snap(frame + rate.frame_duration() + rate.frame_duration() / 2) } else { frame }
}

/// Adds a marker named "Beat N" at each of `frames` that has no marker yet, in one undo step.
fn add_markers(s: &mut Session, mut frames: Vec<Tick>) -> Result<Vec<u64>> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let rate = seq.settings.frame_rate;
    let marked: HashSet<Tick> = seq.markers.iter().map(|m| rate.snap_nearest(m.start)).collect();
    frames.retain(|t| !marked.contains(t));
    if frames.is_empty() {
        return Ok(Vec::new());
    }
    let last = last_beat_number(&seq.markers);
    s.edit_sequence("Detect Audio Beats", |q, ids, _| {
        let mut added = Vec::with_capacity(frames.len());
        for (number, start) in (last + 1..).zip(frames) {
            let id = MarkerId(ids.alloc());
            q.markers.push(beat_marker(id, start, number));
            added.push(id.0);
        }
        q.markers.sort_by_key(|m| m.start);
        Ok(added)
    })
}

/// The highest N of the markers named "Beat N", 0 without one.
fn last_beat_number(markers: &[Marker]) -> u64 {
    markers.iter().filter_map(|m| m.name.strip_prefix("Beat ")?.parse::<u32>().ok()).max().unwrap_or(0).into()
}

fn beat_marker(id: MarkerId, start: Tick, number: u64) -> Marker {
    Marker {
        url: String::new(),
        author: String::new(),
        custom_color: None,
        id,
        start,
        duration: Tick::ZERO,
        name: format!("Beat {number}"),
        comment: String::new(),
        kind: MarkerKind::Comment,
        color: Label::Green,
    }
}
