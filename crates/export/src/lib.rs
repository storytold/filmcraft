//! Export: render a sequence range and encode it to a file.
//!
//! Frames are rendered in parallel batches (one frame per core, each frame itself row-parallel),
//! then encoded and muxed in order; audio is mixed per batch and interleaved. Progress and cancel
//! are shared atomics so the UI (Export mode, header progress) and MCP can observe/cancel jobs.
//!
//! Video encoders implement [`VideoEncoder`]; codec crates register theirs with
//! [`register_encoder`] (H.264, ProRes …). Built in: Motion-JPEG (MOV), PNG / TIFF / BMP / JPEG /
//! Targa / DPX / OpenEXR sequences, GIF, WAV and AIFF.
//!
//! [`ExportSettings`] carries every Export-mode setting (frame size, rate, bitrate encoding, audio
//! format, multiplexer, captions, effects, metadata) as serde data; [`presets`] defines the
//! built-in presets.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

use std::io::Write;

mod aac_out;
mod audio_out;
mod job;
mod mix_store;
mod mkv_out;
mod mp3_out;
mod mxf_out;
mod pace;
mod pcm;
mod pipeline;
pub mod presets;
mod raster;
pub mod settings;
pub mod still;
pub use audio_out::LoudnessReport;
pub use job::{Exporter, Step, stepped, timecode_track_supported};
pub use mxf_out::opatom_audio_paths;
pub use pcm::{PcmContainer, encode, header, image_sequence_path, write_aiff, write_wav};
pub use pipeline::limit_rgba8;
pub use presets::{ExportPreset, builtin_presets};
pub use settings::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use filmcraft_isobmff::SampleEntry;
use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;
use filmcraft_time::{FrameRate, Tick, TimeRange};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

mod convert;
mod encoders;
mod format;
mod output;
mod registry;
mod run;
mod stats;
mod still_encode;

pub use convert::{
    Matrix, Planes444, rgba_to_yuv420_8, rgba_to_yuv420_10, rgba_to_yuv422_10, rgbf_to_yuv420_8, rgbf_to_yuv420_10, rgbf_to_yuv422_10, to_yuv444_10,
};
pub(crate) use encoders::FlacAudio;
#[cfg(test)]
use encoders::{aac_factory, h264_factory};
pub use encoders::{apv_profile, dnx_profile, prores_profile};
pub use format::{ColorSignal, DEFAULT_CRF, ExportSettings, Format, H264Pass};
use output::Out;
pub use output::{OutputSink, path_is_file};
#[cfg(test)]
pub(crate) use registry::reset_frame_renderers_for_tests;
pub use registry::{
    AudioEncoder, AudioEncoderFactory, EncodedPacket, EncoderFactory, EncoderFrame, FrameRenderer, FrameRendererFactory, GpuRgba8Frame, GpuRgba8Render,
    PrepareAhead, VideoEncoder, available, cqp_available, encoder_registered, frame_renderer_registered, hdr_available, idle_renderer_count,
    register_audio_encoder, register_background_thread_start, register_cqp_probe, register_encoder, register_format_probe, register_frame_renderer,
    register_hdr_probe, release_idle_renderers,
};
use registry::{audio_factories, video_factories};
pub(crate) use registry::{keep_idle_renderers, take_frame_renderer};
#[cfg(test)]
use run::gif_delay_cs;
pub(crate) use run::sound_span;
pub use run::{export, export_range, frame_span, on_own_threads, validate_range};
#[cfg(test)]
pub(crate) use stats::take_hw_encode_decline;
pub use stats::{
    GpuRenderStats, HwEncodeStats, Stage, export_lock_wait, gpu_render_stats, hw_encode_stats, note_gpu_fallback, note_gpu_frame, note_hw_encode_declined,
    note_hw_encode_declined_by, note_hw_encode_frame, note_hw_encode_session, note_stage, reset_export_lock_wait, stage_times, timed,
};
pub(crate) use stats::{HwEncodeWalk, note_lock_wait};
pub use still_encode::{encode_png, encode_still, encode_still_with, encode_still_with_quality};

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("no such sequence")]
    NoSequence,
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("I/O: {0}")]
    Io(String),
    #[error("encode: {0}")]
    Encode(String),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, ExportError>;

/// Shared progress/cancel state of an export job.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
    pub status: Mutex<String>,
    pub error: Mutex<Option<String>>,
    /// What a job that failed or was cancelled still has to report about the work it finished
    /// first (a finished job reports in its [`Report`]).
    pub warnings: Mutex<Vec<String>>,
    /// What loudness normalization measured (when it ran).
    pub loudness: Mutex<Option<LoudnessReport>>,
    /// Whether a unit in this job's progress counter is one rendered video frame.
    video_export: AtomicBool,
    /// Readings of `done` over time, for [`Progress::eta`].
    pace: Mutex<pace::Pace>,
    /// A time left that `Progress::eta` reports as is, for a stand-in job held for a capture.
    held_eta: Mutex<Option<std::time::Duration>>,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed).max(1);
        self.done.load(Ordering::Relaxed) as f32 / t as f32
    }

    /// The estimated time left, from the job's speed over the last 15 seconds or a capture hold.
    /// Each call without a hold is also a reading of that speed, so ask regularly (the UI does on
    /// every frame it draws the job). Without a hold, `None` until a second of readings shows
    /// progress or once the job is done; `None` once the job is finished.
    pub fn eta(&self) -> Option<std::time::Duration> {
        self.eta_at(web_time::Instant::now())
    }

    /// [`Progress::eta`] at a given time (tests, and hosts with a clock of their own).
    pub fn eta_at(&self, now: web_time::Instant) -> Option<std::time::Duration> {
        if let Some(held) = *self.held_eta.lock().unwrap_or_else(PoisonError::into_inner) {
            return (!self.finished.load(Ordering::Relaxed)).then_some(held);
        }
        let (done, total) = (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed));
        let mut pace = self.pace.lock().unwrap_or_else(PoisonError::into_inner);
        pace.observe(now, done);
        if self.finished.load(Ordering::Relaxed) || done >= total {
            return None;
        }
        pace.eta(total - done)
    }

    /// Holds the time left of a job that a capture sets (`ui.debug.job {etaSeconds}`), not for
    /// production jobs. `None` measures again. The held value ends with the job.
    pub fn hold_eta(&self, eta: Option<std::time::Duration>) {
        *self.held_eta.lock().unwrap_or_else(PoisonError::into_inner) = eta;
    }

    /// The current video export's frame rate over its trailing progress window.
    pub fn render_fps(&self) -> Option<f64> {
        self.render_fps_at(web_time::Instant::now())
    }

    /// Whether the job counts video frames, even before the first speed sample is ready.
    pub fn tracks_video_frames(&self) -> bool {
        self.video_export.load(Ordering::Relaxed)
    }

    /// Track video frames as the unit of work for a standalone export.
    pub fn track_video_frames(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
        self.video_export.store(true, Ordering::Relaxed);
    }

    fn render_fps_at(&self, now: web_time::Instant) -> Option<f64> {
        let done = self.done.load(Ordering::Relaxed);
        if !self.tracks_video_frames() || self.finished.load(Ordering::Relaxed) || done >= self.total.load(Ordering::Relaxed) {
            return None;
        }
        let mut pace = self.pace.lock().unwrap_or_else(PoisonError::into_inner);
        pace.observe(now, done);
        pace.rate()
    }
    fn set_status(&self, s: impl Into<String>) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = s.into();
    }
}

#[cfg(test)]
mod render_rate_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn render_fps_follows_video_frame_progress_only() {
        let progress = Progress::default();
        let start = web_time::Instant::now();
        progress.total.store(120, Ordering::Relaxed);
        assert_eq!(progress.render_fps_at(start), None);

        assert!(!progress.tracks_video_frames());
        progress.track_video_frames(120);
        assert!(progress.tracks_video_frames());
        assert_eq!(progress.render_fps_at(start), None);
        progress.done.store(15, Ordering::Relaxed);
        assert_eq!(progress.render_fps_at(start + Duration::from_millis(500)), None);
        progress.done.store(45, Ordering::Relaxed);
        assert_eq!(progress.render_fps_at(start + Duration::from_millis(1500)), Some(30.0));

        progress.finished.store(true, Ordering::Relaxed);
        assert_eq!(progress.render_fps_at(start + Duration::from_secs(2)), None);
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub path: String,
    pub frames: u64,
    pub seconds: f64,
    pub bytes: u64,
    pub render_fps: f64,
    /// Further files written besides `path` (MXF OP-Atom audio files).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_files: Vec<String>,
    /// The video encoder that ran: the hardware encoder's name ("NVENC", "VideoToolbox"), or
    /// "software" for FilmCraft's own. `None` for exports without one (audio, image sequences, GIF).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// A stable identifier of the encoder that wrote the stream: "software", "nvenc",
    /// "videotoolbox", "media_foundation". A consumer compares this; `encoder` is the
    /// readable text. An image sequence, and every report that is not an export, leaves it
    /// empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub encoder_id: String,
    /// What the user should know about how the export ran: hardware encoding asked for, but the
    /// software encoder ran instead (and why, when the hardware encoder said).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod encoder_name_tests;

#[cfg(test)]
mod settings_tests;

#[cfg(test)]
mod surround_tests;

#[cfg(test)]
mod mxf_tests;

#[cfg(test)]
mod determinism_tests;

#[cfg(test)]
mod hdr_tests;

#[cfg(test)]
mod uncompressed_tests;

#[cfg(test)]
mod ten_bit_tests;
