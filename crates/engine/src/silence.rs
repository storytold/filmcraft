//! Audio-based silence removal, independent of transcription.
//! Detection is read-only; applying cuts is a single undoable timeline edit.

use crate::commands::{CommandSpec, bad, has_seq};
use crate::{EngineError, Result, Session};
use filmcraft_audio_dsp::silence::detect_silence;
use filmcraft_project::{Sequence, TrackId};
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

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
    if let Some(v) = p.get("usePreview") {
        if v.as_bool() != Some(true) || preview {
            return Err(bad("audio.removeSilence", "usePreview requires true and preview=false"));
        }
        let mut pending = take_preview(s, p)?;
        let Some(ranges) = pending.ready()?.map(<[TimeRange]>::to_vec) else {
            // Still analyzing: keep the preview and its worker, so the caller can poll and apply later.
            s.silence_preview = Some(pending);
            return Err(bad("audio.removeSilence", "silence preview is not ready"));
        };
        return apply(s, ranges);
    }
    let analysis = SilenceAnalysis::new(s)?;
    let settings = analysis.settings(p)?;
    let merged = analysis.detect(&settings, &AtomicBool::new(false))?;
    if preview {
        return Ok(preview_result(&merged));
    }
    apply(s, merged)
}

/// The settings an analysis runs with: checked, with defaults filled in and the audio track resolved,
/// so parameters that are written differently but mean the same compare equal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SilenceSettings {
    track: TrackId,
    threshold: f64,
    minimum: f64,
    padding: f64,
}

/// Immutable inputs for audio analysis, safe to move to a background worker.
#[derive(Clone)]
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

    fn sequence(&self) -> Result<&Sequence> {
        self.project.sequence(self.sequence).ok_or_else(|| EngineError::Other("no active sequence".into()))
    }

    /// Check and normalize a command's parameters against the captured sequence.
    pub fn settings(&self, p: &Value) -> Result<SilenceSettings> {
        let threshold = setting(p, "thresholdDb", -40.0)?;
        let minimum = setting(p, "minSeconds", 0.7)?;
        let padding = setting(p, "paddingSeconds", 0.12)?;
        if !(-120.0..=0.0).contains(&threshold) || !(0.0..=60.0).contains(&minimum) || !(0.0..=10.0).contains(&padding) {
            return Err(bad("audio.removeSilence", "thresholdDb must be -120..0, minSeconds 0..60, paddingSeconds 0..10"));
        }
        let q = self.sequence()?;
        let track = if let Some(value) = p.get("track") {
            let id = value.as_str().and_then(|v| v.parse::<u64>().ok()).or_else(|| value.as_u64());
            q.audio_tracks.iter().find(|t| Some(t.id.0) == id).ok_or_else(|| bad("audio.removeSilence", "choose an existing audio track"))?
        } else {
            let mut tracks = q.audio_tracks.iter().filter(|t| !t.muted && t.items.iter().any(|c| c.enabled));
            let track = tracks.next().ok_or_else(|| bad("audio.removeSilence", "no unmuted audio track with enabled clips"))?;
            if tracks.next().is_some() {
                return Err(bad("audio.removeSilence", "choose one audio track to analyze"));
            }
            track
        };
        Ok(SilenceSettings { track: track.id, threshold, minimum, padding })
    }

    /// Detect cut ranges without modifying the live session; cancellation is checked between reads.
    pub fn detect(&self, settings: &SilenceSettings, cancel: &AtomicBool) -> Result<Vec<TimeRange>> {
        let SilenceSettings { track, threshold, minimum, padding } = *settings;
        let q = self.sequence()?;
        let rate = q.settings.frame_rate;
        if q.all_tracks().any(|t| t.locked) {
            return Err(EngineError::Other("unlock all timeline tracks before ripple-deleting silence".into()));
        }
        let track = q.audio_tracks.iter().find(|t| t.id == track).ok_or_else(|| bad("audio.removeSilence", "choose an existing audio track"))?;
        if track.muted {
            return Err(EngineError::Other(format!("Audio track {} is muted; unmute it or choose another track", track.name)));
        }
        if track.items.iter().any(|c| c.enabled && (c.speed != 1.0 || c.reverse)) {
            return Err(EngineError::Other(format!(
                "Audio track {} contains speed-changed or reversed clips; restore normal playback or choose another track",
                track.name
            )));
        }
        let width = filmcraft_render::mixer::width_of(track.channels);
        let clips: Vec<_> = track.items.iter().filter(|c| c.enabled && c.speed == 1.0 && !c.reverse).map(|c| (c.clone(), width)).collect();
        if clips.is_empty() {
            return Err(EngineError::Other(format!("Audio track {} has no enabled clips; choose another track", track.name)));
        }
        if clips.iter().any(|(clip, _)| filmcraft_render::remix::is_remixed(clip)) {
            return Err(EngineError::Other(format!("Audio track {} contains remixed clips; revert Remix or choose another track", track.name)));
        }
        let mut ranges = Vec::new();
        for (clip, width) in &clips {
            check_cancel(cancel)?;
            let source = self.media.analysis_source(&self.project, clip.item, &*self.services).map_err(|e| {
                EngineError::Other(format!(
                    "Cannot analyze clip '{}' on audio track '{}': {e}. Check that the original media is available and linked.",
                    clip.name, track.name
                ))
            })?;
            let sr = source
                .info()
                .audio_streams
                .get(clip.audio_stream)
                .map(|stream| stream.sample_rate)
                .filter(|&rate| rate > 0)
                .ok_or_else(|| EngineError::Other(format!("Clip '{}' on audio track '{}' has no readable audio stream", clip.name, track.name)))?;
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
        finish -= rate.frame_duration();
    }
    let exact = clip_start + Tick::from_units(a as i64, i64::from(sr));
    if start < exact {
        start += rate.frame_duration();
    }
    if finish > start {
        ranges.push(TimeRange::from_bounds(start, finish));
    }
}

/// A preview owns a cancellation flag and only stores ranges from the captured project.
pub(crate) struct PendingPreview {
    analysis: SilenceAnalysis,
    epoch: u64,
    revision: u64,
    settings: SilenceSettings,
    cancel: Arc<AtomicBool>,
    receiver: mpsc::Receiver<std::result::Result<Vec<TimeRange>, String>>,
    ranges: Option<Vec<TimeRange>>,
}

impl Drop for PendingPreview {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl PendingPreview {
    fn current(&self, s: &Session, settings: &SilenceSettings) -> bool {
        self.epoch == s.document_epoch
            && self.revision == s.revision
            && Some(self.analysis.sequence) == s.state.active_sequence
            && Arc::ptr_eq(&self.analysis.project, &s.project)
            && self.settings == *settings
    }

    /// The detected ranges, or None while the worker is still analyzing.
    fn ready(&mut self) -> Result<Option<&[TimeRange]>> {
        if self.ranges.is_none() {
            match self.receiver.try_recv() {
                Ok(Ok(ranges)) => self.ranges = Some(ranges),
                Ok(Err(e)) => return Err(EngineError::Other(e)),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => return Err(EngineError::Other("silence analysis did not complete".into())),
            }
        }
        Ok(self.ranges.as_deref())
    }
}

/// Take the session's preview if it was made for these parameters and the project as it is now. Invalid
/// parameters are refused and leave the preview in place; a stale preview is dropped.
fn take_preview(s: &mut Session, p: &Value) -> Result<PendingPreview> {
    let pending = s.silence_preview.as_ref().ok_or_else(|| bad("audio.removeSilence", "preview cuts first"))?;
    let settings = pending.analysis.settings(p)?;
    s.silence_preview
        .take()
        .filter(|pending| pending.current(s, &settings))
        .ok_or_else(|| bad("audio.removeSilence", "silence preview is stale; preview cuts again"))
}

fn start_preview(s: &mut Session, p: &Value) -> Result<Value> {
    if cfg!(target_arch = "wasm32") {
        return Err(bad("audio.removeSilence", "background silence preview is not supported in the browser"));
    }
    s.silence_preview = None;
    let analysis = SilenceAnalysis::new(s)?;
    let settings = analysis.settings(p)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let (worker, worker_cancel) = (analysis.clone(), cancel.clone());
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("filmcraft-silence".into())
        .spawn(move || {
            let result = worker.detect(&settings, &worker_cancel).map_err(|e| e.to_string());
            let _ = sender.send(result);
        })
        .map_err(|e| EngineError::Other(e.to_string()))?;
    s.silence_preview = Some(PendingPreview { analysis, epoch: s.document_epoch, revision: s.revision, settings, cancel, receiver, ranges: None });
    Ok(json!({"pending": true}))
}

fn poll_preview(s: &mut Session, p: &Value) -> Result<Value> {
    let mut pending = take_preview(s, p)?;
    let result = pending.ready()?.map_or_else(|| json!({"pending": true}), preview_result);
    s.silence_preview = Some(pending);
    Ok(result)
}

fn cancel_preview(s: &mut Session, _: &Value) -> Result<Value> {
    s.silence_preview = None;
    Ok(json!({"cancelled": true}))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "audio.removeSilence",
            label: "Remove Silence…",
            menu: &["Sequence", "Audio"],
            shortcut: None,
            params: r#"{"track":id?,"thresholdDb":-40?,"minSeconds":0.7?,"paddingSeconds":0.12?,"preview":true?,"usePreview":true?}"#,
            enabled: has_seq,
            run,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "audio.silencePreviewStart",
            label: "Analyze Silence",
            menu: &[],
            shortcut: None,
            params: r#"{"track":id?,"thresholdDb":-40?,"minSeconds":0.7?,"paddingSeconds":0.12?}"#,
            enabled: has_seq,
            run: start_preview,
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "audio.silencePreviewPoll",
            label: "Silence Preview Status",
            menu: &[],
            shortcut: None,
            params: r#"{"track":id?,"thresholdDb":-40?,"minSeconds":0.7?,"paddingSeconds":0.12?}"#,
            enabled: |_| Ok(()),
            run: poll_preview,
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "audio.silencePreviewCancel",
            label: "Cancel Silence Preview",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: |_| Ok(()),
            run: cancel_preview,
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session whose preview is still being analyzed: the test plays the worker through the sender.
    fn analyzing() -> (Session, mpsc::Sender<std::result::Result<Vec<TimeRange>, String>>, Arc<AtomicBool>, Value) {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"video": 1, "audio": 1})).unwrap();
        let track = s.active_sequence().unwrap().audio_tracks[0].id.0;
        let p = json!({"track": track, "preview": false, "usePreview": true});
        let analysis = SilenceAnalysis::new(&s).unwrap();
        let settings = analysis.settings(&p).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        s.silence_preview =
            Some(PendingPreview { analysis, epoch: s.document_epoch, revision: s.revision, settings, cancel: cancel.clone(), receiver, ranges: None });
        (s, sender, cancel, p)
    }

    #[test]
    fn applying_before_the_preview_is_ready_keeps_it() {
        let (mut s, worker, cancelled, p) = analyzing();
        assert!(run(&mut s, &p).is_err(), "nothing to apply yet");
        let invalid = json!({"track": p["track"], "thresholdDb": 5, "preview": false, "usePreview": true});
        assert!(run(&mut s, &invalid).is_err());
        assert!(!cancelled.load(Ordering::Relaxed), "the worker goes on");

        worker.send(Ok(vec![TimeRange::new(Tick::ZERO, Tick::from_units(1, 1))])).unwrap();
        assert_eq!(run(&mut s, &p).unwrap()["removed"], 1, "the same preview applies once it is ready");
        assert!(run(&mut s, &p).is_err(), "and only once");
    }

    #[test]
    fn an_edit_makes_the_preview_stale_and_stops_its_worker() {
        let (mut s, _worker, cancelled, p) = analyzing();
        s.execute("markers.add", json!({})).unwrap();
        assert!(run(&mut s, &p).is_err());
        assert!(cancelled.load(Ordering::Relaxed));
    }
}
