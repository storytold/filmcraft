//! The capture-hook module: values a capture holds in place of the live ones (`ui.set`,
//! `ui.pick`, `ui.fileDrag`, `ui.debug.job`). Every key it reads is listed here as it is added.

use craft_ui::runtime::windows::WindowHost;
use egui::ViewportId;
use serde_json::Value;

use crate::FilmcraftApp;

/// The job id of the held Text-to-Speech model download (chosen in the app stub stage; writers
/// confirm).
pub const TTS_DOWNLOAD_JOB: u64 = u64::MAX - 1;
/// The job id of the held Text-to-Speech synthesis (chosen in the app stub stage; writers
/// confirm).
pub const TTS_SYNTH_JOB: u64 = u64::MAX - 2;

/// A held loudness reading, in LUFS and dBTP.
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

/// A held meter state: strip id to `[level, peak]` per channel in dBFS, and the loudness readout.
#[derive(Clone, Debug, Default)]
pub struct MeterHold {
    /// Strip id to `[level, peak]` per channel, dBFS.
    pub levels: std::collections::HashMap<u64, Vec<[f32; 2]>>,
    /// The held loudness readout.
    pub loudness: Option<Loudness>,
}

/// A held phase of a recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The countdown, with the seconds left.
    Countdown(u32),
    /// Recording.
    Recording,
    /// The post-roll after the stop.
    Postroll,
}

/// A held voice-over state: its phase and the track it records to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceOverHold {
    /// The recording's phase.
    pub phase: Phase,
    /// The track being recorded.
    pub track: filmcraft_project::TrackId,
}

/// A held playback state, set by `playback {hold, frame}` (fields chosen by monitors-w10).
#[derive(Clone, Debug, Default)]
pub struct PlaybackHold {}

/// Everything a capture holds, in the app's field `holds`. Nothing is held by default.
#[derive(Clone, Debug, Default)]
pub struct CaptureHolds {
    /// Held meters.
    pub meters: Option<MeterHold>,
    /// Held voice-over state.
    pub voiceover: Option<VoiceOverHold>,
    /// Held performance readout: frames per second and a count.
    pub perf: Option<(f32, usize)>,
    /// Whether speech generation counts as available, in place of the live check.
    pub speech_available: Option<bool>,
    /// The header title, from `projectName`.
    pub title_override: Option<String>,
    /// The error `prefs.set` reports, from `prefsSetError`.
    pub prefs_set_error: Option<String>,
    /// The About credits list is empty, from `aboutCredits: "empty"`.
    pub credits_empty: bool,
    /// Held playback, from `playback {hold, frame}`.
    pub playback: Option<PlaybackHold>,
}

/// Applies one `ui.set` request's hold keys.
pub fn set(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    let _ = (app, p);
    todo!("au.A31")
}

/// Serves `ui.pick {files | folder | save | cancel}`: answers the pending host pick once, and is
/// an error with no pick pending.
#[allow(dead_code)] // P3(audio-w12): au.A31
pub(crate) fn pick(app: &mut FilmcraftApp, p: &Value) -> Result<Value, String> {
    let _ = (app, p);
    todo!("au.A31")
}

/// Holds the meters of `ui.set {meters}` (chosen in the app stub stage; writers confirm).
pub fn set_meters(app: &mut FilmcraftApp, v: &Value) -> Result<(), String> {
    let _ = (app, v);
    todo!("au.A31")
}

/// Holds the voice-over state of `ui.set {voiceover}` (chosen in the app stub stage; writers
/// confirm).
pub fn set_voiceover(app: &mut FilmcraftApp, v: &Value) -> Result<(), String> {
    let _ = (app, v);
    todo!("au.A31")
}

/// Holds the Text-to-Speech jobs of `ui.set {ttsHold}` (chosen in the app stub stage; writers
/// confirm).
pub fn set_tts_hold(app: &mut FilmcraftApp, v: &Value) -> Result<(), String> {
    let _ = (app, v);
    todo!("au.A31")
}

/// Holds a stand-in job in `app.session.jobs` (chosen in the app stub stage; writers confirm).
pub fn held_job(app: &mut FilmcraftApp, p: &Value) -> Result<Value, String> {
    let _ = (app, p);
    todo!("au.A31")
}

impl FilmcraftApp {
    /// Whether the voice-over panel shows a finished recording.
    #[allow(dead_code)] // P3(audio-w12): au.A31
    pub(crate) fn voiceover_shown_recording(&self) -> bool {
        todo!("au.A31")
    }

    /// Whether the Program monitor plays.
    #[allow(dead_code)] // P3(audio-w12): au.A31
    pub(crate) fn program_playing(&self) -> bool {
        todo!("au.A31")
    }

    /// Whether a multicam recording runs: a held `playback.recording`, else `session.mcrec.active()`.
    #[allow(dead_code)] // P3(audio-w12): au.A31
    pub(crate) fn multicam_recording(&self) -> bool {
        todo!("au.A31")
    }
}

/// Holds a stand-in `Job` in `app.session.jobs` through `ui.debug.job`; its `etaSeconds` goes
/// through `Progress::hold_eta`. It panics no frame worker.
pub fn debug_job(app: &mut FilmcraftApp, p: &Value) -> Result<Value, String> {
    let _ = (app, p);
    todo!("pn.A6")
}

/// Panics the UI pass on purpose (`ui.debug.injectPanic`).
#[allow(dead_code)] // P3(audio-w12): sh.A10
pub(crate) fn inject_panic(app: &mut FilmcraftApp) {
    let _ = app;
    todo!("sh.A10")
}

/// Maps `ui.fileDrag {paths?, at?, phase}` onto the framework's held file hover.
#[allow(dead_code)] // P3(audio-w12): sh.A10
pub(crate) fn file_drag(host: &WindowHost, viewport: ViewportId, p: &Value) -> Result<(), String> {
    let _ = (host, viewport, p);
    todo!("sh.A10")
}
