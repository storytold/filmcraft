//! Capture audio: the microphone/system-audio streams the recorder mixes into the capture movie.
//!
//! The desktop app installs a [`CaptureAudioBackend`] backed by cpal (microphone) and, where
//! available, the OS system-audio capture. Headless sessions and tests use the built-in
//! synthetic stream, so the audio path runs without a device or a permission prompt.

use serde::Serialize;

use crate::voiceover::InputFormat;

/// An audio source the host can list for the Capture panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioSourceInfo {
    pub id: String,
    /// `microphone`, `system` or `test`.
    pub kind: String,
    pub name: String,
    pub detail: String,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One open audio stream, read by the capture thread.
pub trait CaptureAudioStream: Send {
    fn format(&self) -> InputFormat;
    /// Up to `frames` frames, planar (one vector per device channel).
    fn read(&mut self, frames: usize) -> Vec<Vec<f32>>;
    fn discard(&mut self);
    fn stop(&mut self);
    fn error(&self) -> Option<String> {
        None
    }
    /// Peak of what arrived since the last call, per channel (for the capture meters).
    fn take_peaks(&mut self) -> Vec<f32> {
        Vec::new()
    }
}

/// The OS/audio side of capture, installed by the desktop app.
pub trait CaptureAudioBackend: Send + Sync {
    /// Sources this backend offers (`kind` = `microphone` or `system`).
    fn sources(&self) -> Vec<AudioSourceInfo>;
    /// Open `device` (`""` = the default device), capturing `kind` (`microphone` or `system`).
    fn start(&self, kind: &str, device: &str, sample_rate: u32) -> std::result::Result<Box<dyn CaptureAudioStream>, String>;
}

/// The synthetic audio stream: a gentle 440 Hz tone with a click every quarter second, matching
/// the deterministic test pattern video.
pub struct SyntheticAudio {
    rate: u32,
    channels: u16,
    pos: usize,
    /// `true` for the system-audio source: a lower, slower tone so the two differ.
    system: bool,
}

impl SyntheticAudio {
    pub fn new(kind: &str, sample_rate: u32) -> Self {
        Self { rate: sample_rate.max(1), channels: 2, pos: 0, system: kind == "system" }
    }

    pub fn info(kind: &str) -> AudioSourceInfo {
        let (id, name) = match kind {
            "system" => ("synthetic:system", "Test system audio"),
            _ => ("synthetic:microphone", "Test microphone"),
        };
        AudioSourceInfo {
            id: id.into(),
            kind: if kind == "system" { "system".into() } else { "microphone".into() },
            name: name.into(),
            detail: "Generated audio for tests and automation".into(),
            available: true,
            reason: None,
        }
    }
}

impl CaptureAudioStream for SyntheticAudio {
    fn format(&self) -> InputFormat {
        InputFormat { sample_rate: self.rate, channels: self.channels }
    }

    fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
        let p0 = self.pos;
        self.pos = self.pos.saturating_add(frames);
        let w = 2.0 * std::f64::consts::PI * if self.system { 220.0 } else { 440.0 } / f64::from(self.rate);
        let amp = if self.system { 0.15 } else { 0.25 };
        let period = (self.rate / 4).max(1) as usize;
        let left: Vec<f32> = (p0..p0 + frames)
            .map(|i| {
                let tone = (amp * (w * i as f64).sin()) as f32;
                let click = if !self.system && i % period == 0 { 0.4 } else { 0.0 };
                tone + click
            })
            .collect();
        let right: Vec<f32> = if self.channels > 1 { (p0..p0 + frames).map(|i| (amp * (w * i as f64).sin()) as f32).collect() } else { Vec::new() };
        if self.channels > 1 { vec![left, right] } else { vec![left] }
    }

    fn discard(&mut self) {
        self.pos = 0;
    }

    fn stop(&mut self) {}
}
