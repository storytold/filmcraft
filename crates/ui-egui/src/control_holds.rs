//! Capture overrides, applied by `ui.set` and discarded with the session.
//!
//! `meters: {hold: {strip: [[level, peak], ...]}, loudness?: {m, s, i, tp}}`,
//! `playback: {hold?, frame?, recording?}`, `voiceover: {hold: {phase, seconds?, track}}`,
//! `sourceWaveform: "pending"`, `renderBar: [{start, end, state}]`,
//! `ttsHold: {download: fraction} | {synthesizing: true}`, `holdPerf: {fps, queued}`,
//! `speechAvailable: bool`, `projectName: string`, `prefsSetError: string`,
//! `aboutCredits: "empty"`, `colorPanel: "offered" | "fail" | "none"`,
//! `recoveryCandidates: [{projectName, projectPath?, savedUnix?, cleanExit?}]`,
//! `audio: {simulate: "noDevice" | "fallback" | null, device?}` and `updater`
//! hold the corresponding state. Null clears a hold, except `colorPanel`, where it
//! leaves the source unchanged. `log: {level, source, message, count?}` adds events.
//! `ui.debug.job` holds a job, and `ui.fileDrag` injects a held file hover.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use craft::ui::runtime::egui::injected::Released;
use craft::ui::runtime::windows::WindowHost;
use egui::ViewportId;
use filmcraft_engine::export::Report;
use filmcraft_engine::export_tools::QueueStatus;
use filmcraft_engine::previews::{BarSpan, BarState};
use filmcraft_engine::{Job, JobKind};
use filmcraft_project::TrackId;
use filmcraft_time::Tick;
use serde_json::Value;

use crate::FilmcraftApp;
use crate::panels::tts::Pending;
use crate::widgets::color_picker::ColorPanelSource;

/// Held loudness readings in LUFS and dBTP.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Loudness {
    /// Momentary loudness.
    pub momentary: f64,
    /// Short-term loudness.
    pub short_term: f64,
    /// Integrated loudness.
    pub integrated: f64,
    /// True peak.
    pub true_peak: f64,
}

/// Held strip levels and loudness.
#[derive(Clone, Debug, Default)]
pub struct MeterHold {
    /// Strip id to `[level, peak]` per channel in dBFS.
    pub levels: HashMap<u64, Vec<[f32; 2]>>,
    /// Held loudness readings.
    pub loudness: Option<Loudness>,
}

/// Held voice-over phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Countdown with seconds remaining.
    Countdown(u32),
    /// Recording a take.
    Recording,
    /// Playing the post-roll.
    Postroll,
}

/// Held voice-over phase and destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceOverHold {
    /// Recording phase.
    pub phase: Phase,
    /// Destination track.
    pub track: TrackId,
}

/// Held playback state.
#[derive(Clone, Debug, Default)]
pub struct PlaybackHold {
    /// Whether multi-camera recording is shown as active.
    pub recording: bool,
}

/// Session-local capture overrides.
#[derive(Clone, Debug, Default)]
pub struct CaptureHolds {
    /// Held strip meters.
    pub meters: Option<MeterHold>,
    /// Held voice-over state.
    pub voiceover: Option<VoiceOverHold>,
    /// Held frames per second and queued count.
    pub perf: Option<(f32, usize)>,
    /// Override for speech availability.
    pub speech_available: Option<bool>,
    /// Header title override.
    pub title_override: Option<String>,
    /// Error reported when saving preferences.
    pub prefs_set_error: Option<String>,
    /// Show an empty credits list.
    pub credits_empty: bool,
    /// Held playback state.
    pub playback: Option<PlaybackHold>,
    /// Show a pending source waveform.
    pub source_waveform_pending: bool,
    /// Held render-bar spans.
    pub render_bar: Option<Vec<BarSpan>>,
    /// The ids of the stand-in jobs `ui.debug.job` holds: only these does it replace or clear.
    pub debug_jobs: std::collections::BTreeSet<u64>,
    /// The id `ttsHold` gave its stand-in voice download: a new job's id when it was held (as the synthesis's is), so a
    /// real job started meanwhile never shares one.
    pub tts_download_job: Option<u64>,
    /// The id `ttsHold` gave its stand-in speech synthesis.
    pub tts_synth_job: Option<u64>,
}

impl FilmcraftApp {
    /// Whether the program monitor shows playback.
    pub(crate) fn program_playing(&self) -> bool {
        self.playback.playing || self.holds.playback.is_some()
    }

    /// Whether multi-camera recording is shown as active.
    pub(crate) fn multicam_recording(&self) -> bool {
        self.holds.playback.as_ref().map_or_else(|| self.session.mcrec.active(), |hold| hold.recording)
    }

    /// Whether the voice-over panel shows a recording.
    pub(crate) fn voiceover_shown_recording(&self) -> bool {
        self.session.voiceover.recording() || self.holds.voiceover.is_some()
    }
}

/// One checked hold key's change, applied once every key of the request is checked.
pub(crate) type Apply = Box<dyn FnOnce(&mut FilmcraftApp)>;

/// Applies the capture keys in a `ui.set` request. Every key is checked before any is applied, so a request that one
/// key refuses applies no hold.
pub fn set(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    let mut plan: Vec<Apply> = Vec::new();
    if let Some(v) = p.get("meters") {
        plan.push(check_meters(app, v)?);
    }
    if let Some(v) = p.get("playback") {
        plan.push(check_playback(app, v)?);
    }
    if let Some(v) = p.get("voiceover") {
        plan.push(check_voiceover(app, v)?);
    }
    if let Some(v) = p.get("sourceWaveform") {
        let pending = match v {
            Value::Null => false,
            Value::String(s) if s == "pending" => true,
            _ => return Err("`sourceWaveform` must be \"pending\" or null".into()),
        };
        plan.push(Box::new(move |app| app.holds.source_waveform_pending = pending));
    }
    if let Some(v) = p.get("renderBar") {
        plan.push(check_render_bar(v)?);
    }
    if let Some(v) = p.get("ttsHold") {
        plan.push(check_tts_hold(app, v)?);
    }
    if let Some(v) = p.get("holdPerf") {
        let perf = if v.is_null() {
            None
        } else {
            let fps = v.get("fps").and_then(Value::as_f64).ok_or("`holdPerf` needs numeric fps and integer queued")?;
            let queued =
                v.get("queued").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).ok_or("`holdPerf` needs numeric fps and integer queued")?;
            Some((fps as f32, queued))
        };
        plan.push(Box::new(move |app| app.holds.perf = perf));
    }
    if let Some(v) = p.get("speechAvailable") {
        let available = match v {
            Value::Null => None,
            Value::Bool(b) => Some(*b),
            _ => return Err("`speechAvailable` must be a boolean or null".into()),
        };
        plan.push(Box::new(move |app| app.holds.speech_available = available));
    }
    if let Some(v) = p.get("projectName") {
        let name = optional_string(v, "projectName")?;
        plan.push(Box::new(move |app| app.holds.title_override = name));
    }
    if let Some(v) = p.get("prefsSetError") {
        let error = optional_string(v, "prefsSetError")?;
        plan.push(Box::new(move |app| app.holds.prefs_set_error = error));
    }
    if let Some(v) = p.get("aboutCredits") {
        let empty = match v {
            Value::Null => false,
            Value::String(s) if s == "empty" => true,
            _ => return Err("`aboutCredits` must be \"empty\" or null".into()),
        };
        plan.push(Box::new(move |app| app.holds.credits_empty = empty));
    }
    if let Some(v) = p.get("log") {
        plan.push(check_log(v)?);
    }
    let audio = p.get("audio").map(|v| check_audio(app, v)).transpose()?;
    if let Some(v) = p.get("colorPanel") {
        plan.push(check_color_panel(v)?);
    }
    if let Some(v) = p.get("recoveryCandidates") {
        plan.push(check_recovery_candidates(app, v)?);
    }
    if let Some(v) = p.get("updater") {
        plan.push(crate::updates_ui::check_status(v)?);
    }
    // Whether the output keeps a stand-in note shows only once it is asked to: ask before anything else changes.
    if let Some(audio) = audio {
        apply_audio(app, audio)?;
    }
    for apply in plan {
        apply(app);
    }
    Ok(())
}

fn optional_string(v: &Value, key: &str) -> Result<Option<String>, String> {
    if v.is_null() { Ok(None) } else { v.as_str().map(|s| Some(s.to_owned())).ok_or_else(|| format!("`{key}` must be a string or null")) }
}

fn number(v: &Value, key: &str, context: &str) -> Result<f64, String> {
    v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite()).ok_or_else(|| format!("`{context}.{key}` must be a number"))
}

/// Holds strip meters and loudness from a `meters` request.
pub fn set_meters(app: &mut FilmcraftApp, v: &Value) -> Result<(), String> {
    check_meters(app, v)?(app);
    Ok(())
}

fn check_meters(app: &FilmcraftApp, v: &Value) -> Result<Apply, String> {
    if v.is_null() {
        return Ok(Box::new(release_meters));
    }
    if !v.is_object() {
        return Err("`meters` must be an object or null".into());
    }
    let mut hold = MeterHold::default();
    if let Some(strips) = v.get("hold") {
        let strips = strips.as_object().ok_or("`meters.hold` must be an object")?;
        let seq = app.session.active_sequence().ok_or("`meters`: no active sequence")?;
        for (name, channels) in strips {
            let id = filmcraft_engine::mixer::strip_ref(seq, &Value::String(name.clone())).ok_or_else(|| format!("`meters.hold`: no strip `{name}`"))?;
            let channels = channels.as_array().ok_or_else(|| format!("`meters.hold.{name}` must be a list of pairs"))?;
            let mut levels = Vec::with_capacity(channels.len());
            for channel in channels {
                let pair = channel.as_array().filter(|a| a.len() == 2).ok_or_else(|| format!("`meters.hold.{name}` needs [level, peak] pairs"))?;
                let (Some(level), Some(peak)) = (pair[0].as_f64(), pair[1].as_f64()) else {
                    return Err(format!("`meters.hold.{name}` levels must be numbers"));
                };
                levels.push([level as f32, peak as f32]);
            }
            hold.levels.insert(id.0, levels);
        }
    }
    if let Some(l) = v.get("loudness") {
        hold.loudness = Some(Loudness {
            momentary: number(l, "m", "meters.loudness")?,
            short_term: number(l, "s", "meters.loudness")?,
            integrated: number(l, "i", "meters.loudness")?,
            true_peak: number(l, "tp", "meters.loudness")?,
        });
    }
    Ok(Box::new(move |app| {
        release_meters(app);
        app.holds.meters = Some(hold);
    }))
}

/// Ends a meter hold. The levels it pinned are dropped, so the meters start again from what plays,
/// not from the held levels.
fn release_meters(app: &mut FilmcraftApp) {
    if let Some(hold) = app.holds.meters.take() {
        for strip in hold.levels.keys() {
            app.meters.remove(strip);
        }
    }
}

fn check_playback(app: &FilmcraftApp, v: &Value) -> Result<Apply, String> {
    if v.is_null() {
        return Ok(Box::new(|app| app.holds.playback = None));
    }
    if !v.is_object() {
        return Err("`playback` must be an object or null".into());
    }
    let hold = v.get("hold").map(|v| v.as_bool().ok_or("`playback.hold` must be a boolean")).transpose()?.unwrap_or(true);
    let recording = v.get("recording").map(|v| v.as_bool().ok_or("`playback.recording` must be a boolean")).transpose()?.unwrap_or(false);
    let frame = v.get("frame").map(|v| v.as_i64().ok_or("`playback.frame` must be an integer")).transpose()?;
    if !hold {
        return Ok(Box::new(|app| app.holds.playback = None));
    }
    let playhead = match frame {
        Some(frame) => Some(app.session.active_sequence().ok_or("`playback`: no active sequence")?.settings.frame_rate.tick_of(frame)),
        None => None,
    };
    Ok(Box::new(move |app| {
        if let Some(playhead) = playhead {
            app.session.set_playhead(playhead);
        }
        app.holds.playback = Some(PlaybackHold { recording });
    }))
}

/// Holds a voice-over phase from a `voiceover` request.
pub fn set_voiceover(app: &mut FilmcraftApp, v: &Value) -> Result<(), String> {
    check_voiceover(app, v)?(app);
    Ok(())
}

fn check_voiceover(app: &FilmcraftApp, v: &Value) -> Result<Apply, String> {
    if v.is_null() {
        return Ok(Box::new(|app| app.holds.voiceover = None));
    }
    let hold = v.get("hold").ok_or("`voiceover` needs `hold` or null")?;
    let phase = match hold.get("phase").and_then(Value::as_str) {
        Some("countdown") => Phase::Countdown(hold.get("seconds").and_then(Value::as_u64).unwrap_or(3).clamp(1, 99) as u32),
        Some("recording") => Phase::Recording,
        Some("postroll") => Phase::Postroll,
        _ => return Err("`voiceover.hold.phase` must be countdown, recording or postroll".into()),
    };
    let name = hold.get("track").and_then(Value::as_str).ok_or("`voiceover.hold.track` must be a strip")?;
    let seq = app.session.active_sequence().ok_or("`voiceover`: no active sequence")?;
    let track = filmcraft_engine::mixer::strip_ref(seq, &Value::String(name.to_owned())).ok_or_else(|| format!("`voiceover.hold.track`: no strip `{name}`"))?;
    Ok(Box::new(move |app| app.holds.voiceover = Some(VoiceOverHold { phase, track })))
}

fn check_render_bar(v: &Value) -> Result<Apply, String> {
    if v.is_null() {
        return Ok(Box::new(|app| app.holds.render_bar = None));
    }
    let spans = v.as_array().ok_or("`renderBar` must be a list or null")?;
    let mut bar = Vec::with_capacity(spans.len());
    for span in spans {
        let state = match span.get("state").and_then(Value::as_str) {
            Some("none") => BarState::None,
            Some("yellow") => BarState::Yellow,
            Some("red") => BarState::Red,
            Some("green") => BarState::Green,
            _ => return Err("`renderBar.state` must be none, yellow, red or green".into()),
        };
        bar.push(BarSpan {
            start: Tick::from_seconds_f64(number(span, "start", "renderBar")?),
            end: Tick::from_seconds_f64(number(span, "end", "renderBar")?),
            state,
        });
    }
    Ok(Box::new(move |app| app.holds.render_bar = Some(bar)))
}

/// Constructs a stand-in job with held progress.
pub fn held_job(id: u64, label: &str, kind: JobKind, total: u64, done: u64) -> Job {
    let job = Job::new(id, label.into(), kind);
    job.progress.total.store(total, Ordering::Relaxed);
    job.progress.done.store(done, Ordering::Relaxed);
    job
}

/// Holds the text-to-speech download or synthesis job.
pub fn set_tts_hold(app: &mut FilmcraftApp, v: &Value) -> Result<(), String> {
    check_tts_hold(app, v)?(app);
    Ok(())
}

fn check_tts_hold(app: &FilmcraftApp, v: &Value) -> Result<Apply, String> {
    let (download, synth) = if v.is_null() {
        (None, false)
    } else {
        if !v.is_object() {
            return Err("`ttsHold` must be an object or null".into());
        }
        let download = v.get("download").map(|n| n.as_f64().filter(|n| n.is_finite()).ok_or("`ttsHold.download` must be a fraction")).transpose()?;
        let synth = v.get("synthesizing").map(|b| b.as_bool().ok_or("`ttsHold.synthesizing` must be a boolean")).transpose()?.unwrap_or(false);
        if download.is_none() && !synth {
            return Err("`ttsHold` needs download or synthesizing".into());
        }
        (download, synth)
    };
    // A stand-in takes the place of the panel's job: while a real download or synthesis runs (its
    // continuation creates the narration), a hold would cut the panel off from it.
    let (held_download, held_synth) = (app.holds.tts_download_job, app.holds.tts_synth_job);
    let real_download = app.ui.tts.download_job.is_some_and(|job| Some(job) != held_download);
    let real_synth = app.ui.tts.pending.as_ref().is_some_and(|p| Some(p.job) != held_synth);
    if (download.is_some() && real_download) || (synth && real_synth) {
        return Err("`ttsHold`: a real text-to-speech job is running; hold after it ends".into());
    }
    Ok(Box::new(move |app| {
        app.session.jobs.retain(|j| Some(j.id) != held_download && Some(j.id) != held_synth);
        if app.ui.tts.download_job.is_some_and(|job| Some(job) == held_download) {
            app.ui.tts.download_job = None;
        }
        if app.ui.tts.pending.as_ref().is_some_and(|p| Some(p.job) == held_synth) {
            app.ui.tts.pending = None;
        }
        app.holds.tts_download_job = None;
        app.holds.tts_synth_job = None;
        if let Some(fraction) = download {
            let id = app.session.next_job_id();
            app.holds.tts_download_job = Some(id);
            app.session.jobs.push(held_job(id, tl!("Downloading natural voices"), JobKind::Other, 1_000_000, (fraction.clamp(0.0, 1.0) * 1_000_000.0) as u64));
            app.ui.tts.download_job = Some(id);
        }
        if synth {
            let id = app.session.next_job_id();
            app.holds.tts_synth_job = Some(id);
            app.session.jobs.push(held_job(id, tl!("Synthesizing speech"), JobKind::Other, 100, 40));
            app.ui.tts.pending = Some(Pending { cmd: "tts.preview".into(), params: Value::Null, play: false, job: id });
        }
    }))
}

fn check_log(v: &Value) -> Result<Apply, String> {
    let level =
        v.get("level").and_then(Value::as_str).and_then(filmcraft_engine::panels::Level::from_name).ok_or("`log.level` must be info, warning or error")?;
    let source = v.get("source").and_then(Value::as_str).ok_or("`log.source` is missing")?.to_owned();
    let message = v.get("message").and_then(Value::as_str).ok_or("`log.message` is missing")?.to_owned();
    let count = match v.get("count") {
        None | Some(Value::Null) => 1,
        Some(c) => c.as_u64().filter(|n| (1..=100_000).contains(n)).ok_or("`log.count` must be an integer from 1 to 100000")?,
    };
    Ok(Box::new(move |app| {
        for _ in 0..count {
            app.session.log.push(level, &source, &message);
        }
    }))
}

/// A checked `audio` request: the stand-in note to hold (`None` ends it).
struct AudioRequest {
    note: Option<String>,
}

fn check_audio(app: &FilmcraftApp, v: &Value) -> Result<AudioRequest, String> {
    if !v.is_null() && !v.is_object() {
        return Err("`audio` must be an object with `simulate` or null".into());
    }
    let device = match v.get("device") {
        None => "Built-in Output",
        Some(v) => v.as_str().ok_or("`audio.device` must be a string")?,
    };
    let note = match v.get("simulate") {
        None if v.is_null() => None,
        Some(Value::Null) => None,
        Some(Value::String(s)) if s == "noDevice" => {
            Some(tl!("No audio output device found: playing without sound (check Settings > Audio Hardware)").to_string())
        }
        Some(Value::String(s)) if s == "fallback" => {
            Some(tlf!("Audio hardware: the default output device cannot be opened; using '{device}'", device = device).to_string())
        }
        _ => return Err("`audio.simulate` must be \"noDevice\", \"fallback\" or null".into()),
    };
    if app.audio.is_none() {
        return Err("`audio`: no audio output to simulate".into());
    }
    Ok(AudioRequest { note })
}

/// Hands the output its stand-in note. An output that keeps none (the browser's) refuses it, and is left as it was.
fn apply_audio(app: &mut FilmcraftApp, request: AudioRequest) -> Result<(), String> {
    let AudioRequest { note } = request;
    let audio = app.audio.as_ref().ok_or("`audio`: no audio output to simulate")?;
    let before = audio.note();
    let holding = note.is_some();
    audio.simulate_note(note.clone());
    let after = audio.note();
    if holding {
        // an output that keeps no stand-in (the browser's) shows no note: say so rather than reply success
        if after.is_none() || after != note {
            return Err("`audio.simulate`: this audio output cannot stand in a hardware note".into());
        }
        if let Some(note) = after {
            app.ui.status = note;
        }
    } else if before.as_deref() == Some(app.ui.status.as_str()) {
        app.ui.status = after.unwrap_or_default();
    }
    Ok(())
}

struct StandIn(Cell<[u8; 3]>);

impl craft::color_ui::PanelSession for StandIn {
    fn poll(&self) -> Result<craft::window::color_panel::SystemPanelState, String> {
        Ok(craft::window::color_panel::SystemPanelState { color: Some(self.0.get()), open: true })
    }

    fn set(&self, color: [u8; 3]) -> Result<(), String> {
        self.0.set(color);
        Ok(())
    }
}

fn check_color_panel(v: &Value) -> Result<Apply, String> {
    let source = match v {
        Value::Null => return Ok(Box::new(|_| {})),
        Value::String(s) if s == "offered" => {
            ColorPanelSource::Scripted(Rc::new(RefCell::new(|color| Ok(Box::new(StandIn(Cell::new(color))) as Box<dyn craft::color_ui::PanelSession>))))
        }
        Value::String(s) if s == "fail" => ColorPanelSource::Scripted(Rc::new(RefCell::new(|_| Err("The system color picker could not be opened".into())))),
        Value::String(s) if s == "none" => ColorPanelSource::Off,
        _ => return Err("`colorPanel` must be \"offered\", \"fail\", \"none\" or null".into()),
    };
    Ok(Box::new(move |app| app.color_panel = source))
}

const SEED_PREFIX: &str = "hook-seed-";

fn check_recovery_candidates(app: &FilmcraftApp, v: &Value) -> Result<Apply, String> {
    let persistence = app.session.persistence.as_ref().ok_or("`recoveryCandidates`: this session keeps no recovery journal")?;
    let list = if v.is_null() { &[][..] } else { v.as_array().ok_or("`recoveryCandidates` must be an array or null")?.as_slice() };
    let root = persistence.session_dir.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let mut seeded = Vec::with_capacity(list.len());
    for (i, item) in list.iter().enumerate() {
        let meta: filmcraft_engine::autosave::JournalMeta = serde_json::from_value(item.clone()).map_err(|e| format!("`recoveryCandidates[{i}]`: {e}"))?;
        let id = format!("{SEED_PREFIX}{i}");
        seeded.push(filmcraft_engine::autosave::RecoveryCandidate { dir: root.join(&id), id, meta });
    }
    Ok(Box::new(move |app| {
        if let Some(persistence) = app.session.persistence.as_mut() {
            persistence.candidates.retain(|c| !c.id.starts_with(SEED_PREFIX));
            persistence.candidates.extend(seeded);
        }
    }))
}

/// Holds a stand-in job for `ui.debug.job`.
pub fn debug_job(app: &mut FilmcraftApp, p: &Value) -> Result<Value, String> {
    let id = p.get("id").and_then(Value::as_u64).ok_or("`id` must be a non-negative integer")?;
    // Only a job this request holds is replaced or cleared: a live one's tracking and queue item stay.
    if !app.holds.debug_jobs.contains(&id) && app.session.jobs.iter().any(|job| job.id == id) {
        return Err(format!("job {id} is a live job, not a stand-in"));
    }
    if p.get("clear").and_then(Value::as_bool) == Some(true) {
        if app.holds.debug_jobs.remove(&id) {
            app.session.jobs.retain(|job| job.id != id);
            detach_queue_items(app, id);
        }
        return Ok(Value::Null);
    }
    let kind = match p.get("kind") {
        None => JobKind::Other,
        Some(Value::String(s)) => match s.as_str() {
            "export" => JobKind::Export,
            "quickExport" => JobKind::QuickExport,
            "queue" => JobKind::Queue,
            "preview" => JobKind::Preview,
            "audioPreview" => JobKind::AudioPreview,
            "other" => JobKind::Other,
            _ => return Err(format!("unknown kind `{s}` (export, quickExport, queue, preview, audioPreview, other)")),
        },
        _ => return Err("`kind` must be export, quickExport, queue, preview, audioPreview or other".into()),
    };
    let queue_index = if let Some(v) = p.get("queueItem") {
        let n = v.as_u64().ok_or("`queueItem` must be an id")?;
        Some(app.session.export_queue.items.iter().position(|item| item.id == n).ok_or_else(|| format!("unknown queueItem `{n}`"))?)
    } else {
        None
    };
    let label = p.get("label").and_then(Value::as_str).unwrap_or("Job");
    let total = p.get("total").and_then(Value::as_u64).unwrap_or(100);
    let done = p.get("done").and_then(Value::as_u64).unwrap_or(0);
    let job = held_job(id, label, kind, total, done);
    let progress = &job.progress;
    let result = match p.get("status").and_then(Value::as_str).unwrap_or("running") {
        "running" => None,
        "done" => {
            progress.done.store(total, Ordering::Relaxed);
            Some(Ok(Report::default()))
        }
        "cancelled" => {
            progress.cancel.store(true, Ordering::Relaxed);
            Some(Err("cancelled".to_owned()))
        }
        "failed" => Some(Err(p.get("error").and_then(Value::as_str).unwrap_or("failed").to_owned())),
        other => return Err(format!("unknown status `{other}` (running, done, cancelled, failed)")),
    };
    if let Some(Err(message)) = &result {
        *progress.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message.clone());
    }
    if result.is_some() {
        progress.finished.store(true, Ordering::Relaxed);
    }
    *job.result.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = result;
    let eta = p.get("etaSeconds").and_then(Value::as_f64).filter(|s| s.is_finite() && *s >= 0.0).and_then(|s| Duration::try_from_secs_f64(s).ok());
    progress.hold_eta(eta);
    app.session.jobs.retain(|old| old.id != id);
    if let Some(index) = queue_index {
        // one stand-in encodes one queue item: an item it encoded before goes back to Ready
        detach_queue_items(app, id);
        if let Some(item) = app.session.export_queue.items.get_mut(index) {
            item.status = QueueStatus::Encoding;
            item.job = Some(id);
        }
    }
    app.session.jobs.push(job);
    app.holds.debug_jobs.insert(id);
    Ok(Value::Null)
}

/// Returns the queue items stand-in job `id` encodes to Ready.
fn detach_queue_items(app: &mut FilmcraftApp, id: u64) {
    for item in &mut app.session.export_queue.items {
        if item.job == Some(id) {
            item.status = QueueStatus::Ready;
            item.job = None;
        }
    }
}

/// Schedules the injected fault for the next UI pass.
pub(crate) fn inject_panic(app: &mut FilmcraftApp) {
    // app/frame.rs consumes this flag and calls crate::injected_fault inside the UI pass.
    app.panic_next_frame = true;
}

/// Maps `ui.fileDrag` onto the host's held file hover.
pub(crate) fn file_drag(host: &WindowHost, viewport: ViewportId, p: &Value) -> Result<(), String> {
    let at = match p.get("at") {
        None | Some(Value::Null) => None,
        Some(point) => Some(egui::pos2(number(point, "x", "fileDrag.at")? as f32, number(point, "y", "fileDrag.at")? as f32)),
    };
    let paths = match p.get("paths") {
        None => Vec::new(),
        Some(v) => v
            .as_array()
            .ok_or("`fileDrag.paths` must be an array")?
            .iter()
            .map(|v| v.as_str().map(PathBuf::from).ok_or("`fileDrag.paths` must contain paths"))
            .collect::<Result<Vec<_>, _>>()?,
    };
    let phase = match p.get("phase") {
        None => "hover",
        Some(value) => value.as_str().ok_or("`fileDrag.phase` must be hover, drop or cancel")?,
    };
    match phase {
        "hover" => host.inject_files(viewport, at, paths, false),
        "drop" => host.inject_files(viewport, at, paths, true),
        "cancel" => host.inject_release(viewport, at, Released::Files),
        _ => return Err("`fileDrag.phase` must be hover, drop or cancel".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Default)]
    struct Audio(RefCell<Option<String>>);

    impl crate::AudioOut for Audio {
        fn start(&mut self, _: Box<dyn FnMut(&mut [f32], usize) + Send>) -> Result<u32, String> {
            Ok(48_000)
        }
        fn stop(&mut self) {}
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn played_frames(&self) -> Option<u64> {
            None
        }
        fn note(&self) -> Option<String> {
            self.0.borrow().clone()
        }
        fn simulate_note(&self, note: Option<String>) {
            *self.0.borrow_mut() = note;
        }
    }

    /// An output with the trait's no-op stand-in, as the browser's is.
    struct Silent;

    impl crate::AudioOut for Silent {
        fn start(&mut self, _: Box<dyn FnMut(&mut [f32], usize) + Send>) -> Result<u32, String> {
            Ok(48_000)
        }
        fn stop(&mut self) {}
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn played_frames(&self) -> Option<u64> {
            None
        }
    }

    /// A held speech synthesis takes a new job's id: a real job started while it is held keeps its own, and lifting
    /// the hold leaves that job alone.
    #[test]
    fn a_tts_hold_never_shares_an_id_with_a_real_job() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        set(&mut app, &json!({"ttsHold": {"synthesizing": true}})).unwrap();
        let real = app.session.next_job_id();
        app.session.jobs.push(Job::new(real, "Export".into(), JobKind::Other));
        set(&mut app, &json!({"ttsHold": {"download": 0.5}})).unwrap();
        set(&mut app, &json!({"ttsHold": null})).unwrap();
        assert_eq!(app.session.jobs.iter().map(|job| job.id).collect::<Vec<_>>(), [real], "only the real job is left");
        // a job holding the last id: the next is free, not a wrap past it
        app.session.jobs.push(Job::new(u64::MAX, "Held".into(), JobKind::Other));
        let next = app.session.next_job_id();
        assert!(app.session.jobs.iter().all(|job| job.id != next), "{next}");
    }

    /// A simulated note an output cannot hold is refused, not answered as a success that shows nothing.
    #[test]
    fn an_audio_note_the_output_cannot_hold_is_refused() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        app.audio = Some(Box::new(Silent));
        let error = set(&mut app, &json!({"audio": {"simulate": "noDevice"}})).expect_err("no stand-in is held");
        assert!(error.contains("audio"), "{error}");
        set(&mut app, &json!({"audio": null})).unwrap();
    }

    /// A request one hold key refuses applies none of its other keys, whether the key is malformed or the output
    /// refuses it.
    #[test]
    fn a_refused_hold_key_applies_no_hold_of_the_request() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        let error = set(&mut app, &json!({"sourceWaveform": "pending", "projectName": "Held", "speechAvailable": 42})).expect_err("a malformed key");
        assert!(error.contains("speechAvailable"), "{error}");
        assert!(!app.holds.source_waveform_pending && app.holds.title_override.is_none(), "nothing is held");
        app.audio = Some(Box::new(Silent));
        let error =
            set(&mut app, &json!({"projectName": "Held", "log": {"level": "info", "source": "test", "message": "held"}, "audio": {"simulate": "noDevice"}}))
                .expect_err("no stand-in is held");
        assert!(error.contains("audio"), "{error}");
        assert!(app.holds.title_override.is_none(), "the project name is not held");
        assert!(app.session.log.entries.iter().all(|entry| entry.message != "held"), "no event is logged");
        set(&mut app, &json!({"sourceWaveform": "pending", "projectName": "Held"})).unwrap();
        assert!(app.holds.source_waveform_pending && app.holds.title_override.as_deref() == Some("Held"));
    }

    /// The updater and log keys, a released playback hold and the single-key setters go through the same check
    /// and apply.
    #[test]
    fn updater_log_and_single_key_setters_apply_once_checked() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        let error = set(&mut app, &json!({"log": {"level": "info", "source": "test", "message": "held"}, "updater": {"status": "sideways"}}))
            .expect_err("an unknown status");
        assert!(error.contains("sideways"), "{error}");
        assert!(app.session.log.entries.iter().all(|entry| entry.message != "held"), "no event is logged");
        for updater in [json!({"status": "failed", "detail": "offline"}), json!({"available": {"version": "99.0.0"}}), Value::Null] {
            set(&mut app, &json!({"updater": updater, "playback": {"hold": false}})).unwrap();
        }
        set(&mut app, &json!({"log": {"level": "info", "source": "test", "message": "held", "count": 2}})).unwrap();
        assert_eq!(app.session.log.entries.iter().filter(|entry| entry.message == "held").map(|entry| entry.count).sum::<u32>(), 2);
        assert!(app.holds.playback.is_none());
        set_meters(&mut app, &Value::Null).unwrap();
        set_voiceover(&mut app, &Value::Null).unwrap();
        set_tts_hold(&mut app, &Value::Null).unwrap();
        assert!(app.holds.meters.is_none() && app.holds.voiceover.is_none() && app.holds.tts_download_job.is_none());
        assert!(set(&mut app, &json!({"audio": null})).expect_err("no output").contains("audio"));
    }

    fn held(app: &FilmcraftApp, key: &str) -> bool {
        match key {
            "meters" => app.holds.meters.is_some(),
            "playback" => app.holds.playback.is_some(),
            "voiceover" => app.holds.voiceover.is_some(),
            "sourceWaveform" => app.holds.source_waveform_pending,
            "renderBar" => app.holds.render_bar.is_some(),
            "ttsHold" => app.holds.tts_download_job.is_some_and(|id| app.ui.tts.download_job == Some(id)),
            "holdPerf" => app.holds.perf.is_some(),
            "speechAvailable" => app.holds.speech_available.is_some(),
            "projectName" => app.holds.title_override.is_some(),
            "prefsSetError" => app.holds.prefs_set_error.is_some(),
            "aboutCredits" => app.holds.credits_empty,
            "colorPanel" => matches!(&app.color_panel, ColorPanelSource::Scripted(_)),
            "recoveryCandidates" => app.session.persistence.as_ref().is_some_and(|p| p.candidates.iter().any(|c| c.id.starts_with(SEED_PREFIX))),
            "audio" => app.audio.as_ref().and_then(|a| a.note()).is_some(),
            _ => false,
        }
    }

    #[test]
    fn every_documented_hold_key_takes_its_request_shape_and_null_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.persistence = Some(
            filmcraft_engine::autosave::Persistence::start(
                &filmcraft_engine::autosave::AutosaveConfig::new(dir.path()),
                filmcraft_engine::autosave::AutoSavePrefs::default(),
            )
            .unwrap(),
        );
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.audio = Some(Box::new(Audio::default()));
        let cases = [
            ("meters", json!({"hold": {"A1": [[-20, -10]]}})),
            ("playback", json!({"hold": true, "frame": 3, "recording": true})),
            ("voiceover", json!({"hold": {"phase": "recording", "track": "A1"}})),
            ("sourceWaveform", json!("pending")),
            ("renderBar", json!([{"start": 0, "end": 1, "state": "red"}])),
            ("ttsHold", json!({"download": 0.5})),
            ("holdPerf", json!({"fps": 30, "queued": 2})),
            ("speechAvailable", json!(true)),
            ("projectName", json!("Capture")),
            ("prefsSetError", json!("unavailable")),
            ("aboutCredits", json!("empty")),
            ("colorPanel", json!("offered")),
            ("recoveryCandidates", json!([{"projectName": "Capture"}])),
            ("audio", json!({"simulate": "fallback", "device": "Output"})),
        ];
        for (key, value) in cases {
            let request = |value| Value::Object([(key.to_owned(), value)].into_iter().collect());
            set(&mut app, &request(value)).unwrap_or_else(|e| panic!("{key}: {e}"));
            assert!(held(&app, key), "{key} was not held");
            set(&mut app, &request(Value::Null)).unwrap_or_else(|e| panic!("{key}: {e}"));
            assert_eq!(held(&app, key), key == "colorPanel", "{key} null behavior");
            let error = set(&mut app, &request(json!(42))).expect_err("malformed hold must fail");
            assert!(error.contains(key), "{key}: {error}");
        }
    }
}
