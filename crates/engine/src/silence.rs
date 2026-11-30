//! Audio-based silence removal, independent of transcription.
//! Detection is read-only; applying cuts is a single undoable timeline edit.

use crate::commands::{CommandSpec, bad, has_seq};
use crate::{EngineError, Result, Session};
use filmcraft_audio_dsp::silence::detect_silence;
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

fn setting(p: &Value, name: &str, default: f64) -> Result<f64> {
    let value = match p.get(name) {
        None => default,
        Some(v) => v.as_f64().ok_or_else(|| bad("audio.removeSilence", format!("{name} must be a number")))?,
    };
    if !value.is_finite() {
        return Err(bad("audio.removeSilence", format!("{name} must be finite")));
    }
    Ok(value)
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let preview = match p.get("preview") {
        None => true,
        Some(v) => v.as_bool().ok_or_else(|| bad("audio.removeSilence", "preview must be a boolean"))?,
    };
    let analysis = SilenceAnalysis::new(s)?;
    let merged = analysis.detect(p, &AtomicBool::new(false))?;
    if preview {
        return Ok(preview_result(&merged));
    }
    apply(s, merged)
}

/// Immutable inputs for audio analysis, safe to move to a background worker.
pub struct SilenceAnalysis {
    project: Arc<filmcraft_project::Project>,
    sequence: filmcraft_project::ItemId,
    media: Arc<crate::media_pool::MediaPool>,
    services: Arc<dyn crate::Services>,
}

impl SilenceAnalysis {
    /// Capture the active sequence without opening media or decoding samples.
    pub fn new(s: &Session) -> Result<Self> {
        let sequence = s.state.active_sequence.ok_or_else(|| EngineError::Other("no active sequence".into()))?;
        Ok(Self { project: s.project.clone(), sequence, media: s.media.clone(), services: s.services.clone() })
    }

    /// Detect cut ranges without modifying the live session; cancellation is checked between reads.
    pub fn detect(&self, p: &Value, cancel: &AtomicBool) -> Result<Vec<TimeRange>> {
        let threshold = setting(p, "thresholdDb", -40.0)?;
        let minimum = setting(p, "minSeconds", 0.7)?;
        let padding = setting(p, "paddingSeconds", 0.12)?;
        if !(-120.0..=0.0).contains(&threshold) || !(0.0..=60.0).contains(&minimum) || !(0.0..=10.0).contains(&padding) {
            return Err(bad("audio.removeSilence", "thresholdDb must be -120..0, minSeconds 0..60, paddingSeconds 0..10"));
        }
        let q = self.project.sequence(self.sequence).ok_or_else(|| EngineError::Other("no active sequence".into()))?;
        let rate = q.settings.frame_rate;
        if q.all_tracks().any(|t| t.locked) {
            return Err(EngineError::Other("unlock all timeline tracks before ripple-deleting silence".into()));
        }
        if q.audio_tracks.iter().filter(|t| !t.muted).filter(|t| t.items.iter().any(|c| c.enabled)).count() > 1 {
            return Err(EngineError::Other("silence detection currently supports one active audio track; mute or remove other audio tracks before editing".into()));
        }
        if q.audio_tracks.iter().filter(|t| !t.muted).flat_map(|t| t.items.iter()).any(|c| c.enabled && (c.speed != 1.0 || c.reverse)) {
            return Err(EngineError::Other("speed-changed or reversed audio clips are not supported for silence detection".into()));
        }
        let clips: Vec<_> = q.audio_tracks.iter().filter(|t| !t.muted).flat_map(|t| t.items.iter().filter(|c| c.enabled && c.speed == 1.0 && !c.reverse).map(move |c| (c.clone(), filmcraft_render::mixer::width_of(t.channels)))).collect();
        if clips.is_empty() {
            return Err(EngineError::Other("no eligible audio clips in the sequence".into()));
        }
        if clips.iter().any(|(clip, _)| filmcraft_render::remix::is_remixed(clip)) {
            return Err(EngineError::Other("remixed audio clips are not supported for silence detection".into()));
        }
        let mut ranges = Vec::new();
        for (clip, width) in &clips {
            check_cancel(cancel)?;
            let source = self.media.analysis_source(&self.project, clip.item, &*self.services).map_err(|e| EngineError::Other(format!("cannot open audio for silence analysis: {e}")))?;
            let sr = source.info().audio_streams.get(clip.audio_stream).map(|stream| stream.sample_rate)
                .filter(|&rate| rate > 0).ok_or_else(|| EngineError::Other("audio stream has no valid sample rate".into()))?;
            let frames = clip.duration.to_units_floor(i64::from(sr)).max(0) as usize;
            let offset = clip.source_in.to_units_floor(i64::from(sr));
            // Chunk reads to keep decoding memory bounded for long recordings.
            // Carry silence runs across adjacent chunk boundaries.
            let mut quiet_start: Option<usize> = None;
            let mut frame = 0_usize;
            let limit = (minimum * f64::from(sr)).ceil() as usize;
            let pad = (padding * f64::from(sr)).ceil() as usize;
            let settings = CutSettings { minimum: limit, padding: pad, sr, rate };
            while frame < frames {
                check_cancel(cancel)?;
                let count = (frames - frame).min((sr as usize).saturating_mul(10).min(480_000));
                let start = offset.saturating_add(i64::try_from(frame).unwrap_or(i64::MAX));
                let audio = source.audio_stream(clip.audio_stream, start, count, sr).map_err(|e| EngineError::Other(format!("cannot decode audio: {e}")))?;
                if audio.channels.is_empty() || audio.channels.iter().any(|ch| ch.len() < count) {
                    return Err(EngineError::Other("decoded audio has missing samples".into()));
                }
                // Use the same channel selection as playback, including surround fold-down.
                let selected = filmcraft_render::audio::played_channels(clip, audio.channels.len(), *width);
                let channel_count = selected.len();
                if channel_count == 0 {
                    return Err(EngineError::Other("audio clip has no playable channels".into()));
                }
                let mut interleaved = Vec::with_capacity(count * channel_count);
                for i in 0..count {
                    for &index in &selected {
                        let channel = audio.channels.get(index).ok_or_else(|| EngineError::Other("decoded audio has missing channels".into()))?;
                        interleaved.push(*channel.get(i).ok_or_else(|| EngineError::Other("decoded audio has missing samples".into()))?);
                    }
                }
                // Compute each chunk's active/silent transitions with the same threshold.
                let segments = detect_silence(&interleaved, channel_count, sr, threshold as f32, 0.0, 0.0);
                let mut cursor = 0;
                for segment in segments {
                    let begin = frame + segment.start;
                    let end = frame + segment.end;
                    if segment.start > cursor
                        && let Some(a) = quiet_start.take()
                    {
                        push_cut(&mut ranges, clip.start, a, frame + cursor, &settings);
                    }
                    if quiet_start.is_none() {
                        quiet_start = Some(begin);
                    }
                    cursor = segment.end;
                    if cursor < count
                        && let Some(a) = quiet_start.take()
                    {
                        push_cut(&mut ranges, clip.start, a, end, &settings);
                    }
                }
                if cursor < count
                    && let Some(a) = quiet_start.take()
                {
                    push_cut(&mut ranges, clip.start, a, frame + cursor, &settings);
                }
                frame += count;
            }
            if let Some(a) = quiet_start {
                push_cut(&mut ranges, clip.start, a, frames, &settings);
            }
        }
        ranges.sort_by_key(|r| r.start);
        // Multiple audio tracks may describe the same silent interval. Merge overlaps.
        let mut merged: Vec<TimeRange> = Vec::new();
        for r in ranges {
            if let Some(last) = merged.last_mut()
                && r.start <= last.end()
            {
                *last = TimeRange::from_bounds(last.start, last.end().max(r.end()));
            } else {
                merged.push(r);
            }
        }
        check_cancel(cancel)?;
        Ok(merged)
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(EngineError::Other("silence analysis cancelled".into()));
    }
    Ok(())
}

/// Summarize detected ranges without editing the timeline.
pub fn preview_result(merged: &[TimeRange]) -> Value {
    let seconds: f64 = merged.iter().map(|r| r.duration.seconds()).sum();
    json!({"preview": true, "removed": merged.len(), "seconds": seconds,
        "ranges": merged.iter().map(|r| json!({"start": r.start.0, "duration": r.duration.0})).collect::<Vec<_>>()})
}

fn apply(s: &mut Session, merged: Vec<TimeRange>) -> Result<Value> {
    let count = merged.len();
    if count == 0 {
        return Ok(json!({"preview": false, "removed": 0, "seconds": 0.0}));
    }
    let ticks = s.edit_sequence("Remove Silence", |q, ctx, st| {
        if st.ripple_sequence_markers {
            for r in merged.iter().rev() {
                crate::sequence_tools::ripple_markers(&mut q.markers, r.end(), -r.duration);
            }
        }
        Ok(filmcraft_edit::transcript::ripple_delete_ranges(q, merged, ctx))
    })?;
    Ok(json!({"preview": false, "removed": count, "seconds": ticks.seconds()}))
}

struct CutSettings {
    minimum: usize,
    padding: usize,
    sr: u32,
    rate: filmcraft_time::FrameRate,
}

fn push_cut(ranges: &mut Vec<TimeRange>, clip_start: Tick, begin: usize, end: usize, settings: &CutSettings) {
    let CutSettings { minimum, padding, sr, rate } = *settings;
    if end.saturating_sub(begin) < minimum {
        return;
    }
    let a = begin.saturating_add(padding);
    let b = end.saturating_sub(padding);
    if a >= b {
        return;
    }
    let mut start = rate.snap(clip_start + Tick::from_units(a as i64, i64::from(sr)));
    let exact_end = clip_start + Tick::from_units(b as i64, i64::from(sr));
    let mut finish = rate.snap(exact_end);
    if finish > exact_end {
        finish = finish - rate.frame_duration();
    }
    let exact = clip_start + Tick::from_units(a as i64, i64::from(sr));
    if start < exact {
        start += rate.frame_duration();
    }
    if finish > start {
        ranges.push(TimeRange::from_bounds(start, finish));
    }
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: "audio.removeSilence",
        label: "Remove Silence…",
        menu: &["Sequence", "Audio"],
        shortcut: None,
        params: r#"{"thresholdDb":-40?,"minSeconds":0.7?,"paddingSeconds":0.12?,"preview":true?}"#,
        enabled: has_seq,
        run,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    }]
}
