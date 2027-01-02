//! Screen recording: the Capture workspace's engine side.
//!
//! | command | does |
//! |---|---|
//! | `capture.sources` | the sources the host offers (the screen on desktop, a synthetic test pattern always) and the settings |
//! | `capture.scenes` | read / replace capture scenes (layered capture, camera, colour and text sources) and the active scene |
//! | `capture.scene.activate` | switch the active scene by id or relative delta, including live while recording |
//! | `capture.settings` | get / set the capture settings (source, size, frame rate, quality, automatic sequence) |
//! | `capture.start` | start recording; the frames go to `<dir>/Capture <n>.mov` (Motion JPEG, QuickTime) |
//! | `capture.pause` / `capture.resume` | hold or continue an active recording |
//! | `capture.stop` | stop, write the movie, import it and (when automatic sequence is on) open a sequence with the recording on its first video track |
//! | `capture.status` | what is recording now, its frame count and error, and the last finished take |
//! | `capture.panel` | get / set the panel layout (column widths and collapsed sides) |
//!
//! The OS screen is not read from the engine layer: a host installs a [`CaptureBackend`] (the
//! desktop app installs macOS's CoreGraphics capture) and the engine only drives it from the
//! capture thread. Headless sessions and tests use the built-in synthetic pattern and synthetic
//! audio, so the whole command path runs without a display, a device or a permission prompt.
//! The desktop app installs the host screen, audio and camera backends; captures record clean
//! frames and attach the recorded pointer events to the Screen clip as an editable Cursor Effects
//! effect, so cursor, click highlight and zoom stay editable after the take.

mod audio;
mod compositor;
mod layout;
mod scene;
mod text;

pub use audio::{AudioSourceInfo, CaptureAudioBackend, CaptureAudioStream, SyntheticAudio};
pub use layout::{CaptureLayout, LayoutRect, builtin_layouts};
pub use scene::{CaptureScene, LayerSource, LayerTransform, SceneLayer, SceneTrigger};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use filmcraft_project::{CaptureAnnotation, Label, Marker, MarkerId, MarkerKind, SequenceSettings, Track, TrackId, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};

use crate::commands::{CommandSpec, always, bad, bool_p, u64_p};
use crate::voiceover::InputFormat;
use crate::{EngineError, Result, Session};

/// One RGBA8 picture, straight alpha, rows from the top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A capture source the host can list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub detail: String,
}

/// A normalized rectangle of the source (`x`, `y`, `width`, `height` in 0..1).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Region {
    fn checked(self) -> Self {
        let width = self.width.clamp(0.01, 1.0);
        let height = self.height.clamp(0.01, 1.0);
        let x = self.x.clamp(0.0, 1.0 - width);
        let y = self.y.clamp(0.0, 1.0 - height);
        Self { x, y, width, height }
    }

    fn is_full(self) -> bool {
        self.x <= 0.0001 && self.y <= 0.0001 && self.width >= 0.9999 && self.height >= 0.9999
    }
}

/// A camera source the host can list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraInfo {
    pub id: String,
    pub name: String,
    pub detail: String,
}

/// The OS camera side of capture. Installed by the desktop app; headless sessions use the
/// synthetic camera (`cameraDevice: "synthetic"`).
pub trait CameraBackend: Send + Sync {
    fn sources(&self) -> Vec<CameraInfo>;
    fn grab(&self, device: &str, max_width: u32, max_height: u32, index: u64) -> std::result::Result<Frame, String>;
}

/// The application in front of the user, as far as the host can tell (used by scene triggers).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveApp {
    /// Stable application id: bundle identifier on macOS, executable name elsewhere.
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
}

/// One 8-bit person matte aligned with a camera frame (`data.len() == width * height`; 255 is
/// subject, 0 is background).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatteFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// OS person segmentation for the camera matte. Installed by the host; when absent or
/// unavailable the capture UI and `capture.status` report the reason and the matte stays off.
pub trait CameraMatteBackend: Send + Sync {
    /// Why the backend cannot segment right now, or `Ok(())` when it can.
    fn available(&self) -> std::result::Result<(), String>;
    /// One matte for `frame` (same width and height); `index` is the camera frame counter.
    fn matte(&self, frame: &Frame, index: u64) -> std::result::Result<MatteFrame, String>;
}

/// A deterministic matte backend for headless runs and tests: the subject is a soft ellipse in
/// the middle of the camera frame. Not installed automatically on real cameras.
pub struct SyntheticMatte;

impl CameraMatteBackend for SyntheticMatte {
    fn available(&self) -> std::result::Result<(), String> {
        Ok(())
    }
    fn matte(&self, frame: &Frame, _index: u64) -> std::result::Result<MatteFrame, String> {
        if frame.width == 0 || frame.height == 0 || frame.rgba.len() < frame.width as usize * frame.height as usize * 4 {
            return Err("invalid camera frame for matte".into());
        }
        let (w, h) = (frame.width.max(1) as f32, frame.height.max(1) as f32);
        let mut data = vec![0u8; frame.width as usize * frame.height as usize];
        for y in 0..frame.height {
            for x in 0..frame.width {
                let nx = (x as f32 + 0.5 - w * 0.5) / (w * 0.3);
                let ny = (y as f32 + 0.5 - h * 0.5) / (h * 0.42);
                let d = (nx * nx + ny * ny).sqrt();
                data[(y * frame.width + x) as usize] = (((1.15 - d) / 0.3).clamp(0.0, 1.0) * 255.0) as u8;
            }
        }
        Ok(MatteFrame { width: frame.width, height: frame.height, data })
    }
}

/// One cursor sample/event collected during a capture, in normalized source coordinates.
pub use filmcraft_project::{CursorEvent, KeyEvent, ZoomEvent};

/// One left-button click seen by a host event tap, with the normalized source position and the
/// instant it happened. Backends that observe clicks between video frames return these from
/// [`CaptureBackend::clicks`].
#[derive(Clone, Copy, Debug)]
pub struct ClickObs {
    pub at: web_time::Instant,
    pub x: f32,
    pub y: f32,
    pub down: bool,
}

/// One key press observed by a host event tap, on the `Instant` clock.
#[derive(Clone, Debug)]
pub struct KeyObs {
    pub at: web_time::Instant,
    pub text: String,
}

/// The OS side of screen capture: which displays there are and how to grab one now. Installed by
/// the desktop app; `filmcraft-platform` holds the FFI and this crate never depends on it.
pub trait CaptureBackend: Send + Sync {
    fn sources(&self) -> Vec<SourceInfo>;
    /// A frame of `source` scaled to fit `max_width` × `max_height` with its aspect kept.
    fn grab(&self, source: &str, max_width: u32, max_height: u32) -> std::result::Result<Frame, String>;

    /// The cursor inside `source` as `(x, y, button_down)` in normalized source coordinates, when
    /// the host can read it.
    fn cursor(&self, _source: &str) -> Option<(f32, f32, bool)> {
        None
    }

    /// Left-button clicks observed by the host since the previous call, in normalized source
    /// coordinates and chronological order. Backends with an event tap override this so quick
    /// clicks between video frames are not missed.
    fn clicks(&self, _source: &str) -> Vec<ClickObs> {
        Vec::new()
    }

    /// Key presses observed by the host since the previous call, oldest first. Backends with a
    /// keyboard event tap override this for keystroke callouts; empty when unavailable.
    fn keys(&self) -> Vec<KeyObs> {
        Vec::new()
    }

    /// Whether [`clicks`](Self::clicks) is fed by a working event tap. When false the recorder
    /// derives down/up events from the sampled cursor button state each frame.
    fn click_tap(&self) -> bool {
        false
    }

    /// The application in front, when the host can observe it (macOS NSWorkspace; synthetic test
    /// backends override this). `None` disables active-application scene triggers.
    fn active_app(&self) -> Option<ActiveApp> {
        None
    }

    /// Tells the backend the frame rate the capture will ask for, so a continuous source can pace
    /// itself instead of delivering frames nobody consumes.
    fn set_fps(&self, _fps: u32) {}

    /// A frame of `source` cropped to `region` (normalized) then scaled to fit the box. Backends
    /// that can crop natively override this.
    fn grab_region(&self, source: &str, max_width: u32, max_height: u32, region: Option<Region>) -> std::result::Result<Frame, String> {
        let frame = self.grab(source, max_width, max_height)?;
        match region {
            Some(r) if !r.is_full() => crop_and_fit(&frame, r.checked(), max_width, max_height),
            _ => Ok(frame),
        }
    }
}

/// Configuration of a host GPU capture pipeline (macOS: Metal composition + VideoToolbox zero-copy
/// encoding of the IOSurface-backed output pixel buffer). `codec` is `"h264"` or `"hevc"`.
#[derive(Clone, Debug)]
pub struct GpuCaptureSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: String,
    pub bitrate_kbps: u32,
    pub keyframe_interval: u32,
}

/// One compressed packet from a GPU capture pipeline.
#[derive(Clone, Debug)]
pub struct GpuPacket {
    pub data: Vec<u8>,
    pub key: bool,
}

/// One GPU-composed frame ready for muxing.
#[derive(Debug)]
pub struct GpuFrame {
    pub packets: Vec<GpuPacket>,
    pub sample_entry: filmcraft_isobmff::SampleEntry,
    pub timescale: u32,
    pub preview: Option<Frame>,
}

/// A running GPU compositor + hardware encoder session, installed by the host.
pub trait GpuCaptureSession: Send {
    /// Composes and encodes `scene` as frame `index`; `want_preview` asks for the small live preview.
    fn encode_scene(&mut self, scene: &CaptureScene, index: u64, want_preview: bool) -> std::result::Result<GpuFrame, String>;
    /// Finishes frames the hardware encoder still holds.
    fn flush(&mut self) -> std::result::Result<Vec<GpuPacket>, String>;
    fn hardware(&self) -> bool;
    fn encoder_name(&self) -> &str;
    fn codec(&self) -> &str;
}

/// The host's GPU capture pipeline factory (macOS Metal + VideoToolbox).
pub trait GpuCaptureBackend: Send + Sync {
    fn start(&self, spec: GpuCaptureSpec) -> std::result::Result<Box<dyn GpuCaptureSession>, String>;
}

/// What the Capture panel and the commands configure.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// A source id from [`Capture::sources`]; empty picks the host's first screen, else the test pattern.
    pub source: String,
    /// Largest width and height the captured picture may take; the display's aspect is kept.
    pub width: u32,
    pub height: u32,
    /// Frames per second the capture thread aims for (1..=60).
    pub fps: u32,
    /// JPEG quality of the recorded pictures (1..=100).
    pub quality: u8,
    /// Create and open a sequence with the recording when it stops (or append to `target_sequence`).
    pub auto_sequence: bool,
    /// Existing sequence to append the recording to when `auto_sequence` is on; `None` creates a
    /// new sequence.
    #[serde(default)]
    pub target_sequence: Option<u64>,
    /// Video track of `target_sequence` to append the screen clip to; `None` uses its first video
    /// track.
    #[serde(default)]
    pub target_track: Option<u64>,
    /// Normalized region of the source; `None` records the whole source.
    #[serde(default)]
    pub region: Option<Region>,
    /// A microphone device (`""` = none, `"synthetic"` = the test tone, else a device name).
    #[serde(default)]
    pub microphone: String,
    /// Capture the system's output audio.
    #[serde(default)]
    pub system_audio: bool,
    #[serde(default = "one")]
    pub mic_gain: f32,
    #[serde(default = "one")]
    pub system_gain: f32,
    /// Countdown before capture begins (0 = start at once).
    #[serde(default)]
    pub countdown_seconds: u32,
    /// Play a cue during the countdown (the host may mix a beep).
    #[serde(default = "yes")]
    pub countdown_sound: bool,
    /// Show the cursor in the live preview and in the take's editable Cursor Effects.
    #[serde(default = "yes")]
    pub cursor_visible: bool,
    #[serde(default = "one")]
    pub cursor_scale: f32,
    /// Ring the cursor on clicks.
    #[serde(default = "yes")]
    pub click_highlight: bool,
    /// `"off"`, `"click"`, `"follow"` or `"action"`: zoom on clicks, follow the cursor, or react
    /// to clicks, drags and keys.
    #[serde(default = "default_zoom_mode")]
    pub zoom_mode: String,
    #[serde(default = "default_zoom_factor")]
    pub zoom_factor: f32,
    #[serde(default = "default_zoom_duration")]
    pub zoom_duration_seconds: f32,
    /// In `action` zoom mode, also pulse on recorded key presses.
    #[serde(default)]
    pub zoom_action_keys: bool,
    /// Cursor position smoothing window in seconds (0 = raw samples).
    #[serde(default)]
    pub cursor_smoothing: f32,
    /// Hide the drawn pointer after this many stationary seconds (0 = never).
    #[serde(default)]
    pub cursor_idle_hide: f32,
    /// Draw key presses recorded during the take as on-screen callouts.
    #[serde(default)]
    pub keystroke_callouts: bool,
    /// `0` box, `1` pill, `2` text only.
    #[serde(default)]
    pub keystroke_style: u32,
    /// `0` bottom centre, `1` bottom left, `2` bottom right, `3` top left, `4` top right.
    #[serde(default)]
    pub keystroke_position: u32,
    #[serde(default = "default_keystroke_size")]
    pub keystroke_size: f32,
    #[serde(default = "default_keystroke_opacity")]
    pub keystroke_opacity: f32,
    /// Only show shortcut/special keys, not plain typing.
    #[serde(default)]
    pub keystroke_shortcuts_only: bool,
    /// Record the camera as a second movie and place it on a `Camera` track.
    #[serde(default)]
    pub camera: bool,
    /// `"synthetic"` or a camera device id from [`CameraBackend::sources`].
    #[serde(default)]
    pub camera_device: String,
    /// Largest camera picture recorded (the webcam is scaled to fit).
    #[serde(default = "default_camera_width")]
    pub camera_width: u32,
    #[serde(default = "default_camera_height")]
    pub camera_height: u32,
    /// JPEG quality of the camera film (1..=100).
    #[serde(default = "default_camera_quality")]
    pub camera_quality: u8,
    /// Width of the camera bubble as a percentage of the sequence width (10..=50).
    #[serde(default = "default_camera_size")]
    pub camera_size: f32,
    /// `topRight`, `topLeft`, `bottomRight` or `bottomLeft`.
    #[serde(default = "default_camera_corner")]
    pub camera_corner: String,
    /// Camera background mode: `off`, `blur` or `remove` (replace with `camera_matte_background`).
    #[serde(default = "default_camera_matte")]
    pub camera_matte: String,
    /// Background colour for `remove` mode (sRGB RGBA 0..1).
    #[serde(default = "default_camera_matte_background")]
    pub camera_matte_background: [f32; 4],
    /// Blur strength (radius in pixels at sequence resolution, 0..=100).
    #[serde(default = "default_camera_matte_blur")]
    pub camera_matte_blur: f32,
    /// Matte edge feather (0..=0.5).
    #[serde(default = "default_camera_matte_feather")]
    pub camera_matte_feather: f32,
    /// Rotate the recording into a new complete movie file every this many seconds (0 = one file).
    #[serde(default = "default_segment_seconds")]
    pub segment_seconds: f64,
    /// `"auto"`, `"mjpeg"`, `"h264"` or `"hevc"`.
    #[serde(default = "default_codec")]
    pub codec: String,
    /// Allow the hardware encoder for H.264/HEVC; off uses the software encoder (or MJPEG for auto).
    #[serde(default = "yes")]
    pub hardware_encoding: bool,
    /// Use the host's GPU compositor and zero-copy encoder path when it is available (default on).
    #[serde(default = "yes")]
    pub gpu_compositing: bool,
    #[serde(default = "default_bitrate")]
    pub bitrate_kbps: u32,
    /// Assisted edit: cut silences after stopping.
    #[serde(default)]
    pub assist_cut_silences: bool,
    /// Shortest silence cut (seconds).
    #[serde(default = "default_silence_seconds")]
    pub assist_silence_seconds: f64,
    /// Assisted edit: cut long inactive pauses after stopping.
    #[serde(default)]
    pub assist_cut_pauses: bool,
    /// Shortest idle pause cut (seconds).
    #[serde(default = "default_pause_seconds")]
    pub assist_pause_seconds: f64,
    /// Assisted edit: transcribe and create captions with the animated style.
    #[serde(default)]
    pub assist_captions: bool,
    #[serde(default = "default_caption_style")]
    pub assist_caption_style: String,
    #[serde(default = "default_highlight")]
    pub assist_highlight_color: String,
    /// Assisted edit: create a vertical reframed sequence.
    #[serde(default)]
    pub assist_vertical: bool,
    #[serde(default = "default_vertical_width")]
    pub assist_vertical_width: u32,
    #[serde(default = "default_vertical_height")]
    pub assist_vertical_height: u32,
    /// Assisted edit: add chapter markers.
    #[serde(default)]
    pub assist_chapters: bool,
    /// Assisted edit: reduce noise on the captured audio with the DeNoise effect.
    #[serde(default)]
    pub assist_denoise: bool,
    /// DeNoise amount (0..=100).
    #[serde(default = "default_denoise_amount")]
    pub assist_denoise_amount: f64,
    /// `microphone`, `system` or `both`: which captured audio tracks get cleaned up.
    #[serde(default = "default_denoise_on")]
    pub assist_denoise_on: String,
    /// Assisted edit: normalise captured audio to the loudness target.
    #[serde(default)]
    pub assist_normalize: bool,
}

fn default_pause_seconds() -> f64 {
    1.0
}
fn default_denoise_amount() -> f64 {
    40.0
}
fn default_denoise_on() -> String {
    "microphone".into()
}
fn default_silence_seconds() -> f64 {
    0.5
}
fn default_caption_style() -> String {
    "highlight".into()
}
fn default_highlight() -> String {
    "#ffcc00".into()
}
fn default_vertical_width() -> u32 {
    1080
}
fn default_vertical_height() -> u32 {
    1920
}

fn default_codec() -> String {
    "auto".into()
}
fn default_bitrate() -> u32 {
    12_000
}
fn default_camera_width() -> u32 {
    1280
}
fn default_camera_height() -> u32 {
    720
}
fn default_camera_quality() -> u8 {
    80
}
fn default_camera_size() -> f32 {
    24.0
}
fn default_camera_corner() -> String {
    "topRight".into()
}

fn default_camera_matte() -> String {
    "off".into()
}
fn default_camera_matte_background() -> [f32; 4] {
    [0.06, 0.08, 0.12, 1.0]
}
fn default_camera_matte_blur() -> f32 {
    30.0
}
fn default_camera_matte_feather() -> f32 {
    0.05
}

fn default_segment_seconds() -> f64 {
    30.0
}

fn default_zoom_mode() -> String {
    "off".into()
}
fn default_zoom_factor() -> f32 {
    1.8
}
fn default_keystroke_size() -> f32 {
    1.0
}
fn default_keystroke_opacity() -> f32 {
    80.0
}
fn default_zoom_duration() -> f32 {
    0.6
}

fn one() -> f32 {
    1.0
}
fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            source: String::new(),
            width: 1280,
            height: 720,
            fps: 15,
            quality: 80,
            auto_sequence: true,
            target_sequence: None,
            target_track: None,
            region: None,
            microphone: String::new(),
            system_audio: false,
            mic_gain: 1.0,
            system_gain: 1.0,
            countdown_seconds: 0,
            countdown_sound: true,
            cursor_visible: true,
            cursor_scale: 1.0,
            click_highlight: true,
            zoom_mode: "off".into(),
            zoom_factor: 1.8,
            zoom_duration_seconds: 0.6,
            zoom_action_keys: false,
            cursor_smoothing: 0.0,
            cursor_idle_hide: 0.0,
            keystroke_callouts: false,
            keystroke_style: 0,
            keystroke_position: 0,
            keystroke_size: 1.0,
            keystroke_opacity: 80.0,
            keystroke_shortcuts_only: false,
            camera: false,
            camera_device: String::new(),
            camera_width: 1280,
            camera_height: 720,
            camera_quality: 80,
            camera_size: 24.0,
            camera_corner: "topRight".into(),
            camera_matte: "off".into(),
            camera_matte_background: [0.06, 0.08, 0.12, 1.0],
            camera_matte_blur: 30.0,
            camera_matte_feather: 0.05,
            segment_seconds: 30.0,
            codec: "auto".into(),
            hardware_encoding: true,
            gpu_compositing: true,
            bitrate_kbps: 12_000,
            assist_cut_silences: false,
            assist_silence_seconds: 0.5,
            assist_cut_pauses: false,
            assist_pause_seconds: 1.0,
            assist_captions: false,
            assist_caption_style: "highlight".into(),
            assist_highlight_color: "#ffcc00".into(),
            assist_vertical: false,
            assist_vertical_width: 1080,
            assist_vertical_height: 1920,
            assist_chapters: false,
            assist_denoise: false,
            assist_denoise_amount: 40.0,
            assist_denoise_on: "microphone".into(),
            assist_normalize: false,
        }
    }
}

impl Settings {
    /// The usable form of these settings, clamped to what capture supports.
    pub(crate) fn checked(mut self) -> Self {
        self.width = self.width.clamp(16, 3840) & !1;
        self.height = self.height.clamp(16, 2160) & !1;
        self.fps = self.fps.clamp(1, 60);
        self.quality = self.quality.clamp(1, 100);
        self.mic_gain = self.mic_gain.clamp(0.0, 2.0);
        self.system_gain = self.system_gain.clamp(0.0, 2.0);
        self.countdown_seconds = self.countdown_seconds.min(10);
        self.region = self.region.map(Region::checked);
        self.cursor_scale = self.cursor_scale.clamp(0.25, 4.0);
        self.zoom_factor = self.zoom_factor.clamp(1.0, 4.0);
        self.zoom_duration_seconds = self.zoom_duration_seconds.clamp(0.1, 5.0);
        if !matches!(self.zoom_mode.as_str(), "click" | "follow" | "action") {
            self.zoom_mode = "off".into();
        }
        self.cursor_smoothing = if self.cursor_smoothing.is_finite() { self.cursor_smoothing.clamp(0.0, 1.0) } else { 0.0 };
        self.cursor_idle_hide = if self.cursor_idle_hide.is_finite() { self.cursor_idle_hide.clamp(0.0, 10.0) } else { 0.0 };
        self.keystroke_style = self.keystroke_style.min(2);
        self.keystroke_position = self.keystroke_position.min(4);
        self.keystroke_size = if self.keystroke_size.is_finite() { self.keystroke_size.clamp(0.5, 2.5) } else { 1.0 };
        self.keystroke_opacity = if self.keystroke_opacity.is_finite() { self.keystroke_opacity.clamp(0.0, 100.0) } else { 80.0 };
        if self.target_sequence == Some(0) {
            self.target_sequence = None;
        }
        if self.target_track == Some(0) {
            self.target_track = None;
        }
        self.segment_seconds = if self.segment_seconds <= 0.0 { 0.0 } else { self.segment_seconds.clamp(0.25, 3600.0) };
        if !matches!(self.codec.as_str(), "auto" | "mjpeg" | "h264" | "hevc") {
            self.codec = "auto".into();
        }
        self.bitrate_kbps = self.bitrate_kbps.clamp(100, 200_000);
        self.camera_width = (self.camera_width.clamp(64, 3840) & !1).max(2);
        self.camera_height = (self.camera_height.clamp(64, 2160) & !1).max(2);
        self.camera_quality = self.camera_quality.clamp(1, 100);
        self.camera_size = self.camera_size.clamp(10.0, 50.0);
        if !matches!(self.camera_corner.as_str(), "topRight" | "topLeft" | "bottomRight" | "bottomLeft") {
            self.camera_corner = "topRight".into();
        }
        if !matches!(self.camera_matte.as_str(), "off" | "blur" | "remove") {
            self.camera_matte = "off".into();
        }
        if !self.camera_matte_background.iter().all(|v| v.is_finite()) {
            self.camera_matte_background = [0.06, 0.08, 0.12, 1.0];
        }
        self.camera_matte_background = self.camera_matte_background.map(|v| v.clamp(0.0, 1.0));
        self.camera_matte_blur = if self.camera_matte_blur.is_finite() { self.camera_matte_blur.clamp(0.0, 100.0) } else { 30.0 };
        self.camera_matte_feather = if self.camera_matte_feather.is_finite() { self.camera_matte_feather.clamp(0.0, 0.5) } else { 0.05 };
        self.assist_silence_seconds = self.assist_silence_seconds.clamp(0.05, 60.0);
        self.assist_pause_seconds = if self.assist_pause_seconds.is_finite() { self.assist_pause_seconds.clamp(0.2, 30.0) } else { 1.0 };
        self.assist_denoise_amount = if self.assist_denoise_amount.is_finite() { self.assist_denoise_amount.clamp(0.0, 100.0) } else { 40.0 };
        if !matches!(self.assist_denoise_on.as_str(), "microphone" | "system" | "both") {
            self.assist_denoise_on = "microphone".into();
        }
        self.assist_vertical_width = (self.assist_vertical_width.clamp(16, 3840) & !1).max(2);
        self.assist_vertical_height = (self.assist_vertical_height.clamp(16, 3840) & !1).max(2);
        self
    }

    /// Whether any audio source is configured.
    pub fn wants_audio(&self) -> bool {
        !self.microphone.is_empty() || self.system_audio
    }
}

/// Global capture shortcut chord strings; empty turns one off.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureShortcuts {
    pub start: String,
    pub pause_resume: String,
    pub stop: String,
    pub discard: String,
    pub next_scene: String,
    pub previous_scene: String,
    /// Place a marker during a recording.
    pub marker: String,
}

/// One saved capture configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturePreset {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub settings: Settings,
}

/// Capture panel layout saved with the capture preferences: column widths in points (0 uses the
/// default share) and whether the scenes/layers column or the inspector is collapsed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CapturePanelPrefs {
    pub left_width: f32,
    pub inspector_width: f32,
    pub left_collapsed: bool,
    pub inspector_collapsed: bool,
}

/// Capture preferences saved beside the other preference sections.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CapturePrefs {
    pub shortcuts: CaptureShortcuts,
    /// The Capture panel's settings, remembered across launches.
    pub settings: Settings,
    /// Capture scenes (layered sources); empty means the default scene built from `settings`.
    pub scenes: Vec<CaptureScene>,
    /// Active scene id; `None` selects the default scene or the first stored scene.
    pub active_scene: Option<u64>,
    /// Saved capture presets (settings + active scene).
    pub presets: Vec<CapturePreset>,
    /// User capture layout templates (the built-in ones live in code).
    #[serde(default)]
    pub layouts: Vec<CaptureLayout>,
    /// Capture panel layout: remembered column widths and collapsed sides.
    #[serde(default)]
    pub panel: CapturePanelPrefs,
}

const MAX_CAPTURE_PRESETS: usize = 32;

fn valid_preset_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(bad("capture.preset", "preset name must not be empty"));
    }
    if name.len() > 120 {
        return Err(bad("capture.preset", "preset name is too long (120 bytes at most)"));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(bad("capture.preset", "preset name contains control characters"));
    }
    Ok(name.to_string())
}

fn presets_json(presets: &[CapturePreset]) -> Value {
    let cleaned: Vec<Value> = presets
        .iter()
        .filter_map(|p| {
            let name = p.name.trim();
            if name.is_empty() {
                return None;
            }
            Some(json!({"id": p.id, "name": name, "settings": p.settings.clone().checked()}))
        })
        .collect();
    json!({"presets": cleaned})
}

fn presets_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(presets_json(&s.prefs.capture.presets))
}

fn preset_save_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.preset.save";
    if s.capture.recording() {
        return Err(bad(CMD, "capture presets cannot be changed while a capture is recording"));
    }
    let name = valid_preset_name(p.get("name").and_then(Value::as_str).ok_or_else(|| bad(CMD, "need `name`"))?)?;
    let replace_id = u64_p(p, "id");
    let mut presets = s.prefs.capture.presets.clone();
    if let Some(id) = replace_id
        && !presets.iter().any(|p| p.id == id)
    {
        return Err(bad(CMD, format!("no capture preset {id}")));
    }
    if presets.iter().any(|p| p.id != replace_id.unwrap_or(0) && p.name.eq_ignore_ascii_case(&name)) {
        return Err(bad(CMD, format!("a capture preset named `{name}` already exists")));
    }
    if replace_id.is_none() && presets.len() >= MAX_CAPTURE_PRESETS {
        return Err(bad(CMD, format!("capture presets are limited to {MAX_CAPTURE_PRESETS}")));
    }
    let id = match replace_id {
        Some(id) => id,
        None => presets.iter().map(|p| p.id).max().unwrap_or(0).saturating_add(1).max(1),
    };
    let preset = CapturePreset { id, name: name.clone(), settings: s.capture.settings.clone().checked() };
    match presets.iter_mut().find(|p| p.id == id) {
        Some(slot) => *slot = preset.clone(),
        None => presets.push(preset.clone()),
    }
    let mut all = s.prefs.clone();
    all.capture.presets = presets;
    s.set_prefs(all).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
    Ok(json!({"preset": {"id": preset.id, "name": preset.name, "settings": preset.settings}, "presets": presets_json(&s.prefs.capture.presets)["presets"]}))
}

fn preset_apply_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.preset.apply";
    if s.capture.recording() {
        return Err(bad(CMD, "capture settings cannot change while a capture is recording"));
    }
    let id = u64_p(p, "id").or_else(|| u64_p(p, "preset")).ok_or_else(|| bad(CMD, "need `id`"))?;
    let preset = s.prefs.capture.presets.iter().find(|p| p.id == id).cloned().ok_or_else(|| bad(CMD, format!("no capture preset {id}")))?;
    let next = preset.settings.clone().checked();
    remember_capture_settings(s, &next)?;
    s.capture.settings = next.clone();
    Ok(json!({"applied": preset.id, "name": preset.name, "settings": next}))
}

fn preset_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.preset.remove";
    let id = u64_p(p, "id").ok_or_else(|| bad(CMD, "need `id`"))?;
    let before = s.prefs.capture.presets.len();
    let presets: Vec<CapturePreset> = s.prefs.capture.presets.iter().filter(|p| p.id != id).cloned().collect();
    if presets.len() == before {
        return Err(bad(CMD, format!("no capture preset {id}")));
    }
    let mut all = s.prefs.clone();
    all.capture.presets = presets;
    s.set_prefs(all).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
    Ok(json!({"removed": true, "presets": presets_json(&s.prefs.capture.presets)["presets"]}))
}

/// One marker placed during a recording, in active capture ticks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureMarker {
    pub time: Tick,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

struct ManifestRecord<'a> {
    cursor_events: &'a [CursorEvent],
    key_events: &'a [KeyEvent],
    markers: &'a [CaptureMarker],
    partial: Option<&'a PartialSegment>,
}

/// The last finished take, as `capture.status` reports it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Take {
    pub path: String,
    pub frames: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration: Tick,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<u64>,
    #[serde(default)]
    pub audio: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_item: Option<u64>,
    #[serde(default)]
    pub events: usize,
    #[serde(default)]
    pub keystrokes: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<CaptureMarker>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effects_path: Option<String>,
    #[serde(default)]
    pub codec: String,
    #[serde(default)]
    pub encoder: String,
    #[serde(default)]
    pub hardware: bool,
    /// The capture settings the take was recorded with, for reusing them on the next take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
}

#[derive(Default)]
struct Progress {
    frames: u64,
    width: u32,
    height: u32,
    error: Option<String>,
    /// Seconds left in the countdown (0 once capturing).
    countdown: u32,
    /// Current input peak per audio source, keyed by kind (`microphone`, `system`).
    levels: Vec<(String, Vec<f32>)>,
    /// Audio kinds actually captured.
    audio_kinds: Vec<String>,
    /// Wall-clock duration captured so far (excluding pauses and the countdown).
    elapsed: Tick,
    /// A small recent frame for the live preview while recording.
    preview: Option<Frame>,
    /// Cursor events collected so far.
    events: usize,
    /// Key presses collected so far.
    keystrokes: usize,
    /// Markers placed during the take so far.
    markers: Vec<CaptureMarker>,
    camera: bool,
    codec: String,
    encoder: String,
    hardware: bool,
    fallback_reason: Option<String>,
    /// Target frames skipped because composing/encoding ran behind the cadence.
    dropped_frames: u64,
    /// Smoothed frame work in milliseconds.
    frame_ms: f32,
    /// Whether frame work stays above the cadence budget or frames were dropped.
    overload: bool,
    /// `"gpu"` (Metal + VideoToolbox zero-copy) or `"cpu"`.
    pipeline: String,
    /// Why the GPU pipeline was not used, when the host offered one and it failed to start.
    pipeline_reason: Option<String>,
    /// Scene currently recorded (manual or switched by an active-application trigger).
    active_scene: Option<u64>,
    /// Why the scene last changed (active application trigger).
    scene_reason: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
struct Active {
    handle: Option<std::thread::JoinHandle<std::result::Result<Finished, String>>>,
    stop: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    progress: Arc<Mutex<Progress>>,
    path: String,
    camera_path: Option<String>,
    manifest_path: String,
    settings: Settings,
    /// Scene currently recorded, swapped when the active scene changes live.
    scene: Arc<Mutex<CaptureScene>>,
    /// All scenes the recorder can switch to on active-application triggers.
    scenes: Arc<Mutex<Vec<CaptureScene>>>,
    /// Marker requests from `capture.marker`, timestamped by the recorder on the active clock.
    marker_requests: Arc<Mutex<Vec<String>>>,
}

/// One finished movie segment on disk (the whole take when it did not rotate).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SegmentDone {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    camera_path: Option<String>,
    frames: u64,
    width: u32,
    height: u32,
    duration: Tick,
    audio: bool,
    camera: bool,
}

/// The segment being recorded when a take was interrupted, reconstructible from its recovery log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartialSegment {
    index: u32,
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    camera_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    log: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    camera_log: Option<String>,
}

fn partial_log_path(movie_path: &str) -> String {
    format!("{movie_path}.partial")
}

#[cfg(not(target_arch = "wasm32"))]
struct Finished {
    frames: u64,
    width: u32,
    height: u32,
    /// Audio track kinds captured, in movie audio-stream order.
    audio: Vec<String>,
    /// Wall-clock length of the take (excluding the countdown and pauses).
    duration: Tick,
    camera: bool,
    cursor_events: Vec<CursorEvent>,
    key_events: Vec<KeyEvent>,
    markers: Vec<CaptureMarker>,
    segments: Vec<SegmentDone>,
    codec: String,
    encoder: String,
    hardware: bool,
    fallback_reason: Option<String>,
}

/// The path of segment `n` (1-based): `Capture 1.mov`, `Capture 1-2.mov`, ...
fn segment_path(base: &str, n: u32) -> String {
    if n <= 1 {
        return base.to_string();
    }
    let p = std::path::Path::new(base);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("Capture");
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("mov");
    let name = format!("{stem}-{n}.{ext}");
    p.with_file_name(name).to_string_lossy().into_owned()
}

fn manifest_path_for(base: &str) -> String {
    format!("{base}.take.json")
}

/// Writes the recovery manifest atomically (`tmp` then rename).
fn write_manifest_file(path: &str, doc: &Value) -> std::result::Result<(), String> {
    let tmp = format!("{path}.tmp");
    let bytes = serde_json::to_vec_pretty(doc).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes).map_err(|e| format!("{tmp}: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{path}: {e}"))
}

/// Header of a `<camera movie>.matte` sidecar (see `crates/render/src/camera_matte.rs`).
pub(crate) fn camera_matte_header(width: u32, height: u32, fps: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(17);
    out.extend_from_slice(b"FCMT");
    out.push(1);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&fps.to_le_bytes());
    out
}

fn manifest_doc(base: &str, settings: &Settings, segments: &[SegmentDone], audio_kinds: &[String], record: ManifestRecord<'_>) -> Value {
    json!({
        "version": 1,
        "active": true,
        "base": base,
        "settings": settings,
        "audioKinds": audio_kinds,
        "segments": segments,
        "cursorEvents": record.cursor_events,
        "keyEvents": record.key_events,
        "markers": record.markers,
        "partial": record.partial,
    })
}

/// The capture facility held by the session.
#[derive(Default)]
pub struct Capture {
    pub settings: Settings,
    /// Stored capture scenes; empty uses the default scene derived from `settings`.
    pub scenes: Vec<CaptureScene>,
    /// Active scene id; `None` selects the default scene or the first stored scene.
    pub active_scene: Option<u64>,
    backend: Option<Arc<dyn CaptureBackend>>,
    gpu: Option<Arc<dyn GpuCaptureBackend>>,
    audio: Option<Arc<dyn CaptureAudioBackend>>,
    camera: Option<Arc<dyn CameraBackend>>,
    matte: Option<Arc<dyn CameraMatteBackend>>,
    #[cfg(not(target_arch = "wasm32"))]
    active: Option<Active>,
    last_error: Option<String>,
    pub last: Option<Take>,
    /// Recent finished takes, newest first (bounded).
    pub recent: Vec<Take>,
}

/// How many finished takes the Capture panel remembers.
const RECENT_TAKES: usize = 8;

impl Capture {
    /// Installs the host's screen capture; called once by the desktop app.
    pub fn install_backend(&mut self, backend: Arc<dyn CaptureBackend>) {
        self.backend = Some(backend);
    }

    /// Installs the host's GPU compositor + zero-copy encoder pipeline; called once by the desktop app.
    pub fn install_gpu_backend(&mut self, backend: Arc<dyn GpuCaptureBackend>) {
        self.gpu = Some(backend);
    }

    /// Installs the host's microphone/system-audio capture; called once by the desktop app.
    pub fn install_audio_backend(&mut self, backend: Arc<dyn CaptureAudioBackend>) {
        self.audio = Some(backend);
    }

    /// Installs the host's camera capture; called once by the desktop app.
    pub fn install_camera_backend(&mut self, backend: Arc<dyn CameraBackend>) {
        self.camera = Some(backend);
    }

    /// Installs the host's camera matte backend (person segmentation for background blur or
    /// removal). Without one `cameraMatte` is refused with a clear reason.
    pub fn install_matte_backend(&mut self, backend: Arc<dyn CameraMatteBackend>) {
        self.matte = Some(backend);
    }

    /// Whether the camera matte backend can run, and why not.
    pub fn matte_availability(&self) -> std::result::Result<(), String> {
        match &self.matte {
            Some(backend) => backend.available(),
            None => Err("camera background matte is not available on this system".into()),
        }
    }

    /// The camera sources the host lists, plus the synthetic camera.
    pub fn camera_sources(&self) -> Vec<CameraInfo> {
        let mut list = self.camera.as_ref().map(|b| b.sources()).unwrap_or_default();
        list.push(CameraInfo { id: "synthetic".into(), name: "Test camera".into(), detail: "Generated picture for tests and automation".into() });
        list
    }

    /// The sources the host lists, plus the synthetic pattern used by headless sessions and tests.
    pub fn sources(&self) -> Vec<SourceInfo> {
        let mut list = self.backend.as_ref().map(|b| b.sources()).unwrap_or_default();
        list.push(SourceInfo {
            id: "synthetic".into(),
            kind: "test".into(),
            name: "Test pattern".into(),
            detail: "Generated frames for tests and automation".into(),
        });
        list
    }

    /// The audio sources the host lists, plus the synthetic microphone and system audio.
    pub fn audio_sources(&self) -> Vec<AudioSourceInfo> {
        let mut list = self.audio.as_ref().map(|b| b.sources()).unwrap_or_default();
        list.push(SyntheticAudio::info("microphone"));
        list.push(SyntheticAudio::info("system"));
        list
    }

    /// Whether a recording is running (or waiting to be stopped after an error).
    pub fn recording(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.active.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// The effective source id: the chosen one when it names a listed source or the synthetic
    /// pattern, else the host's first screen, else the synthetic pattern.
    fn resolved_source(&self) -> String {
        let listed = self.sources();
        if !self.settings.source.is_empty() && listed.iter().any(|s| s.id == self.settings.source) {
            return self.settings.source.clone();
        }
        listed.iter().find(|s| s.kind == "screen").map(|s| s.id.clone()).unwrap_or_else(|| "synthetic".into())
    }

    /// The implicit default scene mirroring the capture settings (source and region).
    pub fn default_scene(&self) -> CaptureScene {
        CaptureScene::from_settings(&self.settings, &self.resolved_source())
    }

    /// The scenes that can be recorded: the stored scenes, or the default scene when none are stored.
    pub fn scenes(&self) -> Vec<CaptureScene> {
        if self.scenes.is_empty() { vec![self.default_scene()] } else { self.scenes.clone() }
    }

    /// The id of the active scene, falling back to the first scene when no stored id matches.
    pub fn active_scene_id(&self) -> u64 {
        let scenes = self.scenes();
        let first = scenes.first().map(|s| s.id).unwrap_or(scene::DEFAULT_SCENE_ID);
        let wanted = self.active_scene.unwrap_or(first);
        if scenes.iter().any(|s| s.id == wanted) { wanted } else { first }
    }

    /// The scene the next recorded frame uses.
    pub fn active_scene(&self) -> CaptureScene {
        let id = self.active_scene_id();
        self.scenes().into_iter().find(|s| s.id == id).unwrap_or_else(|| self.default_scene())
    }

    /// Records a finished take as the last take and in the recent-takes list.
    fn record_take(&mut self, take: Take) {
        self.last = Some(take.clone());
        self.recent.retain(|held| held.path != take.path);
        self.recent.insert(0, take);
        self.recent.truncate(RECENT_TAKES);
    }

    /// A preview picture of the source that would record next, scaled to fit `max_width` ×
    /// `max_height`. The UI calls this from its own thread at a slow cadence; it uses the same
    /// backend as recording and reports permission or platform errors the same way.
    pub fn preview(&self, max_width: u32, max_height: u32) -> std::result::Result<Frame, String> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(a) = self.active.as_ref()
            && let Some(frame) = a.progress.lock().unwrap_or_else(PoisonError::into_inner).preview.clone()
        {
            return Ok(frame);
        }
        let scene = self.active_scene();
        let width = max_width.clamp(2, 3840) & !1;
        let height = max_height.clamp(2, 2160) & !1;
        let mut settings = self.settings.clone();
        settings.width = width;
        settings.height = height;
        scene_frame(self.backend.as_deref(), self.camera.as_deref(), &settings, &scene, width, height, 0)
    }

    /// What `capture.status` reports.
    pub fn status_value(&self) -> Value {
        #[cfg(not(target_arch = "wasm32"))]
        let (
            frames,
            width,
            height,
            paused,
            countdown,
            error,
            path,
            levels,
            audio_kinds,
            duration,
            events,
            keystrokes,
            camera,
            codec,
            encoder,
            hardware,
            fallback_reason,
        ) = match &self.active {
            Some(a) => {
                let p = a.progress.lock().unwrap_or_else(PoisonError::into_inner);
                let levels: serde_json::Map<String, Value> = p.levels.iter().map(|(k, peaks)| (k.clone(), json!(peaks))).collect();
                (
                    p.frames,
                    p.width,
                    p.height,
                    a.pause.load(Ordering::Relaxed),
                    p.countdown,
                    p.error.clone(),
                    Some(a.path.clone()),
                    Value::Object(levels),
                    p.audio_kinds.clone(),
                    p.elapsed,
                    p.events,
                    p.keystrokes,
                    p.camera,
                    p.codec.clone(),
                    p.encoder.clone(),
                    p.hardware,
                    p.fallback_reason.clone(),
                )
            }
            None => (
                0,
                0,
                0,
                false,
                0,
                None,
                None,
                Value::Object(Default::default()),
                Vec::new(),
                Tick::ZERO,
                0,
                0,
                false,
                "mjpeg".into(),
                "software".into(),
                false,
                None,
            ),
        };
        #[cfg(target_arch = "wasm32")]
        let (frames, width, height, paused, countdown, error, path, levels, audio_kinds, duration, events, camera, codec, encoder, hardware, fallback_reason): (
            u64,
            u32,
            u32,
            bool,
            u32,
            Option<String>,
            Option<String>,
            Value,
            Vec<String>,
            Tick,
            usize,
            usize,
            bool,
            String,
            String,
            bool,
            Option<String>,
        ) = (
            0,
            0,
            0,
            false,
            0,
            None,
            None,
            Value::Object(Default::default()),
            Vec::new(),
            Tick::ZERO,
            0,
            0,
            false,
            "mjpeg".into(),
            "software".into(),
            false,
            None,
        );
        #[cfg(not(target_arch = "wasm32"))]
        let (dropped_frames, frame_ms, overload, pipeline, pipeline_reason) = match &self.active {
            Some(a) => {
                let p = a.progress.lock().unwrap_or_else(PoisonError::into_inner);
                let pipeline = if p.pipeline.is_empty() { "cpu".to_string() } else { p.pipeline.clone() };
                (p.dropped_frames, p.frame_ms, p.overload, pipeline, p.pipeline_reason.clone())
            }
            None => (0, 0.0, false, "cpu".to_string(), None),
        };
        #[cfg(target_arch = "wasm32")]
        let (dropped_frames, frame_ms, overload, pipeline, pipeline_reason): (u64, f32, bool, String, Option<String>) = (0, 0.0, false, "cpu".into(), None);
        #[cfg(not(target_arch = "wasm32"))]
        let markers: Vec<CaptureMarker> =
            self.active.as_ref().map(|a| a.progress.lock().unwrap_or_else(PoisonError::into_inner).markers.clone()).unwrap_or_default();
        #[cfg(target_arch = "wasm32")]
        let markers: Vec<CaptureMarker> = Vec::new();
        let fps = self.settings.fps.max(1);
        let recording = self.recording();
        let phase = if !recording {
            "idle"
        } else if countdown > 0 {
            "countdown"
        } else if paused {
            "paused"
        } else {
            "recording"
        };
        #[cfg(not(target_arch = "wasm32"))]
        let (rec_scene, scene_reason) = self
            .active
            .as_ref()
            .map(|a| {
                let p = a.progress.lock().unwrap_or_else(PoisonError::into_inner);
                (p.active_scene, p.scene_reason.clone())
            })
            .unwrap_or((None, None));
        #[cfg(target_arch = "wasm32")]
        let (rec_scene, scene_reason): (Option<u64>, Option<String>) = (None, None);
        let active_scene = rec_scene.unwrap_or_else(|| self.active_scene_id());
        let (matte_ok, matte_reason) = match self.matte_availability() {
            Ok(()) => (true, None),
            Err(reason) => (false, Some(reason)),
        };
        json!({
            "recording": recording,
            "phase": phase,
            "paused": paused,
            "countdown": countdown,
            "frames": frames,
            "width": width,
            "height": height,
            "fps": fps,
            "elapsed": duration.0,
            "elapsedSeconds": duration.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64,
            "path": path,
            "error": error.or_else(|| self.last_error.clone()),
            "settings": self.settings,
            "activeScene": active_scene,
            "sceneReason": scene_reason,
            "matteAvailable": matte_ok,
            "matteReason": matte_reason,
            "sources": self.sources(),
            "audioSources": self.audio_sources(),
            "audio": !audio_kinds.is_empty(),
            "audioTracks": audio_kinds,
            "levels": levels,
            "codec": codec,
            "encoder": encoder,
            "hardware": hardware,
            "fallbackReason": fallback_reason,
            "pipeline": pipeline,
            "pipelineReason": pipeline_reason,
            "droppedFrames": dropped_frames,
            "frameMs": frame_ms,
            "overload": overload,
            "last": self.last,
            "recent": self.recent,
            "camera": camera,
            "cameraSources": self.camera_sources(),
            "events": events > 0,
            "eventCount": events,
            "keystrokes": keystrokes,
            "markers": markers.len(),
            "markerList": markers,
        })
    }
}

/// Builds a CLI `<dir>/<base> <n>.mov` path whose name is in neither the project nor the folder.
fn unique_mov_path(s: &Session, dir: &str, base: &str) -> Result<String> {
    let names: std::collections::HashSet<&str> = s.project.items.values().map(|i| i.name.as_str()).collect();
    for k in 1..=99_999u32 {
        let file = format!("{base} {k}.mov");
        let path = std::path::Path::new(dir).join(&file).to_string_lossy().into_owned();
        if !names.contains(file.as_str()) && s.services.file_size(&path).is_err() {
            return Ok(path);
        }
    }
    Err(EngineError::Other(format!("{dir}: no free file name for \"{base} <n>.mov\"")))
}

/// The next free sequence name (`Capture 1`, `Capture 2`, …).
fn unique_sequence_name(s: &Session) -> String {
    let names: std::collections::HashSet<&str> = s.project.items.values().map(|i| i.name.as_str()).collect();
    for k in 1..=9_999u32 {
        let name = format!("Capture {k}");
        if !names.contains(name.as_str()) {
            return name;
        }
    }
    "Capture".into()
}

/// A test pattern: dark screen-like background, colour bars and a moving highlight, so recorded
/// frames differ from one another and playback visibly moves.
fn synthetic_frame(width: u32, height: u32, index: u64) -> Frame {
    let (w, h) = (width.max(2) as usize & !1, height.max(2) as usize & !1);
    let mut rgba = vec![0u8; w * h * 4];
    let shift = (index as usize * 7) % w.max(1);
    for y in 0..h {
        for x in 0..w {
            let px = x + shift;
            let band = (px / 64) % 6;
            let bar: [u8; 3] = match band {
                0 => [43, 127, 158],
                1 => [176, 88, 26],
                2 => [60, 107, 47],
                3 => [107, 78, 168],
                4 => [61, 127, 214],
                _ => [216, 161, 58],
            };
            let base: u8 = if (y / 48 + (index as usize / 4)).is_multiple_of(2) { 12 } else { 0 };
            let light: u8 = if y >= h * 3 / 4 { 34 } else { 0 };
            let i = (y * w + x) * 4;
            rgba[i] = bar[0].saturating_add(base).saturating_add(light);
            rgba[i + 1] = bar[1].saturating_add(base).saturating_add(light);
            rgba[i + 2] = bar[2].saturating_add(base).saturating_add(light);
            rgba[i + 3] = 255;
        }
    }
    // A white progress marker across the top third, moving with each frame.
    let bar_y = (h / 4).clamp(0, h.saturating_sub(6));
    let bar_h = (h / 18).max(2).min(h - bar_y);
    let bar_x = (index as usize * w / 120) % w.max(1);
    let bar_w = (w / 12).max(2);
    for y in bar_y..bar_y + bar_h {
        for dx in 0..bar_w {
            let x = (bar_x + dx) % w.max(1);
            let i = (y * w + x) * 4;
            rgba[i] = 235;
            rgba[i + 1] = 235;
            rgba[i + 2] = 235;
            rgba[i + 3] = 255;
        }
    }
    Frame { width: w as u32, height: h as u32, rgba }
}

/// Dimensions of `(w, h)` scaled to fit `(max_w, max_h)` with its aspect kept, both sides even.
fn fit_even(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (2, 2);
    }
    let scale = (f64::from(max_w.max(2)) / f64::from(w)).min(f64::from(max_h.max(2)) / f64::from(h)).min(1.0);
    let even = |v: f64| -> u32 {
        let n = (v * scale).round() as i64;
        ((n.clamp(2, i64::from(u32::MAX) / 2) + 1) & !1) as u32
    };
    (even(f64::from(w)), even(f64::from(h)))
}

/// Crops `frame` to the normalized `region`, then scales it to fit the box with its aspect kept.
fn crop_and_fit(frame: &Frame, region: Region, max_w: u32, max_h: u32) -> std::result::Result<Frame, String> {
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    if frame.rgba.len() != fw.saturating_mul(fh).saturating_mul(4) {
        return Err("capture frame size does not match its pixels".into());
    }
    let x0 = ((region.x * fw as f32).floor() as usize).min(fw.saturating_sub(1));
    let y0 = ((region.y * fh as f32).floor() as usize).min(fh.saturating_sub(1));
    let x1 = (((region.x + region.width) * fw as f32).ceil() as usize).clamp(x0 + 1, fw.max(1));
    let y1 = (((region.y + region.height) * fh as f32).ceil() as usize).clamp(y0 + 1, fh.max(1));
    let (cw, ch) = ((x1 - x0).max(1), (y1 - y0).max(1));
    let mut cropped = vec![0u8; cw * ch * 4];
    for y in 0..ch {
        let src = ((y0 + y) * fw + x0) * 4;
        let dst = y * cw * 4;
        cropped[dst..dst + cw * 4].copy_from_slice(&frame.rgba[src..src + cw * 4]);
    }
    let (nw, nh) = fit_even(cw as u32, ch as u32, max_w, max_h);
    if (nw as usize, nh as usize) == (cw, ch) {
        return Ok(Frame { width: cw as u32, height: ch as u32, rgba: cropped });
    }
    let image = image::RgbaImage::from_raw(cw as u32, ch as u32, cropped).ok_or("capture crop failed")?;
    let resized = image::imageops::resize(&image, nw, nh, image::imageops::FilterType::Triangle);
    Ok(Frame { width: nw, height: nh, rgba: resized.into_raw() })
}

/// One frame from the host's backend or the synthetic pattern.
fn grab_frame(backend: Option<&dyn CaptureBackend>, source: &str, settings: &Settings, index: u64) -> std::result::Result<Frame, String> {
    if source == "synthetic" {
        let frame = synthetic_frame(settings.width, settings.height, index);
        return match settings.region {
            Some(r) if !r.is_full() => crop_and_fit(&frame, r.checked(), settings.width, settings.height),
            _ => Ok(frame),
        };
    }
    let Some(backend) = backend else {
        return Err("no screen capture backend is installed: only the synthetic test pattern can record here".into());
    };
    backend.grab_region(source, settings.width, settings.height, settings.region)
}

/// One frame of `scene` at `width` × `height`, grabbing its layers from the host backends or the
/// synthetic sources and compositing them. A single full-canvas capture layer returns the source
/// frame directly (the existing fast path, including the region's fitted output size).
fn scene_frame(
    backend: Option<&dyn CaptureBackend>,
    camera_backend: Option<&dyn CameraBackend>,
    settings: &Settings,
    scene: &CaptureScene,
    width: u32,
    height: u32,
    index: u64,
) -> std::result::Result<Frame, String> {
    let mut frame_settings = settings.clone();
    frame_settings.width = width.max(2);
    frame_settings.height = height.max(2);
    let visible: Vec<&SceneLayer> = scene.layers.iter().filter(|l| l.visible && l.opacity > 0.0).collect();
    if visible.len() == 1
        && let LayerSource::Capture { source } = &visible[0].source
        && visible[0].transform.is_full()
        && visible[0].opacity >= 0.999
    {
        frame_settings.region = visible[0].crop;
        return grab_frame(backend, source, &frame_settings, index);
    }
    enum Prepared {
        Frame(Arc<Frame>),
        Color([u8; 4]),
    }
    let mut order: Vec<(Prepared, LayerTransform, f32)> = Vec::new();
    for layer in &scene.layers {
        if !layer.visible || layer.opacity <= 0.0 {
            continue;
        }
        match &layer.source {
            LayerSource::Capture { source } => {
                let mut layer_settings = frame_settings.clone();
                layer_settings.region = layer.crop;
                let frame = grab_frame(backend, source, &layer_settings, index).map_err(|e| format!("{}: {e}", layer.name))?;
                order.push((Prepared::Frame(Arc::new(frame)), layer.transform, layer.opacity));
            }
            LayerSource::Camera { device } => {
                let frame = if device == "synthetic" || (device.is_empty() && camera_backend.is_none()) {
                    synthetic_camera_frame(frame_settings.width, frame_settings.height, index)
                } else {
                    let Some(cb) = camera_backend else {
                        return Err(format!("{}: camera capture is not available on this system yet", layer.name));
                    };
                    cb.grab(device, frame_settings.width, frame_settings.height, index).map_err(|e| format!("{}: camera: {e}", layer.name))?
                };
                order.push((Prepared::Frame(Arc::new(frame)), layer.transform, layer.opacity));
            }
            LayerSource::Color { rgba } => {
                order.push((Prepared::Color(*rgba), layer.transform, layer.opacity));
            }
            LayerSource::Text { .. } => {
                let (bw, bh) = text::bounded_box(layer.transform.width * frame_settings.width as f32, layer.transform.height * frame_settings.height as f32);
                if let Some(frame) = text::text_frame(&layer.source, bw, bh) {
                    order.push((Prepared::Frame(frame), layer.transform, layer.opacity));
                }
            }
        }
    }
    let inputs: Vec<compositor::LayerInput<'_>> = order
        .iter()
        .map(|(prepared, transform, opacity)| match prepared {
            Prepared::Frame(frame) => compositor::LayerInput::Frame { frame: frame.as_ref(), transform: *transform, opacity: *opacity },
            Prepared::Color(rgba) => compositor::LayerInput::Color { rgba: *rgba, transform: *transform, opacity: *opacity },
        })
        .collect();
    Ok(compositor::compose(frame_settings.width, frame_settings.height, scene.background, &inputs))
}

/// Rasterizes a text layer for the host GPU pipeline (the CPU text cache is reused) and returns its
/// pixels with a stable cache key so the GPU uploads each text picture only once.
pub fn scene_text_frame(layer: &SceneLayer, canvas_w: u32, canvas_h: u32) -> Option<(std::sync::Arc<Frame>, u64)> {
    let LayerSource::Text { text, size, color, background, align, bold, shadow, font } = &layer.source else {
        return None;
    };
    let (bw, bh) = text::bounded_box(layer.transform.width * canvas_w as f32, layer.transform.height * canvas_h as f32);
    let frame = text::text_frame(&layer.source, bw, bh)?;
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    font.hash(&mut hasher);
    bold.hash(&mut hasher);
    shadow.hash(&mut hasher);
    align.hash(&mut hasher);
    color.hash(&mut hasher);
    background.hash(&mut hasher);
    size.to_bits().hash(&mut hasher);
    bw.hash(&mut hasher);
    bh.hash(&mut hasher);
    Some((frame, hasher.finish()))
}

/// Visible layers and texture layers the GPU compositor can compose in one pass (mirrors
/// `filmcraft_platform::capture_gpu`).
const GPU_MAX_LAYERS: usize = 16;
const GPU_MAX_TEXTURES: usize = 8;

/// Whether a scene can use the zero-copy GPU compositor: real screen/window/camera sources (not
/// the synthetic test pattern or camera) and within the single-pass layer limits.
fn gpu_scene_supported(scene: &CaptureScene) -> bool {
    let (mut layers, mut textures) = (0usize, 0usize);
    for layer in &scene.layers {
        if !layer.visible || layer.opacity <= 0.0 {
            continue;
        }
        layers += 1;
        match &layer.source {
            LayerSource::Capture { source } => {
                if !(source != "synthetic" && (source.starts_with("screen:") || source.starts_with("window:"))) {
                    return false;
                }
                textures += 1;
            }
            LayerSource::Camera { device } => {
                if device == "synthetic" {
                    return false;
                }
                textures += 1;
            }
            LayerSource::Color { .. } => {}
            LayerSource::Text { .. } => textures += 1,
        }
    }
    layers <= GPU_MAX_LAYERS && textures <= GPU_MAX_TEXTURES
}

/// The codec the GPU pipeline should encode when the host offers it, or `None` to use the CPU path.
fn gpu_codec_for(settings: &Settings) -> Option<&'static str> {
    if !settings.gpu_compositing {
        return None;
    }
    match settings.codec.as_str() {
        "hevc" => Some("hevc"),
        "h264" | "auto" if settings.hardware_encoding => Some("h264"),
        _ => None,
    }
}

/// Maps a point in a capture layer's source coordinates (through its crop and transform) to
/// normalized canvas coordinates.
fn map_layer_point(x: f32, y: f32, crop: Option<Region>, transform: LayerTransform, canvas_w: u32, canvas_h: u32) -> Option<(f32, f32)> {
    let (mut x, mut y) = (x, y);
    if let Some(r) = crop.filter(|r| !r.is_full()) {
        x = (x - r.x) / r.width;
        y = (y - r.y) / r.height;
    }
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let (x, y) = transform.map_to_canvas(x, y, canvas_w, canvas_h);
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
}

/// A cheap nearest-neighbour preview copy scaled to fit inside `max_w` × `max_h`. The recorder
/// uses this for the live preview so it never spends capture time filtering full-resolution frames.
fn downsample_nearest(frame: &Frame, max_w: u32, max_h: u32) -> Option<Frame> {
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    if fw == 0 || fh == 0 || frame.rgba.len() != fw * fh * 4 {
        return None;
    }
    let (w, h) = fit_even(frame.width, frame.height, max_w, max_h);
    let (wu, hu) = (w as usize, h as usize);
    let mut out = vec![0u8; wu * hu * 4];
    for y in 0..hu {
        let sy = (y * fh / hu).min(fh - 1);
        for x in 0..wu {
            let sx = (x * fw / wu).min(fw - 1);
            let src = (sy * fw + sx) * 4;
            let dst = (y * wu + x) * 4;
            out[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
        }
    }
    Some(Frame { width: w, height: h, rgba: out })
}

/// A synthetic camera picture: a soft gradient with a moving head-and-shoulders disc and a
/// clock bar, so the camera track visibly differs from the screen and moves frame to frame.
fn synthetic_camera_frame(width: u32, height: u32, index: u64) -> Frame {
    let (w, h) = (width.max(2) & !1, height.max(2) & !1);
    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    let phase = (index as f32 * 0.09).sin();
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            let mut r = (26.0 + 30.0 * fy) as u8;
            let mut g = (38.0 + 34.0 * (1.0 - fy)) as u8;
            let mut b = (58.0 + 46.0 * fx) as u8;
            // head and shoulders
            let hx = 0.5 + 0.05 * phase;
            let hy = 0.40 + 0.03 * phase;
            let d_head = ((fx - hx) / 0.16).powi(2) + ((fy - hy) / 0.18).powi(2);
            if d_head < 1.0 {
                r = 214;
                g = 170;
                b = 138;
            }
            let d_body = ((fx - 0.5) / 0.36).powi(2) + ((fy - 0.96) / 0.40).powi(2);
            if d_body < 1.0 {
                r = 70;
                g = 110;
                b = 168;
            }
            let i = ((y as usize) * (w as usize) + x as usize) * 4;
            rgba[i] = r;
            rgba[i + 1] = g;
            rgba[i + 2] = b;
            rgba[i + 3] = 255;
        }
    }
    Frame { width: w, height: h, rgba }
}

/// One cursor observation in normalized source coordinates.
#[derive(Clone, Copy, Debug)]
struct CursorObs {
    x: f32,
    y: f32,
    down: bool,
}

#[derive(Default)]
struct CursorState {
    down: bool,
    last_click: Option<(std::time::Duration, f32, f32)>,
    follow: Option<(f32, f32)>,
    last_active: Option<std::time::Duration>,
    smoothed: Option<(f32, f32)>,
    last_motion_at: Option<std::time::Duration>,
    last_motion_pos: Option<(f32, f32)>,
    drag_from: Option<(f32, f32)>,
    dragging: bool,
    drag_started_at: Option<std::time::Duration>,
}

/// Reads the cursor of `source` now: the deterministic test path for the synthetic pattern, else
/// the host backend (mapped through the chosen region).
fn sample_cursor(backend: Option<&dyn CaptureBackend>, source: &str, region: Option<Region>, active: std::time::Duration) -> Option<CursorObs> {
    let (mut x, mut y, down) = if source == "synthetic" {
        let t = active.as_secs_f64();
        let x = 0.5 + 0.36 * (t * 1.7 + 0.3).cos() as f32;
        let y = 0.5 + 0.28 * (t * 2.3).sin() as f32;
        (x, y, (t % 1.0) < 0.18)
    } else {
        let (x, y, down) = backend?.cursor(source)?;
        (x, y, down)
    };
    if let Some(r) = region.filter(|r| !r.is_full()) {
        x = (x - r.x) / r.width;
        y = (y - r.y) / r.height;
    }
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some(CursorObs { x: x.clamp(0.0, 1.0), y: y.clamp(0.0, 1.0), down })
}

fn blend_pixel(frame: &mut Frame, x: i32, y: i32, to: [f32; 4], alpha: f32) {
    if alpha <= 0.0 || x < 0 || y < 0 || x >= frame.width as i32 || y >= frame.height as i32 {
        return;
    }
    let i = ((y as usize) * (frame.width as usize) + x as usize) * 4;
    let a = alpha.clamp(0.0, 1.0);
    for (k, target) in to.iter().enumerate() {
        frame.rgba[i + k] = (frame.rgba[i + k] as f32 * (1.0 - a) + target * a * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    frame.rgba[i + 3] = 255;
}

fn point_in_polygon(px: f32, py: f32, pts: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (xi, yi) = pts[i];
        let (xj, yj) = pts[j];
        if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Draws the cursor arrow (with a soft dark shadow) at normalized `(x, y)` scaled by `scale`.
fn draw_cursor_arrow(frame: &mut Frame, x: f32, y: f32, scale: f32, visible: f32) {
    const ARROW: [(f32, f32); 7] = [(0.0, 0.0), (0.0, 16.0), (3.8, 12.4), (6.6, 18.8), (8.8, 17.7), (6.0, 11.3), (10.8, 11.3)];
    // One arrow unit is about one pixel at 720p, so the pointer is ~28 px high at 1080p.
    let unit = (frame.height as f32 / 720.0).max(0.5) * scale.clamp(0.25, 4.0);
    let ox = x * frame.width as f32;
    let oy = y * frame.height as f32;
    for (dx, dy, fill, alpha) in [(1.6f32, 1.6f32, [0.0f32, 0.0, 0.0, 1.0], 0.45f32), (0.0, 0.0, [1.0, 1.0, 1.0, 1.0], 0.95)] {
        let pts: Vec<(f32, f32)> = ARROW.iter().map(|(px, py)| (ox + (*px + dx) * unit, oy + (*py + dy) * unit)).collect();
        let min_x = ox + dx * unit - 1.0;
        let max_x = ox + (11.0 + dx) * unit + 1.0;
        let min_y = oy + dy * unit - 1.0;
        let max_y = oy + (19.0 + dy) * unit + 1.0;
        for py in min_y.floor() as i32..=max_y.ceil() as i32 {
            for px in min_x.floor() as i32..=max_x.ceil() as i32 {
                if point_in_polygon(px as f32 + 0.5, py as f32 + 0.5, &pts) {
                    blend_pixel(frame, px, py, fill, alpha * visible);
                }
            }
        }
    }
}

/// Draws the click ripple ring of radius `radius` (pixels) around `(cx, cy)` with `alpha`.
fn draw_ring(frame: &mut Frame, cx: f32, cy: f32, radius: f32, width: f32, alpha: f32) {
    let color = [1.0, 0.78, 0.1, 1.0];
    let inner = (radius - width).max(0.0);
    let outer = radius + width;
    let (x0, x1) = ((cx - outer).floor() as i32, (cx + outer).ceil() as i32);
    let (y0, y1) = ((cy - outer).floor() as i32, (cy + outer).ceil() as i32);
    for py in y0..=y1 {
        for px in x0..=x1 {
            let d = ((px as f32 + 0.5 - cx).powi(2) + (py as f32 + 0.5 - cy).powi(2)).sqrt();
            if d >= inner && d <= outer {
                let edge = 1.0 - ((d - radius).abs() / width.max(1.0)).min(1.0);
                blend_pixel(frame, px, py, color, alpha * (0.35 + 0.65 * edge));
            }
        }
    }
}

/// The source rectangle `(x0, y0, width, height)` of a `frame_w` × `frame_h` picture zoomed by
/// `zoom` around the normalized point `(cx, cy)`, clamped to the frame.
fn zoomed_rect(frame_w: u32, frame_h: u32, zoom: f32, cx: f32, cy: f32) -> (f32, f32, f32, f32) {
    let (w, h) = (frame_w as f32, frame_h as f32);
    let cw = (w / zoom.max(1.0)).max(2.0).min(w);
    let ch = (h / zoom.max(1.0)).max(2.0).min(h);
    let x0 = ((cx * w) - cw * 0.5).clamp(0.0, (w - cw).max(0.0));
    let y0 = ((cy * h) - ch * 0.5).clamp(0.0, (h - ch).max(0.0));
    (x0, y0, cw, ch)
}

/// Replaces `frame` by the rectangle `(x0, y0, cw, ch)` scaled back up to the full frame.
fn zoom_frame(frame: &mut Frame, (x0, y0, cw, ch): (f32, f32, f32, f32)) {
    let (fw, fh) = (frame.width, frame.height);
    let cwi = (cw.round() as u32).clamp(1, fw);
    let chi = (ch.round() as u32).clamp(1, fh);
    let x0i = (x0.round().max(0.0) as u32).min(fw - cwi);
    let y0i = (y0.round().max(0.0) as u32).min(fh - chi);
    let Some(img) = image::RgbaImage::from_raw(fw, fh, frame.rgba.clone()) else {
        return;
    };
    let sub = image::imageops::crop_imm(&img, x0i, y0i, cwi, chi).to_image();
    let resized = image::imageops::resize(&sub, fw, fh, image::imageops::FilterType::Triangle);
    frame.rgba = resized.into_raw();
}

fn key_is_shortcut(text: &str) -> bool {
    if text.contains('+') {
        return true;
    }
    matches!(
        text,
        "Return" | "Space" | "Tab" | "Escape" | "Delete" | "Forward Delete" | "Left" | "Right" | "Up" | "Down" | "Home" | "End" | "Page Up" | "Page Down"
    ) || text.strip_prefix('F').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Draws a keystroke callout box near the bottom centre of `frame`.
fn draw_key_callout(frame: &mut Frame, label: &str, style: u32, position: u32, size: f32, opacity: f32) {
    let font_px = ((frame.height as f32 * 0.06 * size.clamp(0.5, 2.5)).round() as u32).max(8);
    let Some(src) = text::callout_frame(label, font_px, style != 2) else {
        return;
    };
    let margin_x = (frame.width as f32 * 0.04).round() as i32;
    let margin_y = (frame.height as f32 * 0.09).round() as i32;
    let x = match position {
        1 | 3 => margin_x,
        2 | 4 => frame.width as i32 - src.width as i32 - margin_x,
        _ => (frame.width as i32 - src.width as i32) / 2,
    }
    .max(0);
    let y = match position {
        3 | 4 => margin_y,
        _ => frame.height as i32 - src.height as i32 - margin_y,
    }
    .max(0);
    let (fw, fh) = (frame.width as i32, frame.height as i32);
    for sy in 0..src.height as i32 {
        let py = y + sy;
        if py < 0 || py >= fh {
            continue;
        }
        for sx in 0..src.width as i32 {
            let px = x + sx;
            if px < 0 || px >= fw {
                continue;
            }
            let si = ((sy as u32 * src.width + sx as u32) * 4) as usize;
            let sa = src.rgba[si + 3] as f32 / 255.0 * opacity.clamp(0.0, 1.0);
            if sa <= 0.0 {
                continue;
            }
            let di = ((py as u32 * frame.width + px as u32) * 4) as usize;
            let da = frame.rgba[di + 3] as f32 / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a <= 1e-6 {
                continue;
            }
            for k in 0..3 {
                let v = (src.rgba[si + k] as f32 * sa + frame.rgba[di + k] as f32 * da * (1.0 - sa)) / out_a;
                frame.rgba[di + k] = v.round().clamp(0.0, 255.0) as u8;
            }
            frame.rgba[di + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Updates the smoothed pointer, motion and drag state for one preview frame and returns the
/// pointer position to draw at.
fn preview_pointer(obs: CursorObs, state: &mut CursorState, active: std::time::Duration, dt: std::time::Duration, smoothing: f32) -> (f32, f32) {
    let pointer = if smoothing > 0.0 {
        let target = (obs.x, obs.y);
        let next = match state.smoothed {
            Some((px, py)) if !dt.is_zero() && dt <= std::time::Duration::from_millis(500) => {
                let k = 1.0 - (-(dt.as_secs_f32() / smoothing.max(0.01))).exp();
                (px + (target.0 - px) * k, py + (target.1 - py) * k)
            }
            _ => target,
        };
        state.smoothed = Some(next);
        next
    } else {
        state.smoothed = None;
        (obs.x, obs.y)
    };
    match state.last_motion_pos {
        None => {
            state.last_motion_pos = Some((obs.x, obs.y));
            state.last_motion_at = Some(active);
        }
        Some((px, py)) => {
            if (obs.x - px) * (obs.x - px) + (obs.y - py) * (obs.y - py) > 0.002 * 0.002 {
                state.last_motion_pos = Some((obs.x, obs.y));
                state.last_motion_at = Some(active);
            }
        }
    }
    if obs.down {
        match state.drag_from {
            None => {
                state.drag_from = Some((obs.x, obs.y));
                state.dragging = false;
            }
            Some((sx, sy)) if !state.dragging && (obs.x - sx) * (obs.x - sx) + (obs.y - sy) * (obs.y - sy) > 0.02 * 0.02 => {
                state.dragging = true;
                state.drag_started_at = Some(active);
            }
            _ => {}
        }
    } else {
        state.drag_from = None;
        state.dragging = false;
        state.drag_started_at = None;
    }
    pointer
}

fn preview_follow(pointer: (f32, f32), state: &mut CursorState, dt: std::time::Duration, smoothing: f32) -> (f32, f32) {
    let tau = if smoothing > 0.0 { smoothing.max(0.01) } else { 0.12 };
    let next = match state.follow {
        Some((px, py)) if !dt.is_zero() && dt <= std::time::Duration::from_millis(500) => {
            let k = 1.0 - (-(dt.as_secs_f32() / tau)).exp();
            (px + (pointer.0 - px) * k, py + (pointer.1 - py) * k)
        }
        _ => pointer,
    };
    state.follow = Some(next);
    next
}

// The action mode's current zoom target: the newest active click pulse, drag hold or key pulse.
fn preview_action_zoom(
    state: &CursorState,
    active: std::time::Duration,
    keys: &[KeyEvent],
    zoom_duration: std::time::Duration,
    zoom_factor: f32,
    include_keys: bool,
    pointer: (f32, f32),
) -> Option<(f32, f32, f32)> {
    let mut action: Option<(std::time::Duration, f32, f32, f32)> = None;
    if let Some((at, cx, cy)) = state.last_click {
        let age = active.saturating_sub(at);
        if age < zoom_duration {
            let p = (age.as_secs_f64() / zoom_duration.as_secs_f64()).clamp(0.0, 1.0) as f32;
            let zoom = 1.0 + (zoom_factor - 1.0) * (p * std::f32::consts::PI).sin();
            action = Some((at, zoom, cx, cy));
        }
    }
    if state.dragging {
        let started = state.drag_started_at.unwrap_or(active);
        let ramp = (active.saturating_sub(started).as_secs_f32() / 0.15).clamp(0.0, 1.0);
        let candidate = (started, 1.0 + (zoom_factor - 1.0) * ramp, pointer.0, pointer.1);
        if action.is_none_or(|b| candidate.0 >= b.0) {
            action = Some(candidate);
        }
    }
    if include_keys && !keys.is_empty() {
        let active_ticks = Tick::from_seconds_f64(active.as_secs_f64()).0;
        let dur_ticks = (zoom_duration.as_secs_f64() * filmcraft_time::TICKS_PER_SECOND as f64).max(1.0) as i64;
        if let Some(key) = keys.iter().rev().find(|k| k.time >= 0 && k.time <= active_ticks && active_ticks - k.time < dur_ticks) {
            let p = ((active_ticks - key.time) as f32 / dur_ticks as f32).clamp(0.0, 1.0);
            let at = std::time::Duration::from_secs_f64(key.time as f64 / filmcraft_time::TICKS_PER_SECOND as f64);
            let candidate = (at, 1.0 + (zoom_factor - 1.0) * (p * std::f32::consts::PI).sin(), pointer.0, pointer.1);
            if action.is_none_or(|b| candidate.0 >= b.0) {
                action = Some(candidate);
            }
        }
    }
    action.map(|(_, zoom, x, y)| (zoom, x, y))
}

/// Applies the configured cursor, click highlight, zoom (click, follow, action or manual) and
/// keystroke callouts to `frame` in place for the recording preview.
fn apply_cursor_effects(
    frame: &mut Frame,
    settings: &Settings,
    obs: Option<CursorObs>,
    state: &mut CursorState,
    active: std::time::Duration,
    keys: &[KeyEvent],
) {
    if let Some(obs) = obs {
        if obs.down && !state.down {
            state.last_click = Some((active, obs.x, obs.y));
        }
        let dt = state.last_active.map(|prev| active.saturating_sub(prev)).unwrap_or_default();
        state.last_active = Some(active);
        let zoom_duration = std::time::Duration::from_secs_f64(f64::from(settings.zoom_duration_seconds.max(0.05)));
        let zoom_factor = settings.zoom_factor.clamp(1.0, 4.0);
        let smoothing = settings.cursor_smoothing.clamp(0.0, 1.0);
        let pointer = preview_pointer(obs, state, active, dt, smoothing);
        let follow_center = if settings.zoom_mode == "follow" {
            Some(preview_follow(pointer, state, dt, smoothing))
        } else {
            state.follow = None;
            None
        };
        let mut click_age = None;
        let mut zoomed: Option<(f32, f32, f32, f32)> = None;
        if let Some((at, cx, cy)) = state.last_click {
            let age = active.saturating_sub(at);
            if age < zoom_duration {
                let p = (age.as_secs_f64() / zoom_duration.as_secs_f64()).clamp(0.0, 1.0) as f32;
                click_age = Some((p, cx, cy));
                if settings.zoom_mode == "click" && frame.width > 4 && frame.height > 4 && zoom_factor > 1.001 {
                    let zoom = 1.0 + (zoom_factor - 1.0) * (p * std::f32::consts::PI).sin();
                    if zoom > 1.001 {
                        let rect = zoomed_rect(frame.width, frame.height, zoom, cx, cy);
                        zoom_frame(frame, rect);
                        zoomed = Some(rect);
                    }
                }
            }
        }
        if settings.zoom_mode == "action"
            && frame.width > 4
            && frame.height > 4
            && zoom_factor > 1.001
            && let Some((zoom, cx, cy)) = preview_action_zoom(state, active, keys, zoom_duration, zoom_factor, settings.zoom_action_keys, pointer)
            && zoom > 1.001
        {
            let rect = zoomed_rect(frame.width, frame.height, zoom, cx, cy);
            zoom_frame(frame, rect);
            zoomed = Some(rect);
        }
        if settings.zoom_mode == "follow" && frame.width > 4 && frame.height > 4 && zoom_factor > 1.001 {
            let (cx, cy) = follow_center.unwrap_or(pointer);
            let rect = zoomed_rect(frame.width, frame.height, zoom_factor, cx, cy);
            zoom_frame(frame, rect);
            zoomed = Some(rect);
        }
        let (w, h) = (frame.width as f32, frame.height as f32);
        let map = |x: f32, y: f32| -> (f32, f32) { if let Some((x0, y0, cw, ch)) = zoomed { (((x * w) - x0) / cw, ((y * h) - y0) / ch) } else { (x, y) } };
        if settings.click_highlight
            && let Some((p, cx, cy)) = click_age
        {
            let (mx, my) = map(cx, cy);
            let base = (frame.height as f32 / 720.0).max(0.5) * 18.0;
            let radius = base * (0.6 + 1.8 * p);
            let alpha = (1.0 - p) * 0.9;
            draw_ring(frame, mx * w, my * h, radius, 3.0 * (frame.height as f32 / 720.0).max(0.5), alpha);
        }
        let idle_seconds = settings.cursor_idle_hide.clamp(0.0, 10.0);
        let idle_hidden = idle_seconds > 0.0
            && !obs.down
            && state.last_motion_at.is_some_and(|at| active.saturating_sub(at) > std::time::Duration::from_secs_f32(idle_seconds));
        if settings.cursor_visible && !idle_hidden {
            let (mx, my) = map(pointer.0, pointer.1);
            draw_cursor_arrow(frame, mx, my, settings.cursor_scale, 1.0);
        }
    }
    if settings.keystroke_callouts && !keys.is_empty() {
        let active_ticks = Tick::from_seconds_f64(active.as_secs_f64()).0;
        let window_ticks = (1.2 * filmcraft_time::TICKS_PER_SECOND as f64) as i64;
        if let Some(key) = keys.iter().rev().find(|k| k.time <= active_ticks)
            && active_ticks.saturating_sub(key.time) <= window_ticks
            && !key.text.is_empty()
            && (!settings.keystroke_shortcuts_only || key_is_shortcut(&key.text))
        {
            draw_key_callout(
                frame,
                &key.text,
                settings.keystroke_style,
                settings.keystroke_position,
                settings.keystroke_size,
                settings.keystroke_opacity / 100.0,
            );
        }
    }
}

/// Builds the editable Cursor Effects instance for a capture clip from the take's settings and
/// recorded pointer events.
fn cursor_effect(settings: &Settings, events: &[CursorEvent], keys: &[KeyEvent]) -> Option<filmcraft_project::EffectInstance> {
    let def = filmcraft_project::find_effect("cursor_effects")?;
    let mut e = def.instance();
    if let Some(p) = e.param_mut("cursor_visible") {
        p.value = filmcraft_project::ParamValue::Bool(settings.cursor_visible);
    }
    if let Some(p) = e.param_mut("cursor_scale") {
        p.value = filmcraft_project::ParamValue::Float(f64::from(settings.cursor_scale));
    }
    if let Some(p) = e.param_mut("click_highlight") {
        p.value = filmcraft_project::ParamValue::Bool(settings.click_highlight);
    }
    if let Some(p) = e.param_mut("zoom_mode") {
        let mode = match settings.zoom_mode.as_str() {
            "click" => 1,
            "follow" => 2,
            "action" => 3,
            _ => 0,
        };
        p.value = filmcraft_project::ParamValue::Choice(mode);
    }
    if let Some(p) = e.param_mut("zoom_action_keys") {
        p.value = filmcraft_project::ParamValue::Bool(settings.zoom_action_keys);
    }
    if let Some(p) = e.param_mut("cursor_smoothing") {
        p.value = filmcraft_project::ParamValue::Float(f64::from(settings.cursor_smoothing));
    }
    if let Some(p) = e.param_mut("cursor_idle_hide") {
        p.value = filmcraft_project::ParamValue::Float(f64::from(settings.cursor_idle_hide));
    }
    if let Some(p) = e.param_mut("zoom_factor") {
        p.value = filmcraft_project::ParamValue::Float(f64::from(settings.zoom_factor));
    }
    if let Some(p) = e.param_mut("zoom_duration") {
        p.value = filmcraft_project::ParamValue::Float(f64::from(settings.zoom_duration_seconds));
    }
    if let Some(p) = e.param_mut("keystroke_callouts") {
        p.value = filmcraft_project::ParamValue::Bool(settings.keystroke_callouts);
    }
    if let Some(p) = e.param_mut("keystroke_style") {
        p.value = filmcraft_project::ParamValue::Choice(settings.keystroke_style.min(2));
    }
    if let Some(p) = e.param_mut("keystroke_position") {
        p.value = filmcraft_project::ParamValue::Choice(settings.keystroke_position.min(4));
    }
    if let Some(p) = e.param_mut("keystroke_size") {
        p.value = filmcraft_project::ParamValue::Float(f64::from(settings.keystroke_size));
    }
    if let Some(p) = e.param_mut("keystroke_opacity") {
        p.value = filmcraft_project::ParamValue::Float(f64::from(settings.keystroke_opacity));
    }
    if let Some(p) = e.param_mut("keystroke_shortcuts_only") {
        p.value = filmcraft_project::ParamValue::Bool(settings.keystroke_shortcuts_only);
    }
    e.cursor = Some(Box::new(filmcraft_project::CursorTrack::from_parts(events, keys, &[])));
    Some(e)
}

/// Straight RGBA8 to baseline JPEG through the image crate, in the recorder's thread only.
fn encode_jpeg(frame: &Frame, quality: u8) -> std::result::Result<Vec<u8>, String> {
    let pixels = frame.rgba.as_chunks::<4>().0;
    if pixels.len() != (frame.width as usize) * (frame.height as usize) {
        return Err("capture frame size does not match its pixels".into());
    }
    let rgb: Vec<u8> = pixels.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
    encoder.encode(&rgb, frame.width, frame.height, image::ExtendedColorType::Rgb8).map_err(|e| format!("JPEG encoding failed: {e}"))?;
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
mod recorder {
    use super::{
        CameraBackend, CameraMatteBackend, CaptureAudioStream, CaptureBackend, CaptureMarker, CaptureScene, CursorEvent, CursorObs, CursorState, Finished,
        Frame, GpuCaptureBackend, GpuCaptureSession, GpuCaptureSpec, GpuFrame, GpuPacket, InputFormat, KeyEvent, LayerSource, LayerTransform, ManifestRecord,
        PartialSegment, Progress, Region, SegmentDone, Settings, apply_cursor_effects, camera_matte_header, downsample_nearest, encode_jpeg, gpu_codec_for,
        manifest_doc, map_layer_point, partial_log_path, sample_cursor, scene_frame, segment_path, synthetic_camera_frame, write_manifest_file,
    };

    use std::io::{Read, Seek, SeekFrom, Write};

    use serde::{Deserialize, Serialize};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;
    use web_time::Instant;

    use filmcraft_export::{EncoderFrame, ExportSettings, Format, HardwareEncoding, VideoEncoder, open_encoder};
    use filmcraft_isobmff::{AvcConfig, Brand, CodecConfig, HevcConfig, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
    use filmcraft_time::Tick;

    /// One audio source opened for the take.
    pub(super) struct AudioStreamSpec {
        pub kind: String,
        pub gain: f32,
        pub stream: Box<dyn CaptureAudioStream>,
    }

    /// Video timescale in ticks per second (microseconds), so each frame's sample duration can
    /// follow the wall clock when a grab or encode takes longer than the target frame interval.
    const VIDEO_TIMESCALE: u32 = 1_000_000;

    #[derive(Clone, Debug, Serialize, Deserialize)]
    struct LogVideo {
        codec: String,
        width: u16,
        height: u16,
        #[serde(default)]
        config: Vec<u8>,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    struct LogPcm {
        bits: u16,
        channels: u32,
        sample_rate: f64,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    struct LogTrack {
        timescale: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        video: Option<LogVideo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pcm: Option<LogPcm>,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    struct LogHeader {
        version: u32,
        tracks: Vec<LogTrack>,
    }

    struct LogRecord {
        track: u8,
        len: u32,
        duration: u32,
        comp: i32,
        sync: bool,
    }

    /// A small metadata journal written beside each open movie segment: the recovered track
    /// configuration and per-sample sizes/durations in write order. A valid movie can be rebuilt
    /// from the movie's raw `mdat` bytes and this log if the process dies before `finish`. The log
    /// removes itself on normal close (or on an error unwind); a killed process leaves it behind.
    struct RecoveryLog {
        path: String,
        file: std::fs::File,
    }

    impl Drop for RecoveryLog {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    impl RecoveryLog {
        fn create(path: &str, tracks: Vec<LogTrack>) -> std::result::Result<Self, String> {
            let mut file = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
            let header = LogHeader { version: 1, tracks };
            let mut line = serde_json::to_vec(&header).map_err(|e| e.to_string())?;
            line.push(b'\n');
            file.write_all(&line).map_err(|e| format!("{path}: {e}"))?;
            Ok(Self { path: path.to_string(), file })
        }

        fn record(&mut self, track: u8, len: u32, duration: u32, comp: i32, sync: bool) {
            let mut rec = [0u8; 16];
            rec[0] = track;
            rec[1] = u8::from(sync);
            rec[4..8].copy_from_slice(&len.to_le_bytes());
            rec[8..12].copy_from_slice(&duration.to_le_bytes());
            rec[12..16].copy_from_slice(&comp.to_le_bytes());
            let _ = self.file.write_all(&rec);
        }
    }

    fn log_track(entry: &SampleEntry, timescale: u32) -> Option<LogTrack> {
        let video = match &entry.codec {
            CodecConfig::Jpeg { .. } => {
                let v = entry.video.as_ref()?;
                Some(LogVideo { codec: "jpeg".into(), width: v.width, height: v.height, config: Vec::new() })
            }
            CodecConfig::Avc(cfg) => {
                let v = entry.video.as_ref()?;
                Some(LogVideo { codec: "avc".into(), width: v.width, height: v.height, config: cfg.to_bytes() })
            }
            CodecConfig::Hevc(cfg) => {
                let v = entry.video.as_ref()?;
                Some(LogVideo { codec: "hevc".into(), width: v.width, height: v.height, config: cfg.to_bytes() })
            }
            _ => None,
        };
        if let Some(video) = video {
            return Some(LogTrack { timescale, video: Some(video), pcm: None });
        }
        match &entry.codec {
            CodecConfig::Pcm(p) => {
                Some(LogTrack { timescale, video: None, pcm: Some(LogPcm { bits: p.bits, channels: p.channels, sample_rate: p.sample_rate }) })
            }
            _ => None,
        }
    }

    fn log_entry(track: &LogTrack) -> Option<SampleEntry> {
        if let Some(v) = &track.video {
            return match v.codec.as_str() {
                "jpeg" => Some(SampleEntry::jpeg(v.width, v.height)),
                "avc" => AvcConfig::parse(&v.config).ok().map(|c| SampleEntry::avc(c, v.width, v.height)),
                "hevc" => HevcConfig::parse(&v.config).ok().map(|c| SampleEntry::hevc(c, v.width, v.height)),
                _ => None,
            };
        }
        let p = track.pcm.as_ref()?;
        Some(SampleEntry::pcm(PcmConfig { bits: p.bits, float: false, big_endian: false, signed: true, channels: p.channels, sample_rate: p.sample_rate }))
    }

    fn read_log(path: &str) -> std::result::Result<(LogHeader, Vec<LogRecord>), String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
        if meta.len() > 64 * 1024 * 1024 {
            return Err(format!("{path}: recovery log is too large"));
        }
        let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        let newline = bytes.iter().position(|b| *b == b'\n').ok_or_else(|| format!("{path}: missing log header"))?;
        let header: LogHeader = serde_json::from_slice(&bytes[..newline]).map_err(|e| format!("{path}: {e}"))?;
        if header.version != 1 || header.tracks.is_empty() || header.tracks.iter().any(|t| log_entry(t).is_none()) {
            return Err(format!("{path}: unsupported recovery log"));
        }
        let body = &bytes[newline + 1..];
        if !body.len().is_multiple_of(16) {
            return Err(format!("{path}: truncated recovery log"));
        }
        let records = body
            .as_chunks::<16>()
            .0
            .iter()
            .map(|r| LogRecord {
                track: r[0],
                sync: r[1] != 0,
                len: u32::from_le_bytes([r[4], r[5], r[6], r[7]]),
                duration: u32::from_le_bytes([r[8], r[9], r[10], r[11]]),
                comp: i32::from_le_bytes([r[12], r[13], r[14], r[15]]),
            })
            .collect();
        Ok((header, records))
    }

    /// Byte offset where the `mdat` payload begins in a progressive movie written by `Mp4Writer`.
    pub(super) fn mdat_payload_offset(path: &str) -> std::result::Result<u64, String> {
        let mut f = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
        let len = f.metadata().map_err(|e| format!("{path}: {e}"))?.len();
        let mut pos = 0u64;
        loop {
            if pos.saturating_add(8) > len {
                return Err(format!("{path}: no movie data"));
            }
            f.seek(SeekFrom::Start(pos)).map_err(|e| format!("{path}: {e}"))?;
            let mut head = [0u8; 8];
            f.read_exact(&mut head).map_err(|e| format!("{path}: {e}"))?;
            let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
            let kind = &head[4..8];
            let (header_len, box_len) = if size32 == 1 {
                let mut large = [0u8; 8];
                f.read_exact(&mut large).map_err(|e| format!("{path}: {e}"))?;
                (16u64, u64::from_be_bytes(large))
            } else if size32 == 0 {
                (8u64, len.saturating_sub(pos))
            } else {
                (8u64, u64::from(size32))
            };
            if kind == b"mdat" {
                return Ok(pos + header_len);
            }
            if box_len < header_len {
                return Err(format!("{path}: malformed movie box"));
            }
            pos = pos.saturating_add(box_len);
        }
    }

    fn salvage_one(log_path: &str, movie_path: &str) -> std::result::Result<(u64, Tick, u32, u32, bool), String> {
        let (header, records) = read_log(log_path)?;
        let payload = mdat_payload_offset(movie_path)?;
        let file_len = std::fs::metadata(movie_path).map_err(|e| format!("{movie_path}: {e}"))?.len();
        let available = file_len.saturating_sub(payload);
        let video_idx = header.tracks.iter().position(|t| t.video.is_some()).ok_or_else(|| "recovery log has no video track".to_string())?;
        let (width, height) = header.tracks[video_idx].video.as_ref().map(|v| (u32::from(v.width), u32::from(v.height))).unwrap_or((0, 0));
        let video_timescale = header.tracks[video_idx].timescale.max(1);
        let mut src = std::fs::File::open(movie_path).map_err(|e| format!("{movie_path}: {e}"))?;
        src.seek(SeekFrom::Start(payload)).map_err(|e| format!("{movie_path}: {e}"))?;
        let tmp = format!("{movie_path}.salvage");
        let file = std::fs::File::create(&tmp).map_err(|e| format!("{tmp}: {e}"))?;
        let mut writer = Mp4Writer::new(std::io::BufWriter::new(file), WriterOptions::new(Brand::Mov)).map_err(|e| format!("{tmp}: {e}"))?;
        let mut track_indices = Vec::with_capacity(header.tracks.len());
        for track in &header.tracks {
            let entry = log_entry(track).ok_or_else(|| "unsupported recovery track".to_string())?;
            let idx = writer.add_track(TrackConfig::new(entry, track.timescale.max(1))).map_err(|e| format!("{tmp}: {e}"))?;
            track_indices.push(idx);
        }
        let mut frames = 0u64;
        let mut video_units = 0u64;
        let mut audio_seen = false;
        let mut consumed = 0u64;
        for rec in records {
            let len = u64::from(rec.len);
            if consumed.saturating_add(len) > available || rec.len > 256 * 1024 * 1024 {
                break;
            }
            let Some(track) = header.tracks.get(usize::from(rec.track)) else {
                break;
            };
            let Some(&writer_track) = track_indices.get(usize::from(rec.track)) else {
                break;
            };
            let mut data = vec![0u8; rec.len as usize];
            src.read_exact(&mut data).map_err(|e| format!("{movie_path}: {e}"))?;
            consumed += len;
            if track.video.is_some() {
                writer
                    .write_sample(writer_track, WriteSample { data: &data, duration: rec.duration.max(1), composition_offset: rec.comp, is_sync: rec.sync })
                    .map_err(|e| format!("{tmp}: {e}"))?;
                frames += 1;
                video_units += u64::from(rec.duration.max(1));
            } else {
                writer
                    .write_sample(writer_track, WriteSample { data: &data, duration: 1, composition_offset: 0, is_sync: true })
                    .map_err(|e| format!("{tmp}: {e}"))?;
                audio_seen = true;
            }
        }
        if frames == 0 {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{log_path}: no complete frame could be recovered"));
        }
        let mut out = writer.finish().map_err(|e| format!("{tmp}: {e}"))?;
        out.flush().map_err(|e| format!("{tmp}: {e}"))?;
        drop(out);
        std::fs::rename(&tmp, movie_path).map_err(|e| format!("{movie_path}: {e}"))?;
        let duration = Tick::from_units(video_units as i64, i64::from(video_timescale));
        Ok((frames, duration, width, height, audio_seen))
    }

    /// Rebuilds the unfinished trailing segment described by a manifest's `partial` entry. Returns
    /// `None` when its log or raw movie is missing or no complete sample can be recovered.
    pub(super) fn salvage_partial(partial: &PartialSegment) -> Option<SegmentDone> {
        let log = partial.log.as_deref()?;
        if !std::path::Path::new(log).exists() || !std::path::Path::new(&partial.path).exists() {
            return None;
        }
        let (frames, duration, width, height, audio) = match salvage_one(log, &partial.path) {
            Ok(ok) => ok,
            Err(e) => {
                log::warn!("could not recover the unfinished capture segment {}: {e}", partial.index);
                return None;
            }
        };
        let _ = std::fs::remove_file(log);
        let mut camera_path = None;
        let mut camera = false;
        if let (Some(cam_log), Some(cam_path)) = (partial.camera_log.as_deref(), partial.camera_path.as_deref())
            && std::path::Path::new(cam_log).exists()
            && std::path::Path::new(cam_path).exists()
        {
            match salvage_one(cam_log, cam_path) {
                Ok(_) => {
                    let _ = std::fs::remove_file(cam_log);
                    camera_path = Some(cam_path.to_string());
                    camera = true;
                }
                Err(e) => log::warn!("could not recover the unfinished camera segment: {e}"),
            }
        }
        Some(SegmentDone { path: partial.path.clone(), camera_path, frames, width: width.max(2), height: height.max(2), duration, audio, camera })
    }

    /// Approximate frame count and duration of an unfinished segment from its recovery log, for
    /// listing interrupted takes.
    pub(super) fn partial_summary(log_path: &str) -> Option<(u64, Tick)> {
        let (header, records) = read_log(log_path).ok()?;
        let (video_idx, timescale) = header.tracks.iter().enumerate().find_map(|(i, t)| t.video.as_ref().map(|_| (i, t.timescale.max(1))))?;
        let (mut frames, mut units) = (0u64, 0u64);
        for rec in records {
            if usize::from(rec.track) == video_idx {
                frames += 1;
                units += u64::from(rec.duration.max(1));
            }
        }
        (frames > 0).then(|| (frames, Tick::from_units(units as i64, i64::from(timescale))))
    }

    struct Mov {
        writer: Mp4Writer<std::io::BufWriter<std::fs::File>>,
        video: usize,
        /// Writer track index per entry of the recorder's audio list.
        audios: Vec<usize>,
        log: Option<RecoveryLog>,
    }

    /// The audio track spec `(sample_rate, channels)`.
    type AudioTrackSpec = (u32, u16);

    impl Mov {
        fn create(path: &str, width: u32, height: u32, fps: u32, audios: &[AudioTrackSpec]) -> Result<Self, String> {
            let file = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
            let mut writer = Mp4Writer::new(std::io::BufWriter::new(file), WriterOptions::new(Brand::Mov)).map_err(|e| format!("{path}: {e}"))?;
            // JPEG sample entries hold 16-bit sizes.
            let (w, h) = (
                u16::try_from(width).map_err(|_| "capture frame too tall for QuickTime")?,
                u16::try_from(height).map_err(|_| "capture frame too tall for QuickTime")?,
            );
            let _ = fps;
            let video_entry = SampleEntry::jpeg(w, h);
            let video = writer.add_track(TrackConfig::new(video_entry.clone(), VIDEO_TIMESCALE)).map_err(|e| format!("{path}: {e}"))?;
            let mut tracks = Vec::new();
            let mut log_tracks = Vec::new();
            if let Some(t) = log_track(&video_entry, VIDEO_TIMESCALE) {
                log_tracks.push(t);
            }
            for &(rate, channels) in audios {
                let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: u32::from(channels), sample_rate: f64::from(rate) };
                let entry = SampleEntry::pcm(pcm);
                let t = writer.add_track(TrackConfig::new(entry.clone(), rate)).map_err(|e| format!("{path}: {e}"))?;
                if let Some(tl) = log_track(&entry, rate) {
                    log_tracks.push(tl);
                }
                tracks.push(t);
            }
            let log = if log_tracks.len() == tracks.len() + 1 { RecoveryLog::create(&partial_log_path(path), log_tracks).ok() } else { None };
            Ok(Self { writer, video, audios: tracks, log })
        }

        fn create_encoded(path: &str, entry: SampleEntry, audios: &[AudioTrackSpec]) -> Result<Self, String> {
            let file = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
            let mut writer = Mp4Writer::new(std::io::BufWriter::new(file), WriterOptions::new(Brand::Mov)).map_err(|e| format!("{path}: {e}"))?;
            let video = writer.add_track(TrackConfig::new(entry.clone(), VIDEO_TIMESCALE)).map_err(|e| format!("{path}: {e}"))?;
            let mut tracks = Vec::new();
            let mut log_tracks = Vec::new();
            if let Some(t) = log_track(&entry, VIDEO_TIMESCALE) {
                log_tracks.push(t);
            }
            for &(rate, channels) in audios {
                let pcm = PcmConfig { bits: 16, float: false, big_endian: false, signed: true, channels: u32::from(channels), sample_rate: f64::from(rate) };
                let entry = SampleEntry::pcm(pcm);
                let t = writer.add_track(TrackConfig::new(entry.clone(), rate)).map_err(|e| format!("{path}: {e}"))?;
                if let Some(tl) = log_track(&entry, rate) {
                    log_tracks.push(tl);
                }
                tracks.push(t);
            }
            let log = if log_tracks.len() == tracks.len() + 1 { RecoveryLog::create(&partial_log_path(path), log_tracks).ok() } else { None };
            Ok(Self { writer, video, audios: tracks, log })
        }

        fn write_packet(&mut self, data: &[u8], duration: u32, composition_offset: i32, is_sync: bool) -> Result<(), String> {
            let duration = duration.max(1);
            self.writer.write_sample(self.video, WriteSample { data, duration, composition_offset, is_sync }).map_err(|e| format!("capture movie: {e}"))?;
            if let Some(log) = self.log.as_mut() {
                log.record(self.video as u8, data.len() as u32, duration, composition_offset, is_sync);
            }
            Ok(())
        }

        fn write_jpeg(&mut self, jpeg: &[u8], duration: u32) -> Result<(), String> {
            self.writer
                .write_sample(self.video, WriteSample { data: jpeg, duration, composition_offset: 0, is_sync: true })
                .map_err(|e| format!("capture movie: {e}"))?;
            if let Some(log) = self.log.as_mut() {
                log.record(self.video as u8, jpeg.len() as u32, duration, 0, true);
            }
            Ok(())
        }

        fn write_audio(&mut self, index: usize, data: &[u8], frames: u32) -> Result<(), String> {
            let Some(&track) = self.audios.get(index) else {
                return Ok(());
            };
            self.writer
                .write_sample(track, WriteSample { data, duration: frames, composition_offset: 0, is_sync: true })
                .map_err(|e| format!("capture movie: {e}"))?;
            if let Some(log) = self.log.as_mut() {
                log.record(track as u8, data.len() as u32, frames, 0, true);
            }
            Ok(())
        }

        fn finish(self) -> Result<(), String> {
            let mut out = self.writer.finish().map_err(|e| format!("capture movie: {e}"))?;
            out.flush().map_err(|e| format!("capture movie: {e}"))
        }
    }

    struct AudioRun {
        kind: String,
        gain: f32,
        stream: Box<dyn CaptureAudioStream>,
        format: InputFormat,
        channels: u16,
        written: u64,
    }

    /// Reads `frames` frames from `run`, padding any not yet delivered with silence, and returns
    /// interleaved 16-bit little-endian PCM plus the new peaks.
    fn read_audio(run: &mut AudioRun, frames: usize) -> Result<(Vec<u8>, Vec<f32>), String> {
        if let Some(e) = run.stream.error() {
            return Err(format!("capture audio ({}): {e}", run.kind));
        }
        let got = run.stream.read(frames);
        let out_ch = run.channels.max(1) as usize;
        let planar = |c: usize| -> &[f32] { got.get(c).map_or(&[], Vec::as_slice) };
        let mut pcm = Vec::with_capacity(frames * out_ch * 2);
        let mut peaks = vec![0f32; out_ch];
        for i in 0..frames {
            for (c, peak) in peaks.iter_mut().enumerate() {
                let raw = planar(c).get(i).copied().unwrap_or(0.0).clamp(-1.0, 1.0);
                let v = raw * run.gain;
                *peak = peak.max(v.abs());
                let s = (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                pcm.extend_from_slice(&s.to_le_bytes());
            }
        }
        run.written += frames as u64;
        Ok((pcm, peaks))
    }

    struct EncoderChoice {
        encoder: Box<dyn VideoEncoder>,
        codec: String,
        name: String,
        hardware: bool,
    }

    /// Opens the configured encoder. `None` means Motion JPEG, with `reason` saying why a
    /// requested codec was not used.
    fn choose_encoder(settings: &Settings, width: u32, height: u32, fps: u32) -> (Option<EncoderChoice>, Option<String>) {
        if settings.codec == "mjpeg" {
            return (None, None);
        }
        if width > u32::from(u16::MAX) || height > u32::from(u16::MAX) {
            return (None, Some("the picture is too large for the selected codec; Motion JPEG recorded".into()));
        }
        let format = match settings.codec.as_str() {
            "hevc" => Format::Hevc,
            "h264" => Format::H264,
            _ => Format::H264,
        };
        let export = ExportSettings {
            format,
            bitrate_kbps: settings.bitrate_kbps,
            hardware_encoding: if settings.hardware_encoding { HardwareEncoding::Auto } else { HardwareEncoding::Off },
            ..Default::default()
        };
        let rate = filmcraft_time::FrameRate::new(i64::from(fps.max(1)), 1);
        match open_encoder(format, width, height, rate, &export) {
            Some(Ok(enc)) => {
                let hardware = enc.hardware().is_some();
                // `auto` means hardware when available, else the simple MJPEG path; an explicit
                // software codec is allowed when hardware encoding is off.
                if settings.codec == "auto" && (!hardware || !settings.hardware_encoding) {
                    let reason = if !settings.hardware_encoding {
                        "hardware encoding is off; Motion JPEG recorded".to_string()
                    } else {
                        "no hardware H.264 encoder is available; Motion JPEG recorded".to_string()
                    };
                    return (None, Some(reason));
                }
                let codec = match format {
                    Format::Hevc => "hevc",
                    _ => "h264",
                };
                let name = enc.hardware().or_else(|| Some(enc.id())).unwrap_or("software").to_string();
                (Some(EncoderChoice { encoder: enc, codec: codec.into(), name, hardware }), None)
            }
            Some(Err(e)) => (None, Some(format!("{format:?} encoding declined ({e}); Motion JPEG recorded"))),
            None => (None, Some(format!("no {format:?} encoder is available; Motion JPEG recorded"))),
        }
    }

    pub(super) struct MatteSidecar {
        path: String,
        file: std::fs::File,
    }

    impl MatteSidecar {
        pub(super) fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
            use std::io::Write;
            self.file.write_all(bytes).map_err(|e| format!("{}: {e}", self.path))
        }
        pub(super) fn flush(&mut self) -> Result<(), String> {
            use std::io::Write;
            self.file.flush().map_err(|e| format!("{}: {e}", self.path))
        }
    }

    /// Everything one recording thread needs.
    pub(super) struct RunArgs {
        pub backend: Option<Arc<dyn CaptureBackend>>,
        pub settings: Settings,
        pub scene: Arc<Mutex<CaptureScene>>,
        pub scene_camera_backend: Option<Arc<dyn CameraBackend>>,
        pub path: String,
        pub stop: Arc<AtomicBool>,
        pub pause: Arc<AtomicBool>,
        pub progress: Arc<Mutex<Progress>>,
        pub audio: Vec<AudioStreamSpec>,
        pub camera: Option<(Option<Arc<dyn CameraBackend>>, String, String)>,
        pub manifest_path: String,
        pub gpu_backend: Option<Arc<dyn GpuCaptureBackend>>,
        pub gpu_scene_ok: bool,
        pub marker_requests: Arc<Mutex<Vec<String>>>,
        pub matte_backend: Option<Arc<dyn CameraMatteBackend>>,
        pub scenes: Arc<Mutex<Vec<CaptureScene>>>,
    }

    struct Recorder {
        backend: Option<Arc<dyn CaptureBackend>>,
        gpu_backend: Option<Arc<dyn GpuCaptureBackend>>,
        gpu: Option<Box<dyn GpuCaptureSession>>,
        gpu_scene_ok: bool,
        gpu_tried: bool,
        dropped_frames: u64,
        frame_ms: Option<f32>,
        settings: Settings,
        scene: CaptureScene,
        scene_shared: Arc<Mutex<CaptureScene>>,
        scene_camera_backend: Option<Arc<dyn CameraBackend>>,
        /// Topmost visible capture layer: where cursor events are sampled and mapped to the canvas.
        cursor_layer: Option<(String, Option<Region>, LayerTransform)>,
        stop: Arc<AtomicBool>,
        pause: Arc<AtomicBool>,
        progress: Arc<Mutex<Progress>>,
        manifest_path: String,
        base_path: String,
        marker_requests: Arc<Mutex<Vec<String>>>,
        markers: Vec<CaptureMarker>,
        camera_backend: Option<Arc<dyn CameraBackend>>,
        camera_device: String,
        camera_base: Option<String>,
        fps: u32,
        interval: Duration,
        specs: Vec<AudioTrackSpec>,
        runs: Vec<AudioRun>,
        clock_start: Instant,
        paused_total: Duration,
        pause_started: Option<Instant>,
        next_frame_at: Instant,
        last_preview_at: Option<Instant>,
        last_event_at: Option<Duration>,
        /// Completed pause spans, so event tap clicks can be placed on the active clock.
        pause_spans: Vec<(Instant, Instant)>,
        /// Sampled left-button state on the previous frame (fallback when no tap is active).
        last_down: bool,
        pending: Option<(Vec<u8>, Duration, Option<Vec<u8>>)>,
        movie: Option<Mov>,
        camera_mov: Option<Mov>,
        encoder: Option<EncoderChoice>,
        codec_name: String,
        encoder_name: String,
        hardware: bool,
        fallback_reason: Option<String>,
        encoded_starts: std::collections::VecDeque<Duration>,
        pending_packet: Option<(Vec<u8>, Duration, i32, bool)>,
        camera_pending_encoded: Option<(Vec<u8>, Duration)>,
        matte_backend: Option<Arc<dyn CameraMatteBackend>>,
        camera_matte: Option<MatteSidecar>,
        scenes_shared: Arc<Mutex<Vec<CaptureScene>>>,
        last_active_app: Option<(String, Option<String>)>,
        last_app_check: Instant,
        cursor_state: CursorState,
        cursor_events: Vec<CursorEvent>,
        key_events: Vec<KeyEvent>,
        synthetic_keys: usize,
        drag_from: Option<(f32, f32)>,
        drag_sent: bool,
        count: u64,
        width: u32,
        height: u32,
        segment_limit: f64,
        segment_index: u32,
        segments: Vec<SegmentDone>,
        segment_start_at: Duration,
        segment_start_frames: u64,
        partial_written_for: Option<u32>,
    }

    fn cursor_layer_of(scene: &CaptureScene) -> Option<(String, Option<Region>, LayerTransform)> {
        scene.layers.iter().rev().find_map(|layer| {
            if layer.visible
                && layer.opacity > 0.0
                && let LayerSource::Capture { source } = &layer.source
            {
                Some((source.clone(), layer.crop, layer.transform))
            } else {
                None
            }
        })
    }

    pub(super) fn run(args: RunArgs) -> Result<Finished, String> {
        let mut r = Recorder::new(args);
        if !r.wait_countdown()? {
            return Ok(r.empty_finished());
        }
        // Clicks during the countdown (or before the capture started) are not part of the take.
        if let Some(backend) = r.backend.as_deref() {
            let source = r.cursor_layer.as_ref().map(|(s, _, _)| s.as_str()).unwrap_or("");
            let _ = backend.clicks(source);
        }
        r.try_start_gpu();
        r.run_loop()?;
        r.finish_take()
    }

    impl Recorder {
        fn new(args: RunArgs) -> Self {
            let RunArgs {
                backend,
                settings,
                scene: scene_shared,
                scene_camera_backend,
                path,
                stop,
                pause,
                progress,
                audio,
                camera,
                manifest_path,
                gpu_backend,
                gpu_scene_ok,
                marker_requests,
                matte_backend,
                scenes,
            } = args;
            let fps = settings.fps.clamp(1, 60);
            let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
            let audio_kinds: Vec<String> = audio.iter().map(|a| a.kind.clone()).collect();
            let scene = scene_shared.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let camera_on = camera.is_some() || scene.has_camera_layer();
            let cursor_layer = cursor_layer_of(&scene);
            {
                let mut p = progress.lock().unwrap_or_else(PoisonError::into_inner);
                p.audio_kinds = audio_kinds;
                p.levels = audio.iter().map(|a| (a.kind.clone(), Vec::new())).collect();
                p.camera = camera_on;
                p.codec = "mjpeg".into();
                p.encoder = "software".into();
                p.pipeline = "cpu".into();
            }
            let specs: Vec<AudioTrackSpec> = audio
                .iter()
                .map(|a| {
                    let f = a.stream.format();
                    (f.sample_rate.max(1), f.channels.clamp(1, 2))
                })
                .collect();
            let runs: Vec<AudioRun> = audio
                .into_iter()
                .enumerate()
                .map(|(i, a)| {
                    let f = a.stream.format();
                    AudioRun { kind: a.kind, gain: a.gain, stream: a.stream, format: f, channels: specs[i].1, written: 0 }
                })
                .collect();
            let (camera_backend, camera_device, camera_base) = match camera {
                Some((b, d, p)) => (b, d, Some(p)),
                None => (None, String::new(), None),
            };
            let clock_start = Instant::now();
            Self {
                backend,
                gpu_backend,
                gpu: None,
                gpu_scene_ok,
                gpu_tried: false,
                dropped_frames: 0,
                frame_ms: None,
                settings: settings.clone(),
                scene,
                scene_shared,
                scene_camera_backend,
                cursor_layer,
                stop,
                pause,
                progress,
                manifest_path,
                base_path: path,
                marker_requests,
                markers: Vec::new(),
                matte_backend,
                camera_matte: None,
                scenes_shared: scenes,
                last_active_app: None,
                last_app_check: Instant::now(),
                camera_backend,
                camera_device,
                camera_base,
                fps,
                interval,
                specs,
                runs,
                clock_start,
                paused_total: Duration::ZERO,
                pause_started: None,
                next_frame_at: clock_start,
                last_preview_at: None,
                last_event_at: None,
                pause_spans: Vec::new(),
                last_down: false,
                pending: None,
                movie: None,
                camera_mov: None,
                encoder: None,
                codec_name: "mjpeg".into(),
                encoder_name: "software".into(),
                hardware: false,
                fallback_reason: None,
                encoded_starts: std::collections::VecDeque::new(),
                pending_packet: None,
                camera_pending_encoded: None,
                cursor_state: CursorState::default(),
                cursor_events: Vec::new(),
                key_events: Vec::new(),
                synthetic_keys: 0,
                drag_from: None,
                drag_sent: false,
                count: 0,
                width: 0,
                height: 0,
                segment_limit: settings.segment_seconds,
                segment_index: 1,
                segments: Vec::new(),
                segment_start_at: Duration::ZERO,
                segment_start_frames: 0,
                partial_written_for: None,
            }
        }

        fn empty_finished(&self) -> Finished {
            Finished {
                frames: 0,
                width: 0,
                height: 0,
                audio: Vec::new(),
                duration: Tick::ZERO,
                camera: false,
                cursor_events: Vec::new(),
                key_events: Vec::new(),
                markers: Vec::new(),
                segments: Vec::new(),
                codec: "mjpeg".into(),
                encoder: "software".into(),
                hardware: false,
                fallback_reason: None,
            }
        }

        fn set_error(&self, e: &str) {
            self.progress.lock().unwrap_or_else(PoisonError::into_inner).error = Some(e.to_string());
        }

        fn stop_runs(&mut self) {
            self.runs.iter_mut().for_each(|r| r.stream.stop());
        }

        fn active_now(&self) -> Duration {
            let mut active = Instant::now().duration_since(self.clock_start).saturating_sub(self.paused_total);
            if let Some(t) = self.pause_started {
                active = active.saturating_sub(Instant::now().saturating_duration_since(t));
            }
            active
        }

        /// The take's active clock at `at`, or `None` when `at` falls inside a pause (or before
        /// the capture clock started).
        fn active_at(&self, at: Instant) -> Option<Duration> {
            let raw = at.checked_duration_since(self.clock_start)?;
            if let Some(start) = self.pause_started
                && at >= start
            {
                return None;
            }
            let mut paused = Duration::ZERO;
            for &(start, end) in &self.pause_spans {
                if at >= end {
                    paused += end.saturating_duration_since(start);
                } else if at >= start {
                    return None;
                }
            }
            Some(raw.saturating_sub(paused))
        }

        fn wait_countdown(&mut self) -> Result<bool, String> {
            let countdown = self.settings.countdown_seconds.min(10);
            if countdown == 0 {
                return Ok(true);
            }
            let deadline = Instant::now() + Duration::from_secs(u64::from(countdown));
            loop {
                if self.stop.load(Ordering::Relaxed) {
                    self.stop_runs();
                    self.progress.lock().unwrap_or_else(PoisonError::into_inner).countdown = 0;
                    return Ok(false);
                }
                for a in self.runs.iter_mut() {
                    a.stream.discard();
                }
                let left = deadline.saturating_duration_since(Instant::now());
                let secs = left.as_secs_f64().ceil().max(0.0) as u32;
                self.progress.lock().unwrap_or_else(PoisonError::into_inner).countdown = secs;
                if left.is_zero() {
                    break;
                }
                std::thread::sleep(left.min(Duration::from_millis(15)));
            }
            self.progress.lock().unwrap_or_else(PoisonError::into_inner).countdown = 0;
            for a in self.runs.iter_mut() {
                a.stream.discard();
            }
            // The take's active clock starts when the countdown ends, not at the countdown's start.
            self.clock_start = Instant::now();
            self.next_frame_at = self.clock_start;
            Ok(true)
        }

        /// Waits until the next frame is due; returns false when stopped.
        fn wait_for_frame(&mut self) -> Result<bool, String> {
            loop {
                if self.stop.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                if self.pause.load(Ordering::Relaxed) {
                    if self.pause_started.is_none() {
                        self.pause_started = Some(Instant::now());
                    }
                    for r in self.runs.iter_mut() {
                        r.stream.discard();
                    }
                    std::thread::sleep(Duration::from_millis(15));
                    self.next_frame_at = Instant::now();
                    continue;
                }
                if let Some(t) = self.pause_started.take() {
                    let now = Instant::now();
                    self.paused_total += now.saturating_duration_since(t);
                    self.pause_spans.push((t, now));
                    self.next_frame_at = now;
                }
                self.rotate_if_due()?;
                let now = Instant::now();
                if self.next_frame_at > now {
                    std::thread::sleep((self.next_frame_at - now).min(Duration::from_millis(15)));
                    continue;
                }
                let late = now.saturating_duration_since(self.next_frame_at);
                let period = self.interval.as_secs_f64().max(1e-9);
                let skipped = (late.as_secs_f64() / period).floor() as u64;
                if skipped > 0 {
                    self.dropped_frames = self.dropped_frames.saturating_add(skipped);
                    self.progress.lock().unwrap_or_else(PoisonError::into_inner).dropped_frames = self.dropped_frames;
                }
                self.next_frame_at = now + self.interval;
                return Ok(true);
            }
        }

        fn rotate_if_due(&mut self) -> Result<(), String> {
            if self.segment_limit <= 0.0 || self.movie.is_none() {
                return Ok(());
            }
            let active_cut = self.active_now();
            if active_cut.saturating_sub(self.segment_start_at).as_secs_f64() < self.segment_limit {
                return Ok(());
            }
            self.close_segment(active_cut, false)
        }

        fn partial_info(&self) -> Option<PartialSegment> {
            let has_movie = self.movie.is_some();
            let has_camera = self.camera_mov.is_some();
            if !has_movie && !has_camera {
                return None;
            }
            let seg_path = segment_path(&self.base_path, self.segment_index);
            let camera_path = self.camera_base.as_ref().map(|b| segment_path(b, self.segment_index));
            Some(PartialSegment {
                index: self.segment_index,
                path: seg_path.clone(),
                camera_path: camera_path.clone(),
                log: has_movie.then(|| partial_log_path(&seg_path)),
                camera_log: if has_camera { camera_path.as_ref().map(|p| partial_log_path(p)) } else { None },
            })
        }

        /// Records the open segment in the manifest as soon as it starts writing, so a hard crash
        /// leaves enough metadata beside the raw movie bytes to rebuild it.
        fn announce_partial(&mut self) {
            if self.partial_written_for == Some(self.segment_index) {
                return;
            }
            let Some(partial) = self.partial_info() else {
                return;
            };
            let doc = manifest_doc(
                &self.base_path,
                &self.settings,
                &self.segments,
                &self.audio_kinds(),
                ManifestRecord { cursor_events: &self.cursor_events, key_events: &self.key_events, markers: &self.markers, partial: Some(&partial) },
            );
            let _ = write_manifest_file(&self.manifest_path, &doc);
            self.partial_written_for = Some(self.segment_index);
        }

        /// Finishes the current movie segment at `active_cut` and advances to the next segment
        /// number. `tolerate_flush_error` lets a GPU runtime failure fall back to the CPU path
        /// with the already written frames instead of failing the whole take.
        fn close_segment(&mut self, active_cut: Duration, tolerate_flush_error: bool) -> Result<(), String> {
            if let Some((last, last_at, cam_last)) = self.pending.take() {
                let micros = active_cut.saturating_sub(last_at).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                if let Some(m) = self.movie.as_mut() {
                    m.write_jpeg(&last, micros)?;
                }
                if let (Some(m), Some(c)) = (self.camera_mov.as_mut(), cam_last) {
                    m.write_jpeg(&c, micros)?;
                }
            }
            if let Err(error) = self.flush_encoder(active_cut) {
                if !tolerate_flush_error {
                    return Err(error);
                }
                log::warn!("could not flush the encoder while closing a GPU segment: {error}");
                if let Some((data, start, comp, key)) = self.pending_packet.take() {
                    let micros = active_cut.saturating_sub(start).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                    if let Some(m) = self.movie.as_mut() {
                        let _ = m.write_packet(&data, micros, comp, key);
                    }
                }
                if let Some((prev, prev_at)) = self.camera_pending_encoded.take() {
                    let micros = active_cut.saturating_sub(prev_at).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                    if let Some(m) = self.camera_mov.as_mut() {
                        let _ = m.write_jpeg(&prev, micros);
                    }
                }
                self.encoded_starts.clear();
            }
            self.encoder = None;
            // A new segment starts a new hardware session for the GPU path when one is eligible.
            self.gpu = None;
            self.gpu_tried = false;
            if let Some(m) = self.movie.take() {
                m.finish()?;
            }
            if let Some(m) = self.camera_mov.take() {
                m.finish()?;
            }
            if let Some(mut m) = self.camera_matte.take() {
                let _ = m.flush();
            }
            let frames = self.count.saturating_sub(self.segment_start_frames);
            if frames > 0 {
                self.segments.push(SegmentDone {
                    path: segment_path(&self.base_path, self.segment_index),
                    camera_path: self.camera_base.as_ref().map(|b| segment_path(b, self.segment_index)),
                    frames,
                    width: self.width,
                    height: self.height,
                    duration: Tick::from_seconds_f64(active_cut.saturating_sub(self.segment_start_at).as_secs_f64()),
                    audio: !self.runs.is_empty(),
                    camera: self.camera_base.is_some(),
                });
                let _ = write_manifest_file(
                    &self.manifest_path,
                    &manifest_doc(
                        &self.base_path,
                        &self.settings,
                        &self.segments,
                        &self.audio_kinds(),
                        ManifestRecord { cursor_events: &self.cursor_events, key_events: &self.key_events, markers: &self.markers, partial: None },
                    ),
                );
                self.segment_index = self.segment_index.saturating_add(1);
            }
            self.segment_start_at = active_cut;
            self.segment_start_frames = self.count;
            self.partial_written_for = None;
            self.next_frame_at = Instant::now();
            Ok(())
        }

        fn audio_kinds(&self) -> Vec<String> {
            self.runs.iter().map(|r| r.kind.clone()).collect()
        }

        fn flush_encoder(&mut self, active_end: Duration) -> Result<(), String> {
            let mut flushed: Vec<(Vec<u8>, bool, i32)> = Vec::new();
            if let Some(gpu) = self.gpu.as_mut() {
                for pkt in gpu.flush().map_err(|e| format!("capture encode: {e}"))? {
                    flushed.push((pkt.data, pkt.key, 0));
                }
            } else if let Some(c) = self.encoder.as_mut() {
                let timescale = c.encoder.timescale().max(1);
                for pkt in c.encoder.flush().map_err(|e| format!("capture encode: {e}"))? {
                    let comp = (i64::from(pkt.composition_offset) * i64::from(VIDEO_TIMESCALE) / i64::from(timescale)) as i32;
                    flushed.push((pkt.data, pkt.key, comp));
                }
            }
            for (data, key, comp) in flushed {
                let start = self.encoded_starts.pop_front().unwrap_or(active_end);
                self.write_packet_after_pending(data, start, comp, key)?;
            }
            if let Some((data, start, comp, key)) = self.pending_packet.take() {
                let micros = active_end.saturating_sub(start).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                if let Some(m) = self.movie.as_mut() {
                    m.write_packet(&data, micros, comp, key)?;
                }
            }
            if let Some((prev, prev_at)) = self.camera_pending_encoded.take() {
                let micros = active_end.saturating_sub(prev_at).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                if let Some(m) = self.camera_mov.as_mut() {
                    m.write_jpeg(&prev, micros)?;
                }
            }
            self.encoded_starts.clear();
            Ok(())
        }

        /// Writes `data` after the previously buffered encoded packet (whose duration is the wall
        /// time between their presentation starts), keeping `data` pending until its end is known.
        fn write_packet_after_pending(&mut self, data: Vec<u8>, start: Duration, comp: i32, key: bool) -> Result<(), String> {
            if let Some((prev, prev_start, prev_comp, prev_key)) = self.pending_packet.take() {
                let micros = start.saturating_sub(prev_start).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                if let Some(m) = self.movie.as_mut() {
                    m.write_packet(&prev, micros, prev_comp, prev_key)?;
                }
            }
            self.pending_packet = Some((data, start, comp, key));
            Ok(())
        }

        fn run_loop(&mut self) -> Result<(), String> {
            while self.wait_for_frame()? {
                self.try_start_gpu();
                let frame_time = self.active_now();
                let frame_start = Instant::now();
                self.check_scene_trigger();
                let current = self.scene_shared.lock().unwrap_or_else(PoisonError::into_inner).clone();
                let current_id = current.id;
                if current != self.scene {
                    self.scene = current;
                    self.cursor_layer = cursor_layer_of(&self.scene);
                    let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
                    p.active_scene = Some(current_id);
                }
                let result = if self.gpu.is_some() { self.capture_gpu_frame(frame_time) } else { self.capture_cpu_scene(frame_time) };
                if let Err(e) = result {
                    self.set_error(&e);
                    self.stop_runs();
                    return Err(e);
                }
                self.record_load(frame_start.elapsed());
            }
            Ok(())
        }

        /// Samples the active application at most four times a second and switches to the first
        /// scene with a matching trigger when the application in front changes.
        fn check_scene_trigger(&mut self) {
            if self.last_app_check.elapsed() < Duration::from_millis(250) {
                return;
            }
            self.last_app_check = Instant::now();
            let Some(app) = self.backend.as_deref().and_then(CaptureBackend::active_app) else {
                return;
            };
            let key = (app.id.clone(), app.window_title.clone());
            if self.last_active_app.as_ref() == Some(&key) {
                return;
            }
            self.last_active_app = Some(key);
            let choices = self.scenes_shared.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let Some(chosen) = choices.into_iter().find(|scene| scene.triggers.iter().any(|t| t.matches(&app))) else {
                return;
            };
            if chosen.id == self.scene.id {
                return;
            }
            let name = if app.name.is_empty() { app.id.clone() } else { app.name.clone() };
            let detail = match app.window_title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                Some(title) => format!("{name} — {title}"),
                None => name,
            };
            log::info!("capture scene trigger: active application `{detail}` selects scene {} ({})", chosen.id, chosen.name);
            self.scene = chosen.clone();
            self.cursor_layer = cursor_layer_of(&self.scene);
            *self.scene_shared.lock().unwrap_or_else(PoisonError::into_inner) = chosen.clone();
            let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
            p.active_scene = Some(chosen.id);
            p.scene_reason = Some(format!("active application {detail}"));
        }

        /// Starts the host GPU compositor + hardware encoder when the settings, scene and host
        /// allow it; failure keeps the CPU path and records why in `pipelineReason`.
        fn try_start_gpu(&mut self) {
            if self.gpu.is_some() || self.gpu_tried {
                return;
            }
            self.gpu_tried = true;
            if !self.gpu_scene_ok {
                return;
            }
            let Some(codec) = gpu_codec_for(&self.settings) else {
                return;
            };
            let Some(backend) = self.gpu_backend.clone() else {
                return;
            };
            let spec = GpuCaptureSpec {
                width: self.settings.width,
                height: self.settings.height,
                fps: self.fps,
                codec: codec.to_string(),
                bitrate_kbps: self.settings.bitrate_kbps,
                keyframe_interval: (self.fps * 2).max(1),
            };
            match backend.start(spec) {
                Ok(session) => {
                    if !session.hardware() {
                        let why = "the GPU capture pipeline did not create a hardware encoder".to_string();
                        log::info!("GPU capture pipeline unavailable ({why}); using CPU composition");
                        let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
                        p.pipeline = "cpu".into();
                        p.pipeline_reason = Some(why);
                        return;
                    }
                    self.codec_name = session.codec().to_string();
                    self.encoder_name = session.encoder_name().to_string();
                    self.hardware = true;
                    self.gpu = Some(session);
                    let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
                    p.codec = self.codec_name.clone();
                    p.encoder = self.encoder_name.clone();
                    p.hardware = true;
                    p.pipeline = "gpu".into();
                    p.pipeline_reason = None;
                }
                Err(e) => {
                    log::info!("GPU capture pipeline unavailable ({e}); using CPU composition");
                    self.gpu = None;
                    let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
                    p.pipeline = "cpu".into();
                    p.pipeline_reason = Some(e);
                }
            }
        }

        fn capture_cpu_scene(&mut self, frame_time: Duration) -> Result<(), String> {
            let frame = scene_frame(
                self.backend.as_deref(),
                self.scene_camera_backend.as_deref(),
                &self.settings,
                &self.scene,
                self.settings.width,
                self.settings.height,
                self.count,
            )?;
            self.capture_frame(frame, frame_time)
        }

        /// Switches from a failed GPU pipeline to the CPU compositor: the frames already written
        /// to the current segment are finalized into their own movie and the next frame starts a
        /// CPU-encoded segment.
        fn fallback_from_gpu(&mut self, why: String) -> Result<(), String> {
            let active_cut = self.active_now();
            log::warn!("GPU capture failed ({why}); switching to CPU composition");
            if self.movie.is_some() || self.count > self.segment_start_frames {
                self.close_segment(active_cut, true)?;
            } else {
                self.pending_packet = None;
                self.encoded_starts.clear();
            }
            self.gpu = None;
            self.gpu_tried = true;
            self.encoder = None;
            let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
            p.pipeline = "cpu".into();
            p.pipeline_reason = Some(format!("GPU capture failed ({why}); continuing on the CPU compositor"));
            Ok(())
        }

        fn capture_gpu_frame(&mut self, frame_time: Duration) -> Result<(), String> {
            let want_preview = self.last_preview_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(120));
            let encoded = {
                let Some(gpu) = self.gpu.as_mut() else {
                    return Ok(());
                };
                gpu.encode_scene(&self.scene, self.count, want_preview)
            };
            let out = match encoded {
                Ok(out) => out,
                Err(why) => {
                    self.fallback_from_gpu(why)?;
                    return self.capture_cpu_scene(frame_time);
                }
            };
            let GpuFrame { packets, sample_entry, timescale: _, preview } = out;
            let obs = self.collect_cursor(frame_time);
            self.collect_keys(frame_time);
            self.collect_markers(frame_time);
            let camera_jpeg = self.camera_jpeg(self.count)?;
            self.write_gpu_frame(packets, sample_entry, frame_time, camera_jpeg)?;
            self.announce_partial();
            self.count += 1;
            self.width = self.settings.width;
            self.height = self.settings.height;
            if let Some(preview) = preview {
                self.update_preview_gpu(preview, obs, frame_time);
            }
            let active = self.active_now();
            self.write_audio(active)?;
            let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
            p.frames = self.count;
            p.width = self.width;
            p.height = self.height;
            p.elapsed = Tick::from_seconds_f64(active.as_secs_f64());
            Ok(())
        }

        fn write_gpu_frame(
            &mut self,
            packets: Vec<GpuPacket>,
            sample_entry: SampleEntry,
            frame_time: Duration,
            camera_jpeg: Option<Vec<u8>>,
        ) -> Result<(), String> {
            if self.movie.is_none() {
                let seg_path = segment_path(&self.base_path, self.segment_index);
                self.movie = Some(Mov::create_encoded(&seg_path, sample_entry, &self.specs)?);
            }
            self.encoded_starts.push_back(frame_time);
            for pkt in packets {
                let start = self.encoded_starts.pop_front().unwrap_or(frame_time);
                self.write_packet_after_pending(pkt.data, start, 0, pkt.key)?;
            }
            if let Some(c) = camera_jpeg {
                if let Some((prev, prev_at)) = self.camera_pending_encoded.take() {
                    let micros = frame_time.saturating_sub(prev_at).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                    if let Some(m) = self.camera_mov.as_mut() {
                        m.write_jpeg(&prev, micros)?;
                    }
                }
                self.camera_pending_encoded = Some((c, frame_time));
            }
            Ok(())
        }

        fn update_preview_gpu(&mut self, mut frame: Frame, obs: Option<CursorObs>, frame_time: Duration) {
            self.last_preview_at = Some(Instant::now());
            let wants = self.settings.cursor_visible || self.settings.click_highlight || self.settings.zoom_mode != "off" || self.settings.keystroke_callouts;
            if wants {
                apply_cursor_effects(&mut frame, &self.settings, obs, &mut self.cursor_state, frame_time, &self.key_events);
            }
            self.progress.lock().unwrap_or_else(PoisonError::into_inner).preview = Some(frame);
        }

        /// Publishes the last frame's work time and the overload/dropped-frame indicator.
        fn record_load(&mut self, work: Duration) {
            let ms = work.as_secs_f32() * 1000.0;
            let interval_ms = 1000.0 / self.fps.max(1) as f32;
            let ema = match self.frame_ms {
                Some(prev) => prev * 0.85 + ms * 0.15,
                None => ms,
            };
            self.frame_ms = Some(ema);
            let overload = ms > interval_ms || ema > interval_ms * 0.9;
            let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
            p.frame_ms = ema;
            p.overload = overload;
            p.dropped_frames = self.dropped_frames;
        }

        fn choose_encoder_if_needed(&mut self, width: u32, height: u32) {
            if self.movie.is_some() || self.encoder.is_some() {
                return;
            }
            let (choice, reason) = choose_encoder(&self.settings, width, height, self.fps);
            if let Some(c) = choice.as_ref() {
                self.codec_name = c.codec.clone();
                self.encoder_name = c.name.clone();
                self.hardware = c.hardware;
            } else {
                self.codec_name = "mjpeg".into();
                self.encoder_name = "software".into();
                self.hardware = false;
            }
            self.fallback_reason = reason;
            self.encoder = choice;
            let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
            p.codec = self.codec_name.clone();
            p.encoder = self.encoder_name.clone();
            p.hardware = self.hardware;
            p.fallback_reason = self.fallback_reason.clone();
        }

        fn capture_frame(&mut self, frame: Frame, frame_time: Duration) -> Result<(), String> {
            self.choose_encoder_if_needed(frame.width, frame.height);
            let obs = self.collect_cursor(frame_time);
            self.collect_keys(frame_time);
            self.collect_markers(frame_time);
            let camera_jpeg = self.camera_jpeg(self.count)?;
            // The movie keeps clean frames: the cursor, click ring and zoom are drawn from the
            // recorded events by the Cursor Effects effect at render time, so they stay editable.
            self.write_frame(&frame, frame_time, camera_jpeg)?;
            self.announce_partial();
            self.count += 1;
            self.width = frame.width;
            self.height = frame.height;
            self.update_preview(&frame, obs, frame_time);
            let active = self.active_now();
            self.write_audio(active)?;
            let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
            p.frames = self.count;
            p.width = self.width;
            p.height = self.height;
            p.elapsed = Tick::from_seconds_f64(active.as_secs_f64());
            Ok(())
        }

        fn push_cursor_event(&mut self, at: Duration, kind: &str, x: f32, y: f32) {
            self.cursor_events.push(CursorEvent { time: Tick::from_seconds_f64(at.as_secs_f64()).0, kind: kind.into(), x, y });
            self.progress.lock().unwrap_or_else(PoisonError::into_inner).events = self.cursor_events.len();
        }

        fn push_key_event(&mut self, at: Duration, text: &str) {
            let text = text.trim();
            if text.is_empty() {
                return;
            }
            let mut end = text.len().min(128);
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            let time = Tick::from_seconds_f64(at.as_secs_f64()).0;
            if self.key_events.last().is_some_and(|k| k.time == time && k.text == text[..end]) {
                return;
            }
            self.key_events.push(KeyEvent { time, text: text[..end].to_string() });
            self.progress.lock().unwrap_or_else(PoisonError::into_inner).keystrokes = self.key_events.len();
        }

        fn collect_keys(&mut self, frame_time: Duration) {
            let source = self.cursor_layer.as_ref().map(|(s, _, _)| s.as_str()).unwrap_or("");
            if source == "synthetic" {
                let ms = frame_time.as_millis() as u64;
                let labels = ["A", "B", "Cmd+C", "Return", "G", "H"];
                if ms >= 300 {
                    let due = ((ms - 300) / 600 + 1) as usize;
                    while self.synthetic_keys < due && self.synthetic_keys < 200 {
                        let at = Duration::from_millis(300 + self.synthetic_keys as u64 * 600);
                        let label = labels[self.synthetic_keys % labels.len()];
                        self.synthetic_keys += 1;
                        self.push_key_event(at, label);
                    }
                }
            }
            if let Some(backend) = self.backend.as_deref() {
                let keys = backend.keys();
                if keys.is_empty() {
                    return;
                }
                for key in keys {
                    if let Some(at) = self.active_at(key.at) {
                        self.push_key_event(at, &key.text);
                    }
                }
            }
        }

        fn collect_markers(&mut self, at: Duration) {
            let requests: Vec<String> = {
                let mut queue = self.marker_requests.lock().unwrap_or_else(PoisonError::into_inner);
                queue.drain(..).collect()
            };
            if requests.is_empty() {
                return;
            }
            let time = Tick::from_seconds_f64(at.as_secs_f64());
            let mut changed = false;
            for label in requests {
                if self.markers.len() >= 500 {
                    break;
                }
                let label = label.trim();
                let label = (!label.is_empty()).then(|| label.to_string());
                self.markers.push(CaptureMarker { time, label });
                changed = true;
            }
            if changed {
                self.markers.sort_by_key(|m| m.time);
                self.progress.lock().unwrap_or_else(PoisonError::into_inner).markers = self.markers.clone();
            }
        }

        fn collect_cursor(&mut self, frame_time: Duration) -> Option<CursorObs> {
            // Pointer events are always recorded, even when cursor effects are off now, so the
            // Cursor Effects effect can show the cursor, clicks and zoom after the take.
            let (source, crop, transform) = self.cursor_layer.clone()?;
            let tap = self.backend.as_deref().is_some_and(CaptureBackend::click_tap);
            let (canvas_w, canvas_h) = (self.settings.width, self.settings.height);
            if let Some(backend) = self.backend.as_deref() {
                let clicks = backend.clicks(&source);
                for c in clicks {
                    let Some(at) = self.active_at(c.at) else { continue };
                    let Some((x, y)) = map_layer_point(c.x, c.y, crop, transform, canvas_w, canvas_h) else {
                        continue;
                    };
                    self.push_cursor_event(at, if c.down { "down" } else { "up" }, x, y);
                }
            }
            let obs = sample_cursor(self.backend.as_deref(), &source, None, frame_time)?;
            let (x, y) = map_layer_point(obs.x, obs.y, crop, transform, canvas_w, canvas_h)?;
            let obs = CursorObs { x, y, down: obs.down };
            if !tap {
                let kind = if obs.down && !self.last_down {
                    Some("down")
                } else if !obs.down && self.last_down {
                    Some("up")
                } else {
                    None
                };
                if let Some(kind) = kind {
                    self.push_cursor_event(frame_time, kind, obs.x, obs.y);
                }
            }
            let due_move = self.last_event_at.is_none_or(|t| frame_time.saturating_sub(t) >= Duration::from_millis(33));
            if due_move {
                self.last_event_at = Some(frame_time);
                self.push_cursor_event(frame_time, "move", obs.x, obs.y);
            }
            if obs.down {
                match self.drag_from {
                    None => self.drag_from = Some((obs.x, obs.y)),
                    Some((sx, sy)) if !self.drag_sent && (obs.x - sx) * (obs.x - sx) + (obs.y - sy) * (obs.y - sy) > 0.02 * 0.02 => {
                        self.push_cursor_event(frame_time, "drag", obs.x, obs.y);
                        self.drag_sent = true;
                    }
                    _ => {}
                }
            } else {
                self.drag_from = None;
                self.drag_sent = false;
            }
            self.last_down = obs.down;
            Some(obs)
        }

        fn camera_jpeg(&mut self, index: u64) -> Result<Option<Vec<u8>>, String> {
            let Some(camera_base) = self.camera_base.clone() else {
                return Ok(None);
            };
            let (cw, ch) = (self.settings.camera_width, self.settings.camera_height);
            let frame = if self.camera_device == "synthetic" || (self.camera_device.is_empty() && self.camera_backend.is_none()) {
                synthetic_camera_frame(cw, ch, index)
            } else {
                let Some(b) = self.camera_backend.clone() else {
                    return Err("camera capture is not available on this system yet".into());
                };
                b.grab(&self.camera_device, cw, ch, index).map_err(|e| format!("camera: {e}"))?
            };
            if self.camera_mov.is_none() {
                let cam_path = segment_path(&camera_base, self.segment_index);
                self.camera_mov = Some(Mov::create(&cam_path, frame.width, frame.height, self.fps, &[])?);
            }
            if matches!(self.settings.camera_matte.as_str(), "blur" | "remove") {
                let Some(backend) = self.matte_backend.clone() else {
                    return Err("camera matte backend is not available".into());
                };
                backend.available().map_err(|e| format!("camera matte: {e}"))?;
                let matte = backend.matte(&frame, index).map_err(|e| format!("camera matte: {e}"))?;
                if matte.width != frame.width || matte.height != frame.height || matte.data.len() != frame.width as usize * frame.height as usize {
                    return Err("camera matte dimensions do not match the camera frame".into());
                }
                if self.camera_matte.is_none() {
                    let path = format!("{}.matte", segment_path(&camera_base, self.segment_index));
                    let file = std::fs::File::create(&path).map_err(|e| format!("{path}: {e}"))?;
                    let header = camera_matte_header(frame.width, frame.height, self.fps);
                    let mut sidecar = MatteSidecar { path, file };
                    sidecar.write(&header)?;
                    self.camera_matte = Some(sidecar);
                }
                if let Some(sidecar) = self.camera_matte.as_mut() {
                    sidecar.write(&matte.data)?;
                }
            }
            Ok(Some(encode_jpeg(&frame, self.settings.camera_quality)?))
        }

        fn write_frame(&mut self, frame: &Frame, frame_time: Duration, camera_jpeg: Option<Vec<u8>>) -> Result<(), String> {
            if self.encoder.is_some() {
                return self.write_encoded_frame(frame, frame_time, camera_jpeg);
            }
            if self.movie.is_none() {
                let seg_path = segment_path(&self.base_path, self.segment_index);
                self.movie = Some(Mov::create(&seg_path, frame.width, frame.height, self.fps, &self.specs)?);
            }
            let jpeg = encode_jpeg(frame, self.settings.quality)?;
            if let Some((prev, prev_at, cam_prev)) = self.pending.replace((jpeg, frame_time, camera_jpeg)) {
                let micros = frame_time.saturating_sub(prev_at).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                if let Some(m) = self.movie.as_mut() {
                    m.write_jpeg(&prev, micros)?;
                }
                if let (Some(m), Some(c)) = (self.camera_mov.as_mut(), cam_prev) {
                    m.write_jpeg(&c, micros)?;
                }
            }
            Ok(())
        }

        fn write_encoded_frame(&mut self, frame: &Frame, frame_time: Duration, camera_jpeg: Option<Vec<u8>>) -> Result<(), String> {
            let (packets, entry, timescale) = {
                let Some(c) = self.encoder.as_mut() else {
                    return Ok(());
                };
                let packets = c
                    .encoder
                    .encode(&EncoderFrame { width: frame.width, height: frame.height, rgba: &frame.rgba, hdr: None, index: self.count })
                    .map_err(|e| format!("capture encode: {e}"))?;
                (packets, c.encoder.sample_entry(), c.encoder.timescale().max(1))
            };
            self.encoded_starts.push_back(frame_time);
            if self.movie.is_none() {
                let seg_path = segment_path(&self.base_path, self.segment_index);
                self.movie = Some(Mov::create_encoded(&seg_path, entry, &self.specs)?);
            }
            for pkt in packets {
                let start = self.encoded_starts.pop_front().unwrap_or(frame_time);
                let comp = (i64::from(pkt.composition_offset) * i64::from(VIDEO_TIMESCALE) / i64::from(timescale)) as i32;
                self.write_packet_after_pending(pkt.data, start, comp, pkt.key)?;
            }
            if let Some(c) = camera_jpeg {
                if let Some((prev, prev_at)) = self.camera_pending_encoded.take() {
                    let micros = frame_time.saturating_sub(prev_at).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                    if let Some(m) = self.camera_mov.as_mut() {
                        m.write_jpeg(&prev, micros)?;
                    }
                }
                self.camera_pending_encoded = Some((c, frame_time));
            }
            Ok(())
        }

        fn update_preview(&mut self, frame: &Frame, obs: Option<CursorObs>, frame_time: Duration) {
            let due = self.last_preview_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(120));
            if !due {
                return;
            }
            self.last_preview_at = Some(Instant::now());
            let wants = self.settings.cursor_visible || self.settings.click_highlight || self.settings.zoom_mode != "off" || self.settings.keystroke_callouts;
            let mut drawn;
            let shown = if wants {
                drawn = frame.clone();
                apply_cursor_effects(&mut drawn, &self.settings, obs, &mut self.cursor_state, frame_time, &self.key_events);
                &drawn
            } else {
                frame
            };
            if let Some(pv) = downsample_nearest(shown, 640, 360) {
                self.progress.lock().unwrap_or_else(PoisonError::into_inner).preview = Some(pv);
            }
        }

        fn write_audio(&mut self, active: Duration) -> Result<(), String> {
            for (i, r) in self.runs.iter_mut().enumerate() {
                let rate = u64::from(r.format.sample_rate.max(1));
                let target = (active.as_secs_f64() * rate as f64).round() as u64;
                let want = target.saturating_sub(r.written) as usize;
                if want == 0 {
                    continue;
                }
                let (pcm, peaks) = read_audio(r, want).inspect_err(|e| {
                    self.progress.lock().unwrap_or_else(PoisonError::into_inner).error = Some(e.clone());
                })?;
                if let Some(m) = self.movie.as_mut() {
                    m.write_audio(i, &pcm, want as u32)?;
                }
                let mut p = self.progress.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(slot) = p.levels.iter_mut().find(|(k, _)| *k == r.kind) {
                    slot.1 = peaks;
                }
            }
            Ok(())
        }

        fn finish_take(&mut self) -> Result<Finished, String> {
            self.stop_runs();
            let active_end = self.active_now();
            self.collect_markers(active_end);
            self.flush_encoder(active_end)?;
            if let Some((last, last_at, cam_last)) = self.pending.take() {
                let micros = active_end.saturating_sub(last_at).as_micros().clamp(1000, u128::from(u32::MAX)) as u32;
                if let Some(m) = self.movie.as_mut() {
                    m.write_jpeg(&last, micros)?;
                }
                if let (Some(m), Some(c)) = (self.camera_mov.as_mut(), cam_last) {
                    m.write_jpeg(&c, micros)?;
                }
            }
            // Pad any audio still owed to the end of the take with silence.
            for (i, r) in self.runs.iter_mut().enumerate() {
                let rate = u64::from(r.format.sample_rate.max(1));
                let target = (active_end.as_secs_f64() * rate as f64).round() as u64;
                let want = target.saturating_sub(r.written) as usize;
                if want > 0 {
                    let (pcm, _) = read_audio(r, want)?;
                    if let Some(m) = self.movie.as_mut() {
                        m.write_audio(i, &pcm, want as u32)?;
                    }
                }
            }
            let audio_kinds = self.audio_kinds();
            if let Some(m) = self.movie.take() {
                m.finish()?;
            }
            if let Some(m) = self.camera_mov.take() {
                m.finish()?;
            }
            if let Some(mut m) = self.camera_matte.take() {
                let _ = m.flush();
            }
            if self.count > self.segment_start_frames {
                self.segments.push(SegmentDone {
                    path: segment_path(&self.base_path, self.segment_index),
                    camera_path: self.camera_base.as_ref().map(|b| segment_path(b, self.segment_index)),
                    frames: self.count.saturating_sub(self.segment_start_frames),
                    width: self.width,
                    height: self.height,
                    duration: Tick::from_seconds_f64(active_end.saturating_sub(self.segment_start_at).as_secs_f64()),
                    audio: !audio_kinds.is_empty(),
                    camera: self.camera_base.is_some(),
                });
            }
            self.cursor_events.sort_by_key(|e| e.time);
            let _ = write_manifest_file(
                &self.manifest_path,
                &manifest_doc(
                    &self.base_path,
                    &self.settings,
                    &self.segments,
                    &audio_kinds,
                    ManifestRecord { cursor_events: &self.cursor_events, key_events: &self.key_events, markers: &self.markers, partial: None },
                ),
            );
            let duration = Tick::from_seconds_f64(active_end.as_secs_f64());
            Ok(Finished {
                frames: self.count,
                width: self.width,
                height: self.height,
                audio: audio_kinds,
                duration,
                camera: self.camera_base.is_some(),
                cursor_events: std::mem::take(&mut self.cursor_events),
                key_events: std::mem::take(&mut self.key_events),
                markers: std::mem::take(&mut self.markers),
                segments: std::mem::take(&mut self.segments),
                codec: self.codec_name.clone(),
                encoder: self.encoder_name.clone(),
                hardware: self.hardware,
                fallback_reason: self.fallback_reason.clone(),
            })
        }
    }
}

/// Opens the configured microphone/system-audio streams, or returns why one could not open.
#[cfg(not(target_arch = "wasm32"))]
fn open_audio(s: &Session, settings: &Settings, synthetic_allowed: bool) -> Result<Vec<recorder::AudioStreamSpec>> {
    use recorder::AudioStreamSpec;
    const RATE: u32 = 48_000;
    let mut specs: Vec<AudioStreamSpec> = Vec::new();
    let stop_all = |specs: &mut Vec<AudioStreamSpec>| specs.iter_mut().for_each(|a| a.stream.stop());
    let open_synthetic =
        |kind: &str, gain: f32| -> AudioStreamSpec { AudioStreamSpec { kind: kind.to_string(), gain, stream: Box::new(SyntheticAudio::new(kind, RATE)) } };
    if !settings.microphone.is_empty() {
        if settings.microphone == "synthetic" {
            if !synthetic_allowed {
                // Synthetic audio may be paired with the test pattern or any source for testing.
            }
            specs.push(open_synthetic("microphone", settings.mic_gain));
        } else {
            let Some(backend) = s.capture.audio.clone() else {
                return Err(bad("capture.start", "microphone capture is not available on this system yet"));
            };
            let device = if settings.microphone == "default" { "" } else { settings.microphone.as_str() };
            match backend.start("microphone", device, RATE) {
                Ok(stream) => specs.push(AudioStreamSpec { kind: "microphone".into(), gain: settings.mic_gain, stream }),
                Err(e) => {
                    stop_all(&mut specs);
                    return Err(bad("capture.start", format!("microphone: {e}")));
                }
            }
        }
    }
    if settings.system_audio {
        if synthetic_allowed {
            specs.push(open_synthetic("system", settings.system_gain));
        } else {
            let Some(backend) = s.capture.audio.clone() else {
                stop_all(&mut specs);
                return Err(bad("capture.start", "system audio capture is not available on this system yet"));
            };
            match backend.start("system", "", RATE) {
                Ok(stream) => specs.push(AudioStreamSpec { kind: "system".into(), gain: settings.system_gain, stream }),
                Err(e) => {
                    stop_all(&mut specs);
                    return Err(bad("capture.start", format!("system audio: {e}")));
                }
            }
        }
    }
    Ok(specs)
}

#[cfg(not(target_arch = "wasm32"))]
fn start(s: &mut Session, p: &Value) -> Result<Value> {
    if s.capture.recording() {
        return Err(bad("capture.start", "a screen capture is already recording"));
    }
    let settings = apply_settings(&s.capture.settings, p)?.checked();
    if settings.auto_sequence {
        let _ = resolve_capture_target(s, &settings, "capture.start")?;
    }
    let source = s.capture.resolved_source();
    let scene = if s.capture.scenes.is_empty() { CaptureScene::from_settings(&settings, &source) } else { s.capture.active_scene() };
    // A scene that shows a camera layer composites it into the recorded picture; validate its
    // camera devices now so a missing camera fails before the recording starts.
    for layer in &scene.layers {
        if let LayerSource::Camera { device } = &layer.source {
            let synthetic = device == "synthetic" || (device.is_empty() && s.capture.camera.is_none());
            if !synthetic && s.capture.camera.is_none() {
                return Err(bad("capture.start", format!("{}: camera capture is not available on this system yet", layer.name)));
            }
        }
    }
    if matches!(settings.camera_matte.as_str(), "blur" | "remove") {
        let separate_camera = settings.camera && !scene.has_camera_layer();
        if !separate_camera {
            return Err(bad("capture.start", "cameraMatte needs `camera: true` with a separate Camera track; scene camera layers are already composited"));
        }
        if let Err(reason) = s.capture.matte_availability() {
            return Err(bad("capture.start", format!("camera matte: {reason}")));
        }
    }
    if let Some(backend) = s.capture.backend.as_ref() {
        backend.set_fps(settings.fps.clamp(1, 60));
    }
    let synthetic_audio = source == "synthetic"
        || scene.layers.iter().any(|layer| match &layer.source {
            LayerSource::Capture { source } => source == "synthetic",
            LayerSource::Camera { device } => device == "synthetic",
            LayerSource::Color { .. } | LayerSource::Text { .. } => false,
        });
    let audio = open_audio(s, &settings, synthetic_audio)?;
    remember_capture_settings(s, &settings)?;
    s.capture.settings = settings.clone();
    s.capture.last_error = None;
    let dir = crate::voiceover::media_dir(s, p, "Screen Recordings")?;
    let path = unique_mov_path(s, &dir, "Capture")?;
    std::fs::create_dir_all(&dir).map_err(|e| {
        audio.iter().for_each(|_| {});
        EngineError::Other(format!("{dir}: {e}"))
    })?;
    // Camera: the synthetic camera works with the test pattern (and for tests); a real source
    // needs a host camera backend.
    let mut camera_arg: Option<(Option<Arc<dyn CameraBackend>>, String, String)> = None;
    let mut camera_path_out: Option<String> = None;
    if settings.camera && !scene.has_camera_layer() {
        let device = if settings.camera_device.is_empty() {
            if source == "synthetic" { "synthetic".to_string() } else { String::new() }
        } else {
            settings.camera_device.clone()
        };
        if device == "synthetic" {
            let cam_path = unique_mov_path(s, &dir, "Camera")?;
            camera_path_out = Some(cam_path.clone());
            camera_arg = Some((None, device, cam_path));
        } else {
            let Some(cb) = s.capture.camera.clone() else {
                audio.iter().for_each(|_| {});
                return Err(bad("capture.start", "camera capture is not available on this system yet"));
            };
            let cam_path = unique_mov_path(s, &dir, "Camera")?;
            camera_path_out = Some(cam_path.clone());
            camera_arg = Some((Some(cb), device, cam_path));
        }
    }
    let manifest_path = manifest_path_for(&path);
    let audio_kinds_for_manifest: Vec<String> = audio.iter().map(|a| a.kind.clone()).collect();
    write_manifest_file(
        &manifest_path,
        &manifest_doc(&path, &settings, &[], &audio_kinds_for_manifest, ManifestRecord { cursor_events: &[], key_events: &[], markers: &[], partial: None }),
    )
    .map_err(EngineError::Other)?;
    let manifest_thread = manifest_path.clone();
    let backend = s.capture.backend.clone();
    let gpu_backend = s.capture.gpu.clone();
    let gpu_scene_ok = gpu_scene_supported(&scene) && s.capture.scenes().iter().all(gpu_scene_supported);
    let scene_camera_backend = s.capture.camera.clone();
    let scene_shared = Arc::new(Mutex::new(scene.clone()));
    let scenes_shared = Arc::new(Mutex::new(s.capture.scenes()));
    let matte_backend = s.capture.matte.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let pause = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(Mutex::new(Progress { countdown: settings.countdown_seconds.min(10), ..Default::default() }));
    let marker_requests = Arc::new(Mutex::new(Vec::new()));
    let (backend, settings_thread, scene_thread, path_thread) = (backend, settings.clone(), Arc::clone(&scene_shared), path.clone());
    let scenes_thread = Arc::clone(&scenes_shared);
    let (stop_thread, pause_thread, progress_thread) = (stop.clone(), pause.clone(), progress.clone());
    let marker_thread = Arc::clone(&marker_requests);
    let spawned = std::thread::Builder::new().name("filmcraft-capture".into()).spawn(move || {
        recorder::run(recorder::RunArgs {
            backend,
            settings: settings_thread,
            scene: scene_thread,
            scene_camera_backend,
            path: path_thread,
            stop: stop_thread,
            pause: pause_thread,
            progress: progress_thread,
            audio,
            camera: camera_arg,
            manifest_path: manifest_thread,
            gpu_backend,
            gpu_scene_ok,
            marker_requests: marker_thread,
            matte_backend,
            scenes: scenes_thread,
        })
    });
    let handle = match spawned {
        Ok(h) => h,
        Err(e) => return Err(bad("capture.start", format!("could not start the capture thread: {e}"))),
    };
    s.capture.active = Some(Active {
        handle: Some(handle),
        stop,
        pause,
        progress,
        path,
        camera_path: camera_path_out,
        manifest_path,
        settings,
        scene: scene_shared,
        scenes: scenes_shared,
        marker_requests,
    });
    Ok(s.capture.status_value())
}

#[cfg(target_arch = "wasm32")]
fn start(s: &mut Session, _p: &Value) -> Result<Value> {
    let _ = s;
    Err(bad("capture.start", "screen capture is not available in the browser"))
}

fn pause(s: &mut Session, _p: &Value) -> Result<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(a) = s.capture.active.as_ref() {
        if a.progress.lock().unwrap_or_else(PoisonError::into_inner).countdown > 0 {
            return Err(bad("capture.pause", "the capture is counting down; cancel it instead"));
        }
        a.pause.store(true, Ordering::Relaxed);
        return Ok(s.capture.status_value());
    }
    let _ = s;
    Err(bad("capture.pause", "no screen capture is recording"))
}
fn resume(s: &mut Session, _p: &Value) -> Result<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(a) = s.capture.active.as_ref() {
        if a.progress.lock().unwrap_or_else(PoisonError::into_inner).countdown > 0 {
            return Err(bad("capture.resume", "the capture is counting down"));
        }
        a.pause.store(false, Ordering::Relaxed);
        return Ok(s.capture.status_value());
    }
    let _ = s;
    Err(bad("capture.resume", "no screen capture is recording"))
}

fn stop(s: &mut Session, p: &Value) -> Result<Value> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, p);
        return Err(bad("capture.stop", "screen capture is not available in the browser"));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(active) = s.capture.active.take() else {
            return Err(bad("capture.stop", "no screen capture is recording"));
        };
        active.stop.store(true, Ordering::Relaxed);
        let joined = match active.handle {
            Some(h) => h.join(),
            None => Ok(Err("the capture thread was already gone".to_string())),
        };
        let discarded = bool_p(p, "discard").unwrap_or(false);
        let assist_settings = active.settings.clone();
        let cleanup = |path: &str, cam: &Option<String>| {
            let _ = std::fs::remove_file(path);
            if let Some(c) = cam {
                let _ = std::fs::remove_file(c);
            }
        };
        let finished = match joined {
            Ok(Ok(f)) => f,
            Ok(Err(e)) => {
                cleanup(&active.path, &active.camera_path);
                s.capture.last_error = Some(e.clone());
                return Err(bad("capture.stop", e));
            }
            Err(_) => {
                cleanup(&active.path, &active.camera_path);
                let e = "the capture thread stopped unexpectedly".to_string();
                s.capture.last_error = Some(e.clone());
                return Err(bad("capture.stop", e));
            }
        };
        let path = active.path;
        let camera_path = active.camera_path.clone();
        let manifest_path = active.manifest_path.clone();
        if discarded || finished.frames == 0 {
            cleanup(&path, &camera_path);
            for seg in &finished.segments {
                let _ = std::fs::remove_file(&seg.path);
                if let Some(c) = &seg.camera_path {
                    let _ = std::fs::remove_file(c);
                }
            }
            let _ = std::fs::remove_file(&manifest_path);
            return Ok(json!({"recording": false, "placed": false, "path": path, "frames": finished.frames}));
        }
        // Cursor events sidecar beside the movie, for inspection and later re-rendering.
        let effects_path = if finished.cursor_events.is_empty() && finished.key_events.is_empty() {
            None
        } else {
            let sidecar = std::path::Path::new(&path).with_extension("events.json").to_string_lossy().into_owned();
            let doc = json!({
                "version": 1,
                "width": finished.width,
                "height": finished.height,
                "fps": active.settings.fps.max(1),
                "events": finished.cursor_events,
                "keyEvents": finished.key_events,
                "markers": finished.markers,
            });
            std::fs::write(&sidecar, serde_json::to_vec(&doc).unwrap_or_default()).ok().map(|()| sidecar)
        };
        let fps = active.settings.fps.clamp(1, 60);
        let rate = FrameRate::new(i64::from(fps), 1);
        let target = if active.settings.auto_sequence { resolve_capture_target(s, &active.settings, "capture.stop")? } else { None };
        let duration = if finished.duration > Tick::ZERO { finished.duration } else { Tick::from_units(finished.frames as i64, i64::from(fps)) };
        let (width, height) = (finished.width.max(2), finished.height.max(2));
        let audio_kinds = finished.audio.clone();
        let has_audio = !audio_kinds.is_empty();
        let mut segments_done = finished.segments.clone();
        if segments_done.is_empty() {
            segments_done.push(SegmentDone {
                path: path.clone(),
                camera_path: camera_path.clone(),
                frames: finished.frames,
                width,
                height,
                duration,
                audio: has_audio,
                camera: finished.camera,
            });
        }
        let mut settings = SequenceSettings { width, height, frame_rate: rate, ..Default::default() };
        settings.preset = format!("{width}x{height} {fps} i/s");
        let label = if target.is_some() { "Add Capture to Timeline" } else { "Create Capture Sequence" };
        let name = if active.settings.auto_sequence && target.is_none() { Some(unique_sequence_name(s)) } else { None };
        let placed = import_capture_segments(
            s,
            label,
            &segments_done,
            &ExportSpec {
                sequence: &settings,
                audio_kinds: &audio_kinds,
                rate,
                name: name.as_deref(),
                target,
                camera_size: assist_settings.camera_size,
                camera_corner: &assist_settings.camera_corner,
                cursor: (!finished.cursor_events.is_empty() || !finished.key_events.is_empty()).then_some(CursorSpec {
                    settings: &assist_settings,
                    events: &finished.cursor_events,
                    keys: &finished.key_events,
                }),
                markers: &finished.markers,
                capture: &assist_settings,
            },
        )?;
        let _ = std::fs::remove_file(&manifest_path);
        let first_item = placed.items[0].0;
        let camera_item = placed.items[0].1;
        if let (Some(seq_id), Some(clip_id)) = (placed.sequence, placed.first_clip) {
            // Open the new sequence, as an import with Place on the timeline does.
            if !s.state.open_sequences.contains(&seq_id) {
                s.state.open_sequences.push(seq_id);
            }
            s.state.active_sequence = Some(seq_id);
            s.state.playheads.insert(seq_id, placed.start);
            s.state.selection.clear();
            let take = Take {
                path: path.clone(),
                frames: finished.frames,
                width,
                height,
                fps,
                duration,
                item: Some(first_item.0),
                sequence: Some(seq_id.0),
                clip: Some(clip_id.0),
                audio: has_audio,
                camera: camera_path,
                camera_item: camera_item.map(|i| i.0),
                events: finished.cursor_events.len(),
                keystrokes: finished.key_events.len(),
                markers: finished.markers.clone(),
                effects_path,
                codec: finished.codec.clone(),
                encoder: finished.encoder.clone(),
                hardware: finished.hardware,
                settings: Some(assist_settings.clone()),
            };
            s.capture.record_take(take.clone());
            let wants_assist = assist_settings.assist_cut_silences
                || assist_settings.assist_cut_pauses
                || assist_settings.assist_denoise
                || assist_settings.assist_normalize
                || assist_settings.assist_captions
                || assist_settings.assist_vertical
                || assist_settings.assist_chapters;
            // Assisted edit works on a fresh capture sequence; never rewrite an existing timeline.
            let assisted = if target.is_none() && wants_assist { run_assisted_edit(s, seq_id, &assist_settings).ok() } else { None };
            return Ok(json!({
                "recording": false,
                "placed": true,
                "appended": target.is_some(),
                "assisted": assisted,
                "path": path,
                "item": first_item.0,
                "sequence": seq_id.0,
                "clip": clip_id.0,
                "frames": finished.frames,
                "width": width,
                "height": height,
                "fps": fps,
                "audio": has_audio,
                "audioTracks": audio_kinds,
                "camera": finished.camera,
                "events": finished.cursor_events.len(),
                "keystrokes": finished.key_events.len(),
                "markers": finished.markers.len(),
                "codec": finished.codec,
                "encoder": finished.encoder,
                "hardware": finished.hardware,
                "fallbackReason": finished.fallback_reason,
                "segments": segments_done.len(),
                "duration": duration.0,
                "take": take,
            }));
        }
        let take = Take {
            path: path.clone(),
            frames: finished.frames,
            width,
            height,
            fps,
            duration,
            item: Some(first_item.0),
            sequence: None,
            clip: None,
            audio: has_audio,
            camera: camera_path,
            camera_item: camera_item.map(|i| i.0),
            events: finished.cursor_events.len(),
            keystrokes: finished.key_events.len(),
            markers: finished.markers.clone(),
            effects_path,
            codec: finished.codec.clone(),
            encoder: finished.encoder.clone(),
            hardware: finished.hardware,
            settings: Some(assist_settings.clone()),
        };
        s.capture.record_take(take.clone());
        Ok(json!({
            "recording": false,
            "placed": true,
            "item": first_item.0,
            "path": path,
            "frames": finished.frames,
            "audio": has_audio,
            "audioTracks": audio_kinds,
            "camera": finished.camera,
            "events": finished.cursor_events.len(),
            "keystrokes": finished.key_events.len(),
            "markers": finished.markers.len(),
            "codec": finished.codec,
            "encoder": finished.encoder,
            "hardware": finished.hardware,
            "fallbackReason": finished.fallback_reason,
            "segments": segments_done.len(),
            "sequence": null,
            "take": take,
        }))
    }
}

/// The Motion scale (percent of the camera clip's own size) and centre position that make the
/// camera bubble `size` percent of the sequence width in `corner`.
fn camera_bubble_placement(seq_w: u32, seq_h: u32, cam_w: u32, cam_h: u32, size: f32, corner: &str) -> (f64, filmcraft_geom::Vec2) {
    let sw = f64::from(seq_w.max(2));
    let sh = f64::from(seq_h.max(2));
    let cw = f64::from(cam_w.max(2));
    let ch = f64::from(cam_h.max(2));
    let bw = (sw * f64::from(size.clamp(10.0, 50.0)) / 100.0).clamp(2.0, sw);
    let bh = (bw * ch / cw).min(sh);
    let margin = sw * 0.03;
    let (cx, cy) = match corner {
        "topLeft" => (margin + bw * 0.5, margin + bh * 0.5),
        "bottomRight" => (sw - margin - bw * 0.5, sh - margin - bh * 0.5),
        "bottomLeft" => (margin + bw * 0.5, sh - margin - bh * 0.5),
        _ => (sw - margin - bw * 0.5, margin + bh * 0.5),
    };
    (bw / cw * 100.0, filmcraft_geom::Vec2::new(cx, cy))
}

/// The capture settings and recorded pointer events that become the Screen clip's editable
/// Cursor Effects effect.
struct CursorSpec<'a> {
    settings: &'a Settings,
    events: &'a [CursorEvent],
    keys: &'a [KeyEvent],
}

/// Render a capture take's active sequence frame at a clip-local time, including its cursor,
/// privacy/spotlight and camera effects, as sRGB RGBA8 over black (for the Take tab preview).
pub fn preview_take_rgba8(s: &Session, clip: filmcraft_project::ClipId, local_time: Tick, max_width: u32, max_height: u32) -> Result<(u32, u32, Vec<u8>)> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let (_, item) = seq.find_item(clip).ok_or_else(|| bad("capture.preview", format!("clip {} is not in the active timeline", clip.0)))?;
    let t = (item.start + local_time).clamp(item.start, (item.end() - Tick(1)).max(item.start));
    let sw = seq.settings.width as f32;
    let sh = seq.settings.height as f32;
    let scale = (max_width as f32 / sw.max(1.0)).min(max_height as f32 / sh.max(1.0)).clamp(0.02, 1.0);
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let opts = filmcraft_render::RenderOptions { scale, captions: true, ..Default::default() };
    let (w, h, rgba) = filmcraft_render::render_sequence_rgba8(&s.project, seq_id, t, opts, &provider);
    Ok((w as u32, h as u32, rgba))
}

/// An existing timeline and the video track that a capture appends to.
#[derive(Clone, Copy, Debug)]
struct TargetTimeline {
    sequence: filmcraft_project::ItemId,
    video_track: TrackId,
}

/// Resolves the existing timeline and video track named by the capture settings, or `None` when a
/// new sequence should be created. Fails with a clear error when the chosen timeline or track is
/// no longer in the project.
fn resolve_capture_target(s: &Session, settings: &Settings, cmd: &'static str) -> Result<Option<TargetTimeline>> {
    let Some(seq_id) = settings.target_sequence else {
        return Ok(None);
    };
    let item_id = filmcraft_project::ItemId(seq_id);
    let Some(seq) = s.project.sequence(item_id) else {
        return Err(bad(cmd, format!("the target timeline {seq_id} is not in this project")));
    };
    let video_track = match settings.target_track {
        Some(track_id) => {
            if seq.video_tracks.iter().any(|t| t.id.0 == track_id) {
                TrackId(track_id)
            } else {
                return Err(bad(cmd, format!("track {track_id} is not a video track of the target timeline")));
            }
        }
        None => seq.video_tracks.first().map(|t| t.id).ok_or_else(|| bad(cmd, "the target timeline has no video track"))?,
    };
    Ok(Some(TargetTimeline { sequence: item_id, video_track }))
}

/// Where a capture's clips are placed inside a sequence.
struct ClipLayout {
    video_track: usize,
    camera_track: Option<usize>,
    rate: FrameRate,
    settings: SequenceSettings,
    start: Tick,
}

/// Builds and appends a capture's clips to the chosen video, camera and audio tracks of `seq_id`
/// starting at `layout.start`. Returns the first Screen clip's id.
fn place_capture_clips(
    pr: &mut filmcraft_project::Project,
    seq_id: filmcraft_project::ItemId,
    imported: &[(filmcraft_project::ItemId, Option<filmcraft_project::ItemId>, Tick, Tick, bool)],
    layout: ClipLayout,
    spec: &ExportSpec<'_>,
) -> Result<filmcraft_project::ClipId> {
    let ClipLayout { video_track, camera_track, rate, settings, start } = layout;
    let audio_kinds = spec.audio_kinds;
    let camera_size = spec.camera_size;
    let camera_corner = spec.camera_corner;
    let cursor_spec = spec.cursor.as_ref();
    let mut cursor = start;
    let mut first_clip = None;
    for (item, cam, dur, seg_start, is_last_seg) in imported {
        let clip_dur = rate.snap_nearest(*dur).max(rate.frame_duration());
        let link = (!audio_kinds.is_empty()).then(|| pr.alloc_id());
        let mut v = pr
            .make_track_item(*item, TrackKind::Video, cursor, TimeRange::new(Tick::ZERO, *dur), rate)
            .ok_or_else(|| EngineError::Other("the recording is not importable".into()))?;
        v.duration = clip_dur;
        v.link = link;
        if let Some(cursor_spec) = cursor_spec {
            let seg_end = seg_start.0 + dur.0;
            let events: Vec<CursorEvent> = cursor_spec
                .events
                .iter()
                .filter(|e| e.time >= seg_start.0 && (e.time < seg_end || (*is_last_seg && e.time <= seg_end)))
                .map(|e| CursorEvent { time: e.time - seg_start.0, ..e.clone() })
                .collect();
            let keys: Vec<KeyEvent> = cursor_spec
                .keys
                .iter()
                .filter(|e| e.time >= seg_start.0 && (e.time < seg_end || (*is_last_seg && e.time <= seg_end)))
                .map(|e| KeyEvent { time: e.time - seg_start.0, text: e.text.clone() })
                .collect();
            if (!events.is_empty() || !keys.is_empty())
                && let Some(effect) = cursor_effect(cursor_spec.settings, &events, &keys)
            {
                v.effects.push(effect);
            }
        }
        let v_id = v.id;
        if first_clip.is_none() {
            first_clip = Some(v_id);
        }
        let cam_track_item = if let Some(cam_id) = cam {
            let mut c = pr
                .make_track_item(*cam_id, TrackKind::Video, cursor, TimeRange::new(Tick::ZERO, *dur), rate)
                .ok_or_else(|| EngineError::Other("the camera recording is not importable".into()))?;
            c.duration = clip_dur;
            let (cam_w, cam_h) =
                pr.resolve_media(*cam_id).and_then(|(_, m, _)| m.info.video.as_ref().map(|v| (v.width, v.height))).unwrap_or((settings.width, settings.height));
            let (scale, pos) = camera_bubble_placement(settings.width, settings.height, cam_w, cam_h, camera_size, camera_corner);
            if let Some(motion) = c.effects.iter_mut().find(|e| e.effect == "motion") {
                if let Some(p) = motion.param_mut("scale") {
                    p.value = filmcraft_project::ParamValue::Float(scale);
                }
                if let Some(p) = motion.param_mut("position") {
                    p.value = filmcraft_project::ParamValue::Vec2(pos);
                }
            }
            let capture_settings = spec.capture;
            if matches!(capture_settings.camera_matte.as_str(), "blur" | "remove")
                && let Some(mut fx) = filmcraft_project::find_effect("camera_background").map(|d| d.instance())
            {
                fx.effect = "camera_background".into();
                if let Some(p) = fx.param_mut("mode") {
                    p.value = filmcraft_project::ParamValue::Choice(if capture_settings.camera_matte == "remove" { 1 } else { 0 });
                }
                if let Some(p) = fx.param_mut("background_color") {
                    p.value = filmcraft_project::ParamValue::Color(capture_settings.camera_matte_background);
                }
                if let Some(p) = fx.param_mut("blur_strength") {
                    p.value = filmcraft_project::ParamValue::Float(f64::from(capture_settings.camera_matte_blur));
                }
                if let Some(p) = fx.param_mut("edge_feather") {
                    p.value = filmcraft_project::ParamValue::Float(f64::from(capture_settings.camera_matte_feather) * 100.0);
                }
                c.effects.push(fx);
            }
            Some(c)
        } else {
            None
        };
        let mut audio_items = Vec::new();
        for i in 0..audio_kinds.len() {
            let mut a = pr
                .make_track_item(*item, TrackKind::Audio, cursor, TimeRange::new(Tick::ZERO, *dur), rate)
                .ok_or_else(|| EngineError::Other("the recording's audio is not importable".into()))?;
            a.duration = clip_dur;
            a.link = link;
            a.audio_stream = i;
            audio_items.push(a);
        }
        let Some(seq) = pr.sequence_mut(seq_id) else {
            return Err(EngineError::NoSequence);
        };
        let Some(track) = seq.video_tracks.get_mut(video_track) else {
            return Err(EngineError::Other("the target video track is not in the timeline".into()));
        };
        track.items.push(v);
        if let Some(c) = cam_track_item {
            let idx = camera_track.ok_or_else(|| EngineError::Other("the camera track is missing from the timeline".into()))?;
            let track = seq.video_tracks.get_mut(idx).ok_or_else(|| EngineError::Other("the camera track is missing from the timeline".into()))?;
            track.items.push(c);
        }
        for (i, a) in audio_items.into_iter().enumerate() {
            let track = seq.audio_tracks.get_mut(i).ok_or_else(|| EngineError::Other("the target timeline has no audio track for this source".into()))?;
            track.items.push(a);
        }
        cursor += clip_dur;
    }
    let Some(seq) = pr.sequence_mut(seq_id) else {
        return Err(EngineError::NoSequence);
    };
    seq.check().map_err(EngineError::Other)?;
    Ok(first_clip.unwrap_or_default())
}

fn append_capture_markers(pr: &mut filmcraft_project::Project, seq_id: filmcraft_project::ItemId, start: Tick, markers: &[CaptureMarker]) {
    if markers.is_empty() {
        return;
    }
    let mut new_markers = Vec::with_capacity(markers.len());
    for (i, marker) in markers.iter().enumerate() {
        let name = marker.label.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| format!("Mark {}", i + 1));
        let id = MarkerId(pr.alloc_id());
        new_markers.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id,
            start: (start + marker.time).max(Tick::ZERO),
            duration: Tick::ZERO,
            name,
            comment: String::new(),
            kind: MarkerKind::Comment,
            color: Label::Green,
            script: None,
        });
    }
    if let Some(seq) = pr.sequence_mut(seq_id) {
        seq.markers.extend(new_markers);
        seq.markers.sort_by_key(|m| m.start);
    }
}

/// Imports every finished segment (and its camera movie) and either creates a new capture
/// sequence, appends the clips to `target` (an existing timeline), or only imports the media when
/// both `name` and `target` are absent; all in one undo step.
struct ExportSpec<'a> {
    sequence: &'a SequenceSettings,
    audio_kinds: &'a [String],
    rate: FrameRate,
    name: Option<&'a str>,
    target: Option<TargetTimeline>,
    camera_size: f32,
    camera_corner: &'a str,
    cursor: Option<CursorSpec<'a>>,
    markers: &'a [CaptureMarker],
    /// Capture settings (camera matte mode and look) applied to the imported camera clip.
    capture: &'a Settings,
}

fn import_capture_segments(s: &mut Session, label: &str, segments: &[SegmentDone], spec: &ExportSpec<'_>) -> Result<PlacedCapture> {
    let settings = spec.sequence;
    let audio_kinds = spec.audio_kinds;
    let rate = spec.rate;
    let name = spec.name;
    struct Placed {
        items: Vec<(filmcraft_project::ItemId, Option<filmcraft_project::ItemId>)>,
        sequence: Option<filmcraft_project::ItemId>,
        first_clip: Option<filmcraft_project::ClipId>,
        start: Tick,
    }
    let mut placed = Placed { items: Vec::new(), sequence: None, first_clip: None, start: Tick::ZERO };
    s.one_undo_step_or_none(label, |s| -> Result<()> {
        let mut imported: Vec<(filmcraft_project::ItemId, Option<filmcraft_project::ItemId>, Tick, Tick, bool)> = Vec::new();
        let mut seg_start = Tick::ZERO;
        for (seg_index, seg) in segments.iter().enumerate() {
            let dur = if seg.duration > Tick::ZERO { seg.duration } else { Tick::from_units(seg.frames as i64, rate.num.max(1)) };
            let start = seg_start;
            seg_start += dur;
            if !std::path::Path::new(&seg.path).exists() {
                continue;
            }
            let Ok(item) = crate::commands::import_streamed(s, &seg.path, None) else {
                continue;
            };
            let cam = seg.camera_path.as_deref().filter(|p| std::path::Path::new(p).exists()).and_then(|p| crate::commands::import_streamed(s, p, None).ok());
            imported.push((item, cam, dur, start, seg_index + 1 == segments.len()));
        }
        if imported.is_empty() {
            return Err(EngineError::Other("no complete capture segment could be imported".into()));
        }
        placed.items = imported.iter().map(|(i, c, ..)| (*i, *c)).collect();
        let has_camera = imported.iter().any(|(_, c, ..)| c.is_some());
        if let Some(target) = spec.target {
            let (first_clip, start) = s.edit(label, |pr, _| -> Result<_> {
                let Some((seq_settings, target_rate, start, v_idx)) = pr.sequence(target.sequence).map(|seq| {
                    let settings = seq.settings.clone();
                    let target_rate = settings.frame_rate;
                    let start = seq.video_tracks.iter().chain(&seq.audio_tracks).map(Track::end).max().unwrap_or(Tick::ZERO);
                    let v_idx = seq.video_tracks.iter().position(|t| t.id == target.video_track);
                    (settings, target_rate, start, v_idx)
                }) else {
                    return Err(EngineError::Other("the target timeline is no longer in the project".into()));
                };
                let Some(v_idx) = v_idx else {
                    return Err(EngineError::Other("the target video track is no longer in the timeline".into()));
                };
                // Camera clips go on the track above the chosen video track; add one when the
                // chosen track is the top one.
                let camera_track = if has_camera {
                    let needs_track = pr.sequence(target.sequence).is_none_or(|seq| v_idx + 1 >= seq.video_tracks.len());
                    if needs_track {
                        let id = TrackId(pr.alloc_id());
                        let Some(seq) = pr.sequence_mut(target.sequence) else {
                            return Err(EngineError::NoSequence);
                        };
                        seq.video_tracks.push(Track::new(id, TrackKind::Video, "Camera".into()));
                    }
                    Some(v_idx + 1)
                } else {
                    None
                };
                // Every captured audio source needs its own track; reuse the existing ones first.
                while let Some(seq) = pr.sequence(target.sequence).filter(|seq| seq.audio_tracks.len() < audio_kinds.len()) {
                    let i = seq.audio_tracks.len();
                    let kind = audio_kinds.get(i).map(String::as_str).unwrap_or("");
                    let name = if kind == "system" {
                        "System Audio".to_string()
                    } else if i == 0 {
                        "Capture Audio".to_string()
                    } else {
                        format!("Audio {}", i + 1)
                    };
                    let id = TrackId(pr.alloc_id());
                    let Some(seq) = pr.sequence_mut(target.sequence) else {
                        return Err(EngineError::NoSequence);
                    };
                    seq.audio_tracks.push(Track::new(id, TrackKind::Audio, name));
                }
                let clip = place_capture_clips(
                    pr,
                    target.sequence,
                    &imported,
                    ClipLayout { video_track: v_idx, camera_track, rate: target_rate, settings: seq_settings, start },
                    spec,
                )?;
                append_capture_markers(pr, target.sequence, start, spec.markers);
                Ok((clip, start))
            })?;
            placed.sequence = Some(target.sequence);
            placed.first_clip = Some(first_clip);
            placed.start = start;
        } else if let Some(name) = name {
            let vcount = 1 + usize::from(has_camera);
            let (seq_id, first_clip) = s.edit(label, |pr, _| -> Result<_> {
                let seq_id = pr.new_sequence(name, settings.clone(), vcount, audio_kinds.len(), None);
                if let Some(seq) = pr.sequence_mut(seq_id) {
                    seq.video_tracks[0].name = "Screen".into();
                    if let Some(t) = seq.video_tracks.get_mut(1) {
                        t.name = "Camera".into();
                    }
                    for (i, kind) in audio_kinds.iter().enumerate() {
                        if let Some(t) = seq.audio_tracks.get_mut(i) {
                            t.name = if kind == "system" {
                                "System Audio".into()
                            } else if i == 0 {
                                "Capture Audio".into()
                            } else {
                                format!("Audio {}", i + 1)
                            };
                        }
                    }
                }
                let clip = place_capture_clips(
                    pr,
                    seq_id,
                    &imported,
                    ClipLayout { video_track: 0, camera_track: has_camera.then_some(1), rate, settings: settings.clone(), start: Tick::ZERO },
                    spec,
                )?;
                append_capture_markers(pr, seq_id, Tick::ZERO, spec.markers);
                Ok((seq_id, clip))
            })?;
            placed.sequence = Some(seq_id);
            placed.first_clip = Some(first_clip);
        }
        Ok(())
    })?;
    Ok(PlacedCapture { items: placed.items, sequence: placed.sequence, first_clip: placed.first_clip, start: placed.start })
}

struct PlacedCapture {
    items: Vec<(filmcraft_project::ItemId, Option<filmcraft_project::ItemId>)>,
    sequence: Option<filmcraft_project::ItemId>,
    first_clip: Option<filmcraft_project::ClipId>,
    start: Tick,
}

/// Apply the settings a `capture.settings` or `capture.start` payload names onto `base`.
fn apply_settings(base: &Settings, p: &Value) -> Result<Settings> {
    let mut out = base.clone();
    apply_source_settings(&mut out, p)?;
    apply_audio_settings(&mut out, p)?;
    apply_effect_settings(&mut out, p)?;
    apply_assist_settings(&mut out, p)?;
    Ok(out)
}

fn bool_field(p: &Value, key: &str, what: &str, target: &mut bool) -> Result<()> {
    if let Some(v) = p.get(key) {
        *target = v.as_bool().ok_or_else(|| bad("capture", format!("`{key}` must be a {what}")))?;
    }
    Ok(())
}

fn number_field(p: &Value, key: &str, target: &mut f32) -> Result<()> {
    if let Some(v) = p.get(key) {
        *target = v.as_f64().filter(|n| n.is_finite()).map(|n| n as f32).ok_or_else(|| bad("capture", format!("`{key}` must be a number")))?;
    }
    Ok(())
}

fn optional_id_field(p: &Value, key: &str, target: &mut Option<u64>) -> Result<()> {
    match p.get(key) {
        None => {}
        Some(Value::Null) => *target = None,
        Some(v) => match v.as_u64() {
            Some(0) => *target = None,
            Some(id) => *target = Some(id),
            None => return Err(bad("capture", format!("`{key}` must be a sequence or track id, or null"))),
        },
    }
    Ok(())
}

fn apply_source_settings(out: &mut Settings, p: &Value) -> Result<()> {
    if let Some(v) = p.get("source") {
        match v.as_str() {
            Some(s) => out.source = s.to_string(),
            None if v.is_null() => out.source.clear(),
            None => return Err(bad("capture", "`source` must be a string or null")),
        }
    }
    if p.get("width").is_some() {
        out.width = u64_p(p, "width").and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("capture", "`width` must be a positive integer"))?;
    }
    if p.get("height").is_some() {
        out.height = u64_p(p, "height").and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("capture", "`height` must be a positive integer"))?;
    }
    if p.get("fps").is_some() {
        out.fps = u64_p(p, "fps").and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("capture", "`fps` must be a positive integer"))?;
    }
    if p.get("quality").is_some() {
        out.quality = u64_p(p, "quality").and_then(|n| u8::try_from(n).ok()).ok_or_else(|| bad("capture", "`quality` must be an integer 1 to 100"))?;
    }
    bool_field(p, "autoSequence", "boolean", &mut out.auto_sequence)?;
    optional_id_field(p, "targetSequence", &mut out.target_sequence)?;
    optional_id_field(p, "targetTrack", &mut out.target_track)?;
    if let Some(v) = p.get("region") {
        out.region = match v {
            Value::Null => None,
            Value::Object(o) => {
                let num = |k: &str| -> Result<f32> {
                    o.get(k)
                        .and_then(Value::as_f64)
                        .filter(|n| n.is_finite())
                        .map(|n| n as f32)
                        .ok_or_else(|| bad("capture", format!("`region.{k}` must be a number")))
                };
                Some(Region { x: num("x")?, y: num("y")?, width: num("width")?, height: num("height")? }.checked())
            }
            _ => return Err(bad("capture", "`region` must be an object with x, y, width and height, or null")),
        };
    }
    if let Some(v) = p.get("segmentSeconds") {
        out.segment_seconds = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad("capture", "`segmentSeconds` must be a number (0 = one file)"))?;
    }
    Ok(())
}

fn apply_audio_settings(out: &mut Settings, p: &Value) -> Result<()> {
    if let Some(v) = p.get("microphone") {
        match v.as_str() {
            Some(s) => out.microphone = s.to_string(),
            None if v.is_null() => out.microphone.clear(),
            None => return Err(bad("capture", "`microphone` must be a string or null")),
        }
    }
    bool_field(p, "systemAudio", "boolean", &mut out.system_audio)?;
    number_field(p, "micGain", &mut out.mic_gain)?;
    number_field(p, "systemGain", &mut out.system_gain)?;
    if p.get("countdownSeconds").is_some() {
        out.countdown_seconds = u64_p(p, "countdownSeconds")
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| bad("capture", "`countdownSeconds` must be a non-negative integer"))?;
    }
    bool_field(p, "countdownSound", "boolean", &mut out.countdown_sound)?;
    Ok(())
}

fn apply_effect_settings(out: &mut Settings, p: &Value) -> Result<()> {
    bool_field(p, "cursorVisible", "boolean", &mut out.cursor_visible)?;
    number_field(p, "cursorScale", &mut out.cursor_scale)?;
    bool_field(p, "clickHighlight", "boolean", &mut out.click_highlight)?;
    if let Some(v) = p.get("zoomMode") {
        out.zoom_mode = match v.as_str() {
            Some("off") => "off".into(),
            Some("click") => "click".into(),
            Some("follow") => "follow".into(),
            Some("action") => "action".into(),
            _ => return Err(bad("capture", "`zoomMode` must be `off`, `click`, `follow` or `action`")),
        };
    }
    number_field(p, "zoomFactor", &mut out.zoom_factor)?;
    number_field(p, "zoomDuration", &mut out.zoom_duration_seconds)?;
    bool_field(p, "zoomActionKeys", "boolean", &mut out.zoom_action_keys)?;
    number_field(p, "cursorSmoothing", &mut out.cursor_smoothing)?;
    number_field(p, "cursorIdleHide", &mut out.cursor_idle_hide)?;
    bool_field(p, "keystrokeCallouts", "boolean", &mut out.keystroke_callouts)?;
    if p.get("keystrokeStyle").is_some() {
        out.keystroke_style = u64_p(p, "keystrokeStyle")
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n <= 2)
            .ok_or_else(|| bad("capture", "`keystrokeStyle` must be 0 (box), 1 (pill) or 2 (text)"))?;
    }
    if p.get("keystrokePosition").is_some() {
        out.keystroke_position = u64_p(p, "keystrokePosition")
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n <= 4)
            .ok_or_else(|| bad("capture", "`keystrokePosition` must be 0..4"))?;
    }
    number_field(p, "keystrokeSize", &mut out.keystroke_size)?;
    number_field(p, "keystrokeOpacity", &mut out.keystroke_opacity)?;
    bool_field(p, "keystrokeShortcutsOnly", "boolean", &mut out.keystroke_shortcuts_only)?;
    bool_field(p, "camera", "boolean", &mut out.camera)?;
    if let Some(v) = p.get("cameraDevice") {
        match v.as_str() {
            Some(s) => out.camera_device = s.to_string(),
            None if v.is_null() => out.camera_device.clear(),
            None => return Err(bad("capture", "`cameraDevice` must be a string or null")),
        }
    }
    if p.get("cameraWidth").is_some() {
        out.camera_width =
            u64_p(p, "cameraWidth").and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("capture", "`cameraWidth` must be a positive integer"))?;
    }
    if p.get("cameraHeight").is_some() {
        out.camera_height =
            u64_p(p, "cameraHeight").and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("capture", "`cameraHeight` must be a positive integer"))?;
    }
    if p.get("cameraQuality").is_some() {
        out.camera_quality =
            u64_p(p, "cameraQuality").and_then(|n| u8::try_from(n).ok()).ok_or_else(|| bad("capture", "`cameraQuality` must be an integer 1 to 100"))?;
    }
    number_field(p, "cameraSize", &mut out.camera_size)?;
    if let Some(v) = p.get("cameraCorner") {
        let c = v.as_str().ok_or_else(|| bad("capture", "`cameraCorner` must be a string"))?;
        if !matches!(c, "topRight" | "topLeft" | "bottomRight" | "bottomLeft") {
            return Err(bad("capture", "`cameraCorner` must be topRight, topLeft, bottomRight or bottomLeft"));
        }
        out.camera_corner = c.to_string();
    }
    if let Some(v) = p.get("cameraMatte") {
        let m = v.as_str().ok_or_else(|| bad("capture", "`cameraMatte` must be `off`, `blur` or `remove`"))?;
        if !matches!(m, "off" | "blur" | "remove") {
            return Err(bad("capture", "`cameraMatte` must be `off`, `blur` or `remove`"));
        }
        out.camera_matte = m.to_string();
    }
    if let Some(v) = p.get("cameraMatteBackground") {
        let arr = v.as_array().filter(|a| a.len() == 4).ok_or_else(|| bad("capture", "`cameraMatteBackground` must be [r,g,b,a]"))?;
        let mut c = [0.0f32; 4];
        for (i, x) in arr.iter().enumerate() {
            c[i] = x
                .as_f64()
                .filter(|n| n.is_finite())
                .map(|n| n.clamp(0.0, 1.0) as f32)
                .ok_or_else(|| bad("capture", "`cameraMatteBackground` components must be finite numbers"))?;
        }
        out.camera_matte_background = c;
    }
    number_field(p, "cameraMatteBlur", &mut out.camera_matte_blur)?;
    number_field(p, "cameraMatteFeather", &mut out.camera_matte_feather)?;
    if let Some(v) = p.get("codec") {
        out.codec = match v.as_str() {
            Some(c @ ("auto" | "mjpeg" | "h264" | "hevc")) => c.to_string(),
            _ => return Err(bad("capture", "`codec` must be auto, mjpeg, h264 or hevc")),
        };
    }
    bool_field(p, "hardwareEncoding", "boolean", &mut out.hardware_encoding)?;
    bool_field(p, "gpuCompositing", "boolean", &mut out.gpu_compositing)?;
    if p.get("bitrateKbps").is_some() {
        out.bitrate_kbps =
            u64_p(p, "bitrateKbps").and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("capture", "`bitrateKbps` must be a positive integer"))?;
    }
    Ok(())
}

fn apply_assist_settings(out: &mut Settings, p: &Value) -> Result<()> {
    bool_field(p, "assistCutSilences", "boolean", &mut out.assist_cut_silences)?;
    bool_field(p, "assistCutPauses", "boolean", &mut out.assist_cut_pauses)?;
    if let Some(v) = p.get("assistPauseSeconds") {
        out.assist_pause_seconds = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad("capture", "`assistPauseSeconds` must be a number"))?;
    }
    if let Some(v) = p.get("assistSilenceSeconds") {
        out.assist_silence_seconds = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad("capture", "`assistSilenceSeconds` must be a number"))?;
    }
    bool_field(p, "assistCaptions", "boolean", &mut out.assist_captions)?;
    if let Some(v) = p.get("assistCaptionStyle") {
        let name = v.as_str().ok_or_else(|| bad("capture", "`assistCaptionStyle` must be a string"))?;
        if filmcraft_project::CaptionAnimation::from_name(name).is_none() {
            return Err(bad("capture", "`assistCaptionStyle` is not a known caption animation"));
        }
        out.assist_caption_style = name.to_string();
    }
    if let Some(v) = p.get("assistHighlightColor") {
        out.assist_highlight_color = v.as_str().ok_or_else(|| bad("capture", "`assistHighlightColor` must be a string"))?.to_string();
    }
    bool_field(p, "assistVertical", "boolean", &mut out.assist_vertical)?;
    if p.get("assistVerticalWidth").is_some() {
        out.assist_vertical_width = u64_p(p, "assistVerticalWidth")
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| bad("capture", "`assistVerticalWidth` must be a positive integer"))?;
    }
    if p.get("assistVerticalHeight").is_some() {
        out.assist_vertical_height = u64_p(p, "assistVerticalHeight")
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| bad("capture", "`assistVerticalHeight` must be a positive integer"))?;
    }
    bool_field(p, "assistChapters", "boolean", &mut out.assist_chapters)?;
    bool_field(p, "assistDenoise", "boolean", &mut out.assist_denoise)?;
    if let Some(v) = p.get("assistDenoiseAmount") {
        out.assist_denoise_amount = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad("capture", "`assistDenoiseAmount` must be a number"))?;
    }
    if let Some(v) = p.get("assistDenoiseOn") {
        let on = v.as_str().ok_or_else(|| bad("capture", "`assistDenoiseOn` must be `microphone`, `system` or `both`"))?;
        if !matches!(on, "microphone" | "system" | "both") {
            return Err(bad("capture", "`assistDenoiseOn` must be `microphone`, `system` or `both`"));
        }
        out.assist_denoise_on = on.to_string();
    }
    bool_field(p, "assistNormalize", "boolean", &mut out.assist_normalize)?;
    Ok(())
}
/// Saves the capture settings into the preferences beside the shortcuts.
fn remember_capture_settings(s: &mut Session, next: &Settings) -> Result<()> {
    if s.prefs.capture.settings == *next {
        return Ok(());
    }
    let mut all = s.prefs.clone();
    all.capture.settings = next.clone();
    s.set_prefs(all).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))
}

/// Saves the capture scenes and active scene into the preferences beside the settings.
fn remember_capture_scenes(s: &mut Session) -> Result<()> {
    if s.prefs.capture.scenes == s.capture.scenes && s.prefs.capture.active_scene == s.capture.active_scene {
        return Ok(());
    }
    let mut all = s.prefs.clone();
    all.capture.scenes = s.capture.scenes.clone();
    all.capture.active_scene = s.capture.active_scene;
    s.set_prefs(all).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))
}

fn scenes_json(s: &Session) -> Value {
    json!({
        "scenes": s.capture.scenes(),
        "activeScene": s.capture.active_scene_id(),
        "usingDefaultScene": s.capture.scenes.is_empty(),
    })
}

/// `capture.scenes`: read the scenes and active scene, or replace them. An empty `scenes` list
/// returns to the implicit default scene derived from the capture settings.
fn scenes_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    if p.get("scenes").is_none() && p.get("activeScene").is_none() {
        return Ok(scenes_json(s));
    }
    if p.get("scenes").is_some() && s.capture.recording() {
        return Err(bad("capture.scenes", "capture scenes cannot change while a capture is recording (the active scene can switch)"));
    }
    let mut next_scenes = s.capture.scenes.clone();
    if let Some(value) = p.get("scenes") {
        let raw: Vec<CaptureScene> = if value.is_null() {
            Vec::new()
        } else {
            serde_json::from_value(value.clone()).map_err(|e| bad("capture.scenes", format!("invalid `scenes`: {e}")))?
        };
        let mut seen = std::collections::HashSet::new();
        let mut checked = Vec::with_capacity(raw.len());
        for scene in raw {
            let scene = scene.checked().map_err(|e| bad("capture.scenes", e))?;
            if !seen.insert(scene.id) {
                return Err(bad("capture.scenes", format!("duplicate scene id {}", scene.id)));
            }
            checked.push(scene);
        }
        next_scenes = checked;
    }
    let mut next_active = s.capture.active_scene;
    if let Some(value) = p.get("activeScene") {
        match value {
            Value::Null => next_active = None,
            Value::Number(n) => {
                let id = n.as_u64().filter(|id| *id > 0).ok_or_else(|| bad("capture.scenes", "`activeScene` must be a positive scene id or null"))?;
                next_active = Some(id);
            }
            _ => return Err(bad("capture.scenes", "`activeScene` must be a positive scene id or null")),
        }
    }
    let resolved = if next_scenes.is_empty() { vec![s.capture.default_scene()] } else { next_scenes.clone() };
    if let Some(id) = next_active
        && !resolved.iter().any(|scene| scene.id == id)
    {
        return Err(bad("capture.scenes", format!("no scene {id}")));
    }
    s.capture.scenes = next_scenes;
    s.capture.active_scene = next_active;
    push_scene_to_recorder(s);
    remember_capture_scenes(s)?;
    Ok(scenes_json(s))
}

/// Hands the resolved active scene to a running recorder (live scene switching).
fn push_scene_to_recorder(s: &Session) {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(active) = s.capture.active.as_ref() {
        *active.scene.lock().unwrap_or_else(PoisonError::into_inner) = s.capture.active_scene();
        *active.scenes.lock().unwrap_or_else(PoisonError::into_inner) = s.capture.scenes();
    }
    #[cfg(target_arch = "wasm32")]
    let _ = s;
}

/// `capture.scene.activate`: switch the active scene by id or by a relative `delta` (wrapping),
/// including while a capture is running.
fn scene_activate_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let scenes = s.capture.scenes();
    let current = s.capture.active_scene_id();
    let target = if let Some(value) = p.get("scene") {
        value.as_u64().filter(|id| *id > 0).ok_or_else(|| bad("capture.scene.activate", "`scene` must be a positive scene id"))?
    } else if let Some(value) = p.get("delta") {
        let delta = value.as_i64().ok_or_else(|| bad("capture.scene.activate", "`delta` must be an integer"))?;
        let len = scenes.len().max(1) as i64;
        let idx = scenes.iter().position(|scene| scene.id == current).unwrap_or(0) as i64;
        let next = ((idx + delta).rem_euclid(len)) as usize;
        scenes.get(next).map(|scene| scene.id).ok_or_else(|| bad("capture.scene.activate", "no scene to activate"))?
    } else {
        return Err(bad("capture.scene.activate", "need `scene` or `delta`"));
    };
    if !scenes.iter().any(|scene| scene.id == target) {
        return Err(bad("capture.scene.activate", format!("no scene {target}")));
    }
    s.capture.active_scene = Some(target);
    push_scene_to_recorder(s);
    remember_capture_scenes(s)?;
    Ok(scenes_json(s))
}

fn settings_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let next = apply_settings(&s.capture.settings, p)?.checked();
    if s.capture.recording() && next != s.capture.settings {
        return Err(bad("capture.settings", "capture settings cannot change while a capture is recording"));
    }
    remember_capture_settings(s, &next)?;
    s.capture.settings = next;
    Ok(s.capture.status_value())
}

fn sources_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(json!({
        "sources": s.capture.sources(),
        "audioSources": s.capture.audio_sources(),
        "cameraSources": s.capture.camera_sources(),
        "settings": s.capture.settings,
        "recording": s.capture.recording(),
    }))
}

fn shortcuts_json(prefs: &crate::capture::CapturePrefs) -> Value {
    json!({"shortcuts": prefs.shortcuts})
}

fn shortcuts_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let mut prefs = s.prefs.capture.clone();
    let mut next = prefs.shortcuts.clone();
    for (key, field) in [
        ("start", &mut next.start),
        ("pauseResume", &mut next.pause_resume),
        ("stop", &mut next.stop),
        ("discard", &mut next.discard),
        ("nextScene", &mut next.next_scene),
        ("previousScene", &mut next.previous_scene),
        ("marker", &mut next.marker),
    ] {
        if let Some(v) = p.get(key) {
            match v.as_str() {
                Some(text) => {
                    let text = text.trim();
                    if !text.is_empty() {
                        craft::keymap::Chord::parse(text).map_err(|e| bad("capture.shortcuts", format!("`{key}`: {e}")))?;
                    }
                    *field = text.to_string();
                }
                None if v.is_null() => field.clear(),
                None => return Err(bad("capture.shortcuts", format!("`{key}` must be a string or null"))),
            }
        }
    }
    // reject two actions bound to the same chord
    let entries = [
        ("start", &next.start),
        ("pauseResume", &next.pause_resume),
        ("stop", &next.stop),
        ("discard", &next.discard),
        ("nextScene", &next.next_scene),
        ("previousScene", &next.previous_scene),
        ("marker", &next.marker),
    ];
    for (i, (a, x)) in entries.iter().enumerate() {
        if x.is_empty() {
            continue;
        }
        for (b, y) in entries.iter().skip(i + 1) {
            if !y.is_empty() && x.eq_ignore_ascii_case(y) {
                return Err(bad("capture.shortcuts", format!("{a} and {b} both use `{x}`")));
            }
        }
    }
    prefs.shortcuts = next;
    if prefs != s.prefs.capture {
        let mut all = s.prefs.clone();
        all.capture = prefs;
        s.set_prefs(all).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
    }
    Ok(shortcuts_json(&s.prefs.capture))
}

fn shortcuts_get(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(shortcuts_json(&s.prefs.capture))
}

fn panel_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let mut panel = s.prefs.capture.panel.clone();
    let width = |key: &str, value: &mut f32| -> Result<()> {
        if let Some(v) = p.get(key) {
            let n = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad("capture.panel", format!("`{key}` must be a finite number")))?;
            *value = (n as f32).clamp(0.0, 4096.0);
        }
        Ok(())
    };
    width("leftWidth", &mut panel.left_width)?;
    width("inspectorWidth", &mut panel.inspector_width)?;
    if let Some(v) = p.get("leftCollapsed") {
        panel.left_collapsed = v.as_bool().ok_or_else(|| bad("capture.panel", "`leftCollapsed` must be a boolean"))?;
    }
    if let Some(v) = p.get("inspectorCollapsed") {
        panel.inspector_collapsed = v.as_bool().ok_or_else(|| bad("capture.panel", "`inspectorCollapsed` must be a boolean"))?;
    }
    if panel != s.prefs.capture.panel {
        let mut all = s.prefs.clone();
        all.capture.panel = panel;
        s.set_prefs(all).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
    }
    let panel = &s.prefs.capture.panel;
    Ok(json!({
        "leftWidth": panel.left_width,
        "inspectorWidth": panel.inspector_width,
        "leftCollapsed": panel.left_collapsed,
        "inspectorCollapsed": panel.inspector_collapsed,
    }))
}

fn status_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(s.capture.status_value())
}

fn marker_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, p);
        return Err(bad("capture.marker", "screen capture is not available in the browser"));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(active) = s.capture.active.as_ref() else {
            return Err(bad("capture.marker", "no screen capture is recording"));
        };
        {
            let progress = active.progress.lock().unwrap_or_else(PoisonError::into_inner);
            if progress.countdown > 0 {
                return Err(bad("capture.marker", "the capture is counting down"));
            }
        }
        if active.pause.load(Ordering::Relaxed) {
            return Err(bad("capture.marker", "the capture is paused"));
        }
        let label = match p.get("label") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(text)) => {
                let text = text.trim();
                if text.len() > 120 {
                    return Err(bad("capture.marker", "`label` is too long (120 bytes at most)"));
                }
                if text.chars().any(|c| c.is_control()) {
                    return Err(bad("capture.marker", "`label` contains control characters"));
                }
                text.to_string()
            }
            Some(_) => return Err(bad("capture.marker", "`label` must be a string or null")),
        };
        let mut queue = active.marker_requests.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.len() >= 500 {
            return Err(bad("capture.marker", "too many markers were queued; wait for the recorder to catch up"));
        }
        queue.push(label.clone());
        Ok(json!({"queued": true, "label": if label.is_empty() { None } else { Some(label) }, "pending": queue.len()}))
    }
}

fn can_start(s: &Session) -> std::result::Result<(), String> {
    if s.capture.recording() {
        return Err("a screen capture is already recording".into());
    }
    Ok(())
}

fn can_stop(s: &Session) -> std::result::Result<(), String> {
    if s.capture.recording() { Ok(()) } else { Err("no screen capture is recording".into()) }
}

fn is_paused(s: &Session) -> std::result::Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(a) = s.capture.active.as_ref()
        && a.progress.lock().unwrap_or_else(PoisonError::into_inner).countdown == 0
        && !a.pause.load(Ordering::Relaxed)
    {
        return Ok(());
    }
    let _ = s;
    Err("the screen capture is not running or is already paused".to_string())
}

fn is_running(s: &Session) -> std::result::Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(a) = s.capture.active.as_ref()
        && a.progress.lock().unwrap_or_else(PoisonError::into_inner).countdown == 0
        && a.pause.load(Ordering::Relaxed)
    {
        return Ok(());
    }
    let _ = s;
    Err("the screen capture is not paused".to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn recovery_dir(s: &Session, p: &Value) -> Result<String> {
    crate::voiceover::media_dir(s, p, "Screen Recordings")
}

/// Reads a `.take.json` manifest's raw segment list without checking the files.
#[cfg(not(target_arch = "wasm32"))]
fn parse_manifest(path: &str) -> std::result::Result<(Value, Vec<SegmentDone>, Vec<String>), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
    if meta.len() > 32 * 1024 * 1024 {
        return Err(format!("{path}: manifest is too large"));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{path}: {e}"))?;
    let mut segments: Vec<SegmentDone> =
        serde_json::from_value(doc.get("segments").cloned().unwrap_or_else(|| json!([]))).map_err(|e| format!("{path}: {e}"))?;
    segments.truncate(4096);
    let audio_kinds: Vec<String> = serde_json::from_value(doc.get("audioKinds").cloned().unwrap_or_else(|| json!([]))).unwrap_or_default();
    Ok((doc, segments, audio_kinds))
}

/// Reads one `.take.json` manifest and lists its segments that still exist on disk.
#[cfg(not(target_arch = "wasm32"))]
fn read_manifest(path: &str) -> std::result::Result<(Value, Vec<SegmentDone>, Vec<String>), String> {
    let (doc, segments, audio_kinds) = parse_manifest(path)?;
    let segments: Vec<SegmentDone> = segments.into_iter().filter(|s| std::path::Path::new(&s.path).exists()).collect();
    Ok((doc, segments, audio_kinds))
}

/// `capture.recovery.inspect`: read-only, bounded report of every segment and the partial journal
/// of an interrupted take, so the recovery UI can let the user pick what to keep.
#[cfg(not(target_arch = "wasm32"))]
fn recovery_inspect_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.recovery.inspect";
    let _ = s;
    let manifest = p.get("manifest").and_then(Value::as_str).ok_or_else(|| bad(CMD, "`manifest` is required"))?;
    let (doc, raw_segments, audio_kinds) = parse_manifest(manifest).map_err(|e| bad(CMD, e))?;
    let fps = doc.get("settings").and_then(|s| s.get("fps")).and_then(Value::as_u64).unwrap_or(30).clamp(1, 60);
    let mut listed = Vec::new();
    let mut recoverable_frames = 0u64;
    for (index, seg) in raw_segments.iter().enumerate() {
        let exists = std::path::Path::new(&seg.path).exists();
        let size = std::fs::metadata(&seg.path).map(|m| m.len()).unwrap_or(0);
        let (kind, reason) = if !exists {
            ("unreadable", Some("file is missing".to_string()))
        } else if size == 0 {
            ("unreadable", Some("file is empty".to_string()))
        } else {
            recoverable_frames += seg.frames;
            ("complete", None)
        };
        listed.push(json!({
            "index": index,
            "path": seg.path,
            "kind": kind,
            "reason": reason,
            "recoverable": kind == "complete",
            "frames": seg.frames,
            "duration": seg.duration.0,
            "seconds": seg.duration.seconds(),
            "width": seg.width,
            "height": seg.height,
            "audio": seg.audio,
            "camera": seg.camera_path.is_some() || seg.camera,
            "cameraPath": seg.camera_path,
            "size": size,
        }));
    }
    let partial = manifest_partial(&doc);
    let partial_entry = partial.as_ref().map(|partial| {
        let exists = std::path::Path::new(&partial.path).exists();
        let summary = partial
            .log
            .as_deref()
            .filter(|l| std::path::Path::new(l).exists() && exists)
            .and_then(recorder::partial_summary);
        if let Some((frames, duration)) = summary {
            recoverable_frames += frames;
            json!({
                "index": listed.len(),
                "path": partial.path,
                "kind": "partial",
                "reason": null,
                "recoverable": true,
                "frames": frames,
                "duration": duration.0,
                "seconds": duration.seconds(),
                "width": doc.get("settings").and_then(|s| s.get("width")).and_then(Value::as_u64).unwrap_or(0),
                "height": doc.get("settings").and_then(|s| s.get("height")).and_then(Value::as_u64).unwrap_or(0),
                "audio": !audio_kinds.is_empty(),
                "camera": partial.camera_path.is_some(),
                "cameraPath": partial.camera_path,
                "hasJournal": partial.log.as_deref().is_some_and(|l| std::path::Path::new(l).exists()),
            })
        } else {
            json!({
                "index": listed.len(),
                "path": partial.path,
                "kind": "unreadable",
                "reason": if !exists { "unfinished movie file is missing" } else if partial.log.as_deref().is_none_or(|l| !std::path::Path::new(l).exists()) { "journal is missing" } else { "journal has no complete frame" },
                "recoverable": false,
                "frames": 0,
                "duration": 0,
                "seconds": 0.0,
                "width": 0,
                "height": 0,
                "audio": false,
                "camera": partial.camera_path.is_some(),
                "cameraPath": partial.camera_path,
            })
        }
    });
    let segments_total = listed.len();
    if let Some(entry) = partial_entry {
        listed.push(entry);
    }
    Ok(json!({
        "manifest": manifest,
        "base": doc.get("base"),
        "fps": fps,
        "segments": listed,
        "completeSegments": segments_total,
        "partial": partial.is_some(),
        "recoverableFrames": recoverable_frames,
        "recoverableSeconds": recoverable_frames as f64 / fps as f64,
        "audio": !audio_kinds.is_empty() || listed.iter().any(|s| s["audio"] == json!(true)),
        "camera": listed.iter().any(|s| s["camera"] == json!(true)),
    }))
}

#[cfg(not(target_arch = "wasm32"))]
fn manifest_partial(doc: &Value) -> Option<PartialSegment> {
    let value = doc.get("partial")?.clone();
    if value.is_null() {
        return None;
    }
    serde_json::from_value(value).ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn list_recoveries(dir: &str) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".take.json") {
            continue;
        }
        let manifest = path.to_string_lossy().into_owned();
        let Ok((doc, segments, audio_kinds)) = read_manifest(&manifest) else {
            continue;
        };
        let partial = manifest_partial(&doc);
        let partial_summary = partial.as_ref().and_then(|p| {
            let log = p.log.as_deref()?;
            (std::path::Path::new(log).exists() && std::path::Path::new(&p.path).exists()).then(|| recorder::partial_summary(log)).flatten()
        });
        if segments.is_empty() && partial_summary.is_none() {
            continue;
        }
        let frames: u64 = segments.iter().map(|s| s.frames).sum::<u64>() + partial_summary.map_or(0, |(f, _)| f);
        let duration: i64 = segments.iter().map(|s| s.duration.0).sum::<i64>() + partial_summary.map_or(0, |(_, d)| d.0);
        let width = segments.first().map_or_else(|| doc["settings"]["width"].as_u64().unwrap_or(0) as u32, |s| s.width);
        let height = segments.first().map_or_else(|| doc["settings"]["height"].as_u64().unwrap_or(0) as u32, |s| s.height);
        let fps = doc["settings"]["fps"].as_u64().unwrap_or(30);
        out.push(json!({
            "manifest": manifest,
            "path": doc["base"],
            "segments": segments.len(),
            "partial": partial_summary.is_some(),
            "partialFrames": partial_summary.map_or(0, |(f, _)| f),
            "frames": frames,
            "duration": duration,
            "seconds": duration as f64 / filmcraft_time::TICKS_PER_SECOND as f64,
            "width": width,
            "height": height,
            "fps": fps,
            "audio": !audio_kinds.is_empty(),
            "camera": segments.iter().any(|s| s.camera) || partial.as_ref().is_some_and(|p| p.camera_path.is_some()),
        }));
    }
    out.sort_by(|a, b| a["manifest"].as_str().cmp(&b["manifest"].as_str()));
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn recoveries_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let dir = recovery_dir(s, p)?;
    Ok(json!({"dir": dir, "recoveries": list_recoveries(&dir)}))
}

#[cfg(not(target_arch = "wasm32"))]
fn recover_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let manifest = p.get("manifest").and_then(Value::as_str).ok_or_else(|| bad("capture.recover", "`manifest` is required"))?;
    let discard = bool_p(p, "discard").unwrap_or(false);
    let (doc, raw_segments, audio_kinds) = parse_manifest(manifest).map_err(|e| bad("capture.recover", e))?;
    let selected_indices: Option<Vec<usize>> = match p.get("segments") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => {
            if a.len() > 4096 {
                return Err(bad("capture.recover", "`segments` selection is too large"));
            }
            let mut idx = Vec::new();
            for v in a {
                let n = v.as_u64().ok_or_else(|| bad("capture.recover", "`segments` must be a list of segment indices"))?;
                let n = usize::try_from(n).map_err(|_| bad("capture.recover", "segment index is out of range"))?;
                if n >= raw_segments.len() {
                    return Err(bad("capture.recover", format!("segment index {n} is out of range ({} segments)", raw_segments.len())));
                }
                if !idx.contains(&n) {
                    idx.push(n);
                }
            }
            Some(idx)
        }
        Some(_) => return Err(bad("capture.recover", "`segments` must be a list of segment indices")),
    };
    let take_partial = match p.get("partial") {
        None | Some(Value::Null) => true,
        Some(v) => v.as_bool().ok_or_else(|| bad("capture.recover", "`partial` must be true or false"))?,
    };
    let total_listed = raw_segments.len();
    let mut segments: Vec<SegmentDone> = raw_segments
        .iter()
        .enumerate()
        .filter(|(i, seg)| selected_indices.as_ref().is_none_or(|sel| sel.contains(i)) && std::path::Path::new(&seg.path).exists())
        .map(|(_, s)| s.clone())
        .collect();
    if segments.is_empty() && selected_indices.is_some() && !take_partial {
        return Err(bad("capture.recover", "the selected segments are missing or unreadable"));
    }
    // Map markers from the original take clock onto the kept segments (skipped segments collapse).
    let mut kept_spans: Vec<(i64, i64, i64)> = Vec::new();
    let mut orig_cursor = 0i64;
    let mut new_cursor = 0i64;
    for (i, seg) in raw_segments.iter().enumerate() {
        let dur = seg.duration.0.max(0);
        let kept = selected_indices.as_ref().is_none_or(|sel| sel.contains(&i)) && std::path::Path::new(&seg.path).exists();
        if kept {
            kept_spans.push((orig_cursor, orig_cursor + dur, new_cursor));
            new_cursor += dur;
        }
        orig_cursor += dur;
    }
    let remove_files = || {
        if let Ok((_, segs, _)) = read_manifest(manifest) {
            for s in segs {
                let _ = std::fs::remove_file(&s.path);
                if let Some(c) = &s.camera_path {
                    let _ = std::fs::remove_file(c);
                }
            }
        }
        if let Ok(bytes) = std::fs::read(manifest)
            && let Ok(doc) = serde_json::from_slice::<Value>(&bytes)
            && let Some(p) = manifest_partial(&doc)
        {
            let _ = std::fs::remove_file(&p.path);
            if let Some(c) = &p.camera_path {
                let _ = std::fs::remove_file(c);
            }
            if let Some(log) = &p.log {
                let _ = std::fs::remove_file(log);
            }
            if let Some(log) = &p.camera_log {
                let _ = std::fs::remove_file(log);
            }
        }
        let _ = std::fs::remove_file(manifest);
    };
    if discard {
        remove_files();
        return Ok(json!({"recovered": false, "discarded": true, "manifest": manifest}));
    }
    let partial = manifest_partial(&doc);
    let mut salvaged_partial = false;
    if let Some(p) = partial.as_ref() {
        if take_partial && let Some(seg) = recorder::salvage_partial(p) {
            kept_spans.push((orig_cursor, orig_cursor + seg.duration.0.max(0), new_cursor));
            segments.push(seg);
            salvaged_partial = true;
        } else {
            for log in [p.log.as_deref(), p.camera_log.as_deref()].into_iter().flatten() {
                let _ = std::fs::remove_file(log);
            }
        }
    }
    if segments.is_empty() {
        let _ = std::fs::remove_file(manifest);
        return Err(bad("capture.recover", "no complete segment remains for this capture"));
    }
    let settings_doc: Settings = serde_json::from_value(doc.get("settings").cloned().unwrap_or_else(|| json!({}))).unwrap_or_default();
    let fps = settings_doc.fps.clamp(1, 60);
    let rate = filmcraft_rate(fps);
    let width = segments.first().map_or(settings_doc.width, |s| s.width).max(2);
    let height = segments.first().map_or(settings_doc.height, |s| s.height).max(2);
    let mut seq_settings = SequenceSettings { width, height, frame_rate: rate, ..Default::default() };
    seq_settings.preset = format!("{width}x{height} {fps} i/s");
    let name = unique_sequence_name(s);
    let mut kinds = audio_kinds;
    if kinds.is_empty() && segments.first().is_some_and(|s| s.audio) {
        kinds = vec!["microphone".into()];
    }
    let mut cursor_events: Vec<CursorEvent> = serde_json::from_value(doc.get("cursorEvents").cloned().unwrap_or_else(|| json!([]))).unwrap_or_default();
    let mut key_events: Vec<KeyEvent> = serde_json::from_value(doc.get("keyEvents").cloned().unwrap_or_else(|| json!([]))).unwrap_or_default();
    let raw_markers: Vec<CaptureMarker> = serde_json::from_value(doc.get("markers").cloned().unwrap_or_else(|| json!([]))).unwrap_or_default();
    let remap = |t: i64| -> Option<i64> { kept_spans.iter().find(|(a, b, _)| t >= *a && t < *b).map(|(a, _, new_start)| new_start + (t - a)) };
    if selected_indices.is_some() {
        for e in &mut cursor_events {
            e.time = remap(e.time).unwrap_or(0);
        }
        for e in &mut key_events {
            e.time = remap(e.time).unwrap_or(0);
        }
    }
    let markers: Vec<CaptureMarker> = raw_markers
        .into_iter()
        .filter_map(|mut m| {
            if selected_indices.is_some() {
                m.time = Tick(remap(m.time.0)?);
            }
            Some(m)
        })
        .collect();
    let placed = import_capture_segments(
        s,
        "Recover Screen Capture",
        &segments,
        &ExportSpec {
            sequence: &seq_settings,
            audio_kinds: &kinds,
            rate,
            name: Some(&name),
            target: None,
            camera_size: settings_doc.camera_size,
            camera_corner: &settings_doc.camera_corner,
            cursor: (!cursor_events.is_empty() || !key_events.is_empty()).then_some(CursorSpec {
                settings: &settings_doc,
                events: &cursor_events,
                keys: &key_events,
            }),
            markers: &markers,
            capture: &settings_doc,
        },
    )?;
    let _ = std::fs::remove_file(manifest);
    let Some(seq_id) = placed.sequence else {
        return Err(bad("capture.recover", "the capture could not be placed"));
    };
    if !s.state.open_sequences.contains(&seq_id) {
        s.state.open_sequences.push(seq_id);
    }
    s.state.active_sequence = Some(seq_id);
    s.state.playheads.insert(seq_id, Tick::ZERO);
    s.state.selection.clear();
    Ok(json!({
        "recovered": true,
        "manifest": manifest,
        "sequence": seq_id.0,
        "segments": segments.len(),
        "selected": selected_indices,
        "skipped": total_listed.saturating_sub(segments.len().saturating_sub(usize::from(salvaged_partial))),
        "partial": salvaged_partial,
        "item": placed.items.first().map(|(i, _)| i.0),
        "audio": !kinds.is_empty(),
    }))
}

fn filmcraft_rate(fps: u32) -> FrameRate {
    FrameRate::new(i64::from(fps.max(1)), 1)
}

#[cfg(target_arch = "wasm32")]
fn recoveries_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    let _ = s;
    Ok(json!({"recoveries": []}))
}

#[cfg(target_arch = "wasm32")]
fn recover_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    let _ = s;
    Err(bad("capture.recover", "screen capture recovery is not available in the browser"))
}

#[cfg(target_arch = "wasm32")]
fn recovery_inspect_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    let _ = s;
    Err(bad("capture.recovery.inspect", "screen capture recovery is not available in the browser"))
}

fn num_p(p: &Value, key: &str, default: f64) -> f64 {
    p.get(key).and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(default)
}

/// Detects long inactive stretches in the active sequence: a static picture, no recorded pointer
/// or key input, and quiet audio. Returns timeline ranges to remove and a report.
fn detect_pauses(s: &Session, p: &Value) -> Result<(Vec<TimeRange>, Value)> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let total = seq.video_tracks.iter().chain(&seq.audio_tracks).map(|t| t.end()).max().unwrap_or(Tick::ZERO);
    if total <= Tick::ZERO {
        return Ok((Vec::new(), json!({"ranges": [], "seconds": 0.0, "samples": 0, "truncated": false})));
    }
    let min_secs = num_p(p, "minSeconds", 1.0).clamp(0.2, 60.0);
    let keep_secs = num_p(p, "keepSeconds", 0.15).clamp(0.0, 5.0);
    let motion_threshold = num_p(p, "motionThreshold", 0.015).clamp(0.0, 1.0) as f32;
    let audio_threshold = 10f32.powf(num_p(p, "audioThresholdDb", -45.0) as f32 / 20.0);
    let scale = (32.0 / f64::from(seq.settings.width.max(1))).min(32.0 / f64::from(seq.settings.height.max(1))).max(0.001) as f32;
    let mut step = (filmcraft_time::TICKS_PER_SECOND / 4).max(total.0 / 400).max(1);
    let n = usize::try_from((total.0 + step - 1) / step).unwrap_or(1).min(500);
    step = (total.0 / n.max(1) as i64).max(1);
    let mut input_times: Vec<i64> = Vec::new();
    for track in &seq.video_tracks {
        for it in &track.items {
            if let Some(fx) = it.effect("cursor_effects")
                && let Some(track) = fx.cursor.as_ref()
            {
                let base = it.start.0.saturating_sub(it.source_in.0);
                if let Some(events) = track.events() {
                    input_times.extend(events.iter().filter(|e| e.kind != "move").map(|e| base + e.time));
                }
                if let Some(keys) = track.key_events() {
                    input_times.extend(keys.iter().map(|e| base + e.time));
                }
                if let Some(zooms) = track.zoom_events() {
                    input_times.extend(zooms.iter().map(|e| base + e.time));
                }
            }
        }
    }
    let mut audio: Vec<(i64, i64, Vec<f32>)> = Vec::new();
    for track in &seq.audio_tracks {
        for it in &track.items {
            if let Ok((samples, _)) = crate::transcript::read_mono_audio(s, it.item, TimeRange::new(it.source_in, it.duration)) {
                audio.push((it.start.0, it.end().0, samples));
            }
        }
    }
    let mut active = vec![false; n];
    let mut prev: Option<filmcraft_render::Image> = None;
    let mut analysed = 0usize;
    let mut truncated = false;
    for (i, slot) in active.iter_mut().enumerate() {
        let t = (i as i64 * step).min(total.0.saturating_sub(1)).max(0);
        let Some(img) = s.render_program_at(scale, Tick(t)) else {
            truncated = true;
            break;
        };
        analysed += 1;
        let motion = match &prev {
            Some(prev) if prev.w == img.w && prev.h == img.h && !prev.px.is_empty() => {
                let mut sum = 0.0f32;
                for (a, b) in prev.px.as_chunks::<4>().0.iter().zip(img.px.as_chunks::<4>().0.iter()) {
                    sum += (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs();
                }
                sum / ((img.px.len() / 4).max(1) * 3) as f32
            }
            Some(_) => 1.0,
            None => 0.0,
        };
        let input_active = input_times.iter().any(|&et| et > t - step && et <= t + step / 2);
        let audio_active = audio.iter().any(|(start, end, samples)| {
            if t < *start || t >= *end || samples.is_empty() {
                return false;
            }
            let idx = (((t - *start) as f64 / filmcraft_time::TICKS_PER_SECOND as f64) * 16_000.0) as usize;
            if idx >= samples.len() {
                return false;
            }
            let end_i = (idx + 4_800).min(samples.len());
            let rms = (samples[idx..end_i].iter().map(|v| v * v).sum::<f32>() / (end_i - idx).max(1) as f32).sqrt();
            rms > audio_threshold
        });
        *slot = motion < motion_threshold && !input_active && !audio_active;
        prev = Some(img);
    }
    let mut ranges = Vec::new();
    let mut run_start: Option<usize> = None;
    for i in 0..=analysed {
        let still = i < analysed && active[i];
        if still && run_start.is_none() {
            run_start = Some(i);
        } else if !still && let Some(start) = run_start.take() {
            let from = start as i64 * step;
            let to = ((i as i64) * step).min(total.0);
            let margin = Tick::from_seconds_f64(keep_secs * 0.5);
            let a = Tick(from) + margin;
            let b = Tick(to) - margin;
            if b > a && b - a >= Tick::from_seconds_f64(min_secs) {
                ranges.push(TimeRange::from_bounds(a, b));
            }
        }
    }
    if ranges.len() == 1 && ranges[0].start <= Tick::ZERO && ranges[0].end() >= total {
        ranges.clear();
    }
    let seconds: f64 = ranges.iter().map(|r| (r.end() - r.start).0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64).sum();
    let listed: Vec<Value> = ranges
        .iter()
        .map(|r| json!({"start": r.start.0, "end": r.end().0, "seconds": (r.end() - r.start).0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64}))
        .collect();
    let report = json!({
        "ranges": listed,
        "seconds": seconds,
        "analysedSeconds": analysed as f64 * step as f64 / filmcraft_time::TICKS_PER_SECOND as f64,
        "samples": n,
        "truncated": truncated,
    });
    Ok((ranges, report))
}

fn detect_pauses_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let (_, out) = detect_pauses(s, p)?;
    Ok(out)
}

fn remove_pauses(s: &mut Session, p: &Value) -> Result<Value> {
    let (ranges, detected) = detect_pauses(s, p)?;
    if ranges.is_empty() {
        return Ok(json!({"removed": 0, "ticks": 0, "seconds": 0.0, "detected": detected}));
    }
    let total_removed: i64 = ranges.iter().map(|r| r.duration.0).sum();
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let total =
        s.project.sequence(seq_id).map(|q| q.video_tracks.iter().chain(&q.audio_tracks).map(|t| t.end()).max().unwrap_or(Tick::ZERO)).unwrap_or(Tick::ZERO);
    let frame = s.project.sequence(seq_id).map(|q| q.settings.frame_rate.frame_duration()).unwrap_or(Tick(1));
    if total_removed >= total.0.saturating_sub(frame.0) {
        return Err(bad("sequence.removePauses", "the pauses cover the whole sequence; refusing to delete everything"));
    }
    let n = ranges.len();
    let removed = s.edit_sequence("Remove Pauses", |q, ctx, _| Ok(filmcraft_edit::transcript::ripple_delete_ranges(q, ranges, ctx)))?;
    Ok(json!({"removed": n, "ticks": removed.0, "seconds": removed.seconds(), "detected": detected}))
}

fn remove_pauses_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    remove_pauses(s, p)
}

/// Detects silent spans in the active sequence's audio (mono 16 kHz analysis) and returns the
/// timeline ranges that cutting them would remove, keeping `keep_seconds` of each edge.
fn detect_silences(s: &Session, p: &Value) -> Result<(Vec<TimeRange>, Value)> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let clip = seq
        .audio_tracks
        .iter()
        .filter(|t| t.enabled)
        .flat_map(|t| t.items.iter())
        .filter(|i| i.enabled)
        .min_by_key(|i| i.start)
        .ok_or_else(|| bad("sequence.detectSilence", "the sequence has no audio clip to analyse"))?;
    let item = clip.item;
    let range = TimeRange::new(clip.source_in, clip.duration);
    let (samples, _offset) = crate::transcript::read_mono_audio(s, item, range)?;
    let min_secs = num_p(p, "minSeconds", 0.5).clamp(0.02, 60.0);
    let keep_secs = num_p(p, "keepSeconds", 0.15).clamp(0.0, 10.0);
    let db = num_p(p, "thresholdDb", -45.0);
    let threshold = 10f32.powf((db as f32) / 20.0);
    const RATE: i64 = 16_000;
    let window = 320usize; // 20 ms
    if samples.len() < window {
        return Ok((Vec::new(), json!({"ranges": [], "seconds": 0.0, "analysedSeconds": 0.0})));
    }
    let mut roofs: Vec<f32> = Vec::new();
    for chunk in samples.chunks(window) {
        let rms = (chunk.iter().map(|v| v * v).sum::<f32>() / chunk.len().max(1) as f32).sqrt();
        roofs.push(rms);
    }
    let mut ranges: Vec<TimeRange> = Vec::new();
    let mut run_start: Option<usize> = None;
    for (i, &rms) in roofs.iter().enumerate().chain(std::iter::once((roofs.len(), &1.0f32))) {
        let silent = rms < threshold;
        if silent && run_start.is_none() {
            run_start = Some(i);
        } else if !silent && let Some(start) = run_start.take() {
            let start_t = Tick::from_units((start * window) as i64, RATE);
            let end_t = Tick::from_units((i * window) as i64, RATE);
            let keep = Tick::from_seconds_f64(keep_secs * 0.5);
            let a = start_t + keep;
            let b = end_t - keep;
            if b - a >= Tick::from_seconds_f64(min_secs) {
                let a = clip.start + a;
                let b = clip.start + b;
                if b > a {
                    ranges.push(TimeRange::from_bounds(a, b));
                }
            }
        }
    }
    let total = clip.start + Tick::from_units((roofs.len() * window) as i64, RATE);
    if ranges.len() == 1 && ranges[0].start <= clip.start && ranges[0].end() >= total {
        ranges.clear();
    }
    let seconds: f64 = ranges.iter().map(|r| (r.end() - r.start).0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64).sum();
    let listed: Vec<Value> = ranges
        .iter()
        .map(|r| json!({"start": r.start.0, "end": r.end().0, "seconds": (r.end() - r.start).0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64}))
        .collect();
    let analysed = samples.len() as f64 / RATE as f64;
    Ok((ranges, json!({"ranges": listed, "seconds": seconds, "analysedSeconds": analysed})))
}

fn detect_silence_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let (_, out) = detect_silences(s, p)?;
    Ok(out)
}

fn remove_silences(s: &mut Session, p: &Value) -> Result<Value> {
    let (ranges, detected) = detect_silences(s, p)?;
    if ranges.is_empty() {
        return Ok(json!({"removed": 0, "ticks": 0, "seconds": 0.0, "detected": detected}));
    }
    let n = ranges.len();
    let total = s.edit_sequence("Remove Silence", |q, ctx, _| Ok(filmcraft_edit::transcript::ripple_delete_ranges(q, ranges, ctx)))?;
    Ok(json!({"removed": n, "ticks": total.0, "seconds": total.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64, "detected": detected}))
}

fn remove_silence_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    remove_silences(s, p)
}

/// Builds a vertical sequence from `src_id` with a follow-cursor Motion animation derived from
/// the take's cursor events (or a static centre crop when there are none).
fn create_vertical_sequence(s: &mut Session, src_id: filmcraft_project::ItemId, width: u32, height: u32) -> Result<filmcraft_project::ItemId> {
    let (src, events) = {
        let src = s.project.sequence(src_id).cloned().ok_or_else(|| bad("capture.assist", "the sequence to reframe is gone"))?;
        let mut events: Vec<CursorEvent> = Vec::new();
        if let Some(path) = s.capture.last.as_ref().and_then(|t| t.effects_path.clone())
            && let Ok(bytes) = std::fs::read(path)
            && let Ok(doc) = serde_json::from_slice::<Value>(&bytes)
            && let Ok(list) = serde_json::from_value::<Vec<CursorEvent>>(doc.get("events").cloned().unwrap_or_else(|| json!([])))
        {
            events = list;
        }
        if events.is_empty()
            && let Some(track) =
                src.video_tracks.first().and_then(|t| t.items.first()).and_then(|it| it.effect("cursor_effects")).and_then(|e| e.cursor.as_ref())
        {
            events = track.events().unwrap_or_default();
        }
        (src, events)
    };
    let (width, height) = (width.max(16) & !1, height.max(16) & !1);
    let seq_name = s.project.items.get(&src_id).map(|i| i.name.clone()).unwrap_or_else(|| "Capture".into());
    let base = format!("{seq_name} (Vertical)");
    let name = {
        let names: std::collections::HashSet<String> = s.project.items.values().map(|i| i.name.clone()).collect();
        let mut n = base.clone();
        let mut k = 2;
        while names.contains(&n) {
            n = format!("{base} {k}");
            k += 1;
        }
        n
    };
    let mut seq_settings = src.settings.clone();
    seq_settings.width = width;
    seq_settings.height = height;
    seq_settings.preset = format!("{width}x{height}");
    let cover = (f64::from(width) / f64::from(src.settings.width.max(2))).max(f64::from(height) / f64::from(src.settings.height.max(2)));
    let new_id = s.edit("Create Vertical Capture", |pr, _| -> Result<filmcraft_project::ItemId> {
        let src = pr.sequence(src_id).cloned().ok_or_else(|| bad("capture.assist", "the sequence to reframe is gone"))?;
        let seq_id = pr.new_sequence(&name, seq_settings.clone(), 1, src.audio_tracks.len(), None);
        let mut links: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
        let mut new_links =
            |pr: &mut filmcraft_project::Project, link: Option<u64>| -> Option<u64> { link.map(|l| *links.entry(l).or_insert_with(|| pr.alloc_id())) };
        let mut video = Vec::new();
        for it in src.video_tracks.first().map(|t| t.items.as_slice()).unwrap_or(&[]) {
            let mut n = it.clone();
            n.id = filmcraft_project::ClipId(pr.alloc_id());
            n.link = new_links(pr, it.link);
            if let Some(motion) = n.effects.iter_mut().find(|e| e.effect == "motion") {
                if let Some(p) = motion.param_mut("scale") {
                    p.value = filmcraft_project::ParamValue::Float(cover * 100.0);
                }
                if let Some(pos) = motion.param_mut("position") {
                    let center = filmcraft_geom::Vec2::new(f64::from(width) * 0.5, f64::from(height) * 0.5);
                    pos.value = filmcraft_project::ParamValue::Vec2(center);
                    let mut keys: Vec<filmcraft_project::Keyframe> = events
                        .iter()
                        .filter_map(|e| {
                            let t = Tick(e.time) - it.start;
                            if t < Tick::ZERO || t > n.duration {
                                return None;
                            }
                            Some(filmcraft_project::Keyframe::new(
                                t,
                                filmcraft_project::ParamValue::Vec2(filmcraft_geom::Vec2::new(f64::from(e.x) * f64::from(width), f64::from(height) * 0.5)),
                            ))
                        })
                        .collect();
                    keys.sort_by_key(|k| k.time);
                    keys.dedup_by_key(|k| k.time);
                    pos.keyframes = keys;
                }
            }
            video.push(n);
        }
        let mut audios: Vec<(String, Vec<filmcraft_project::TrackItem>)> = Vec::new();
        for track in &src.audio_tracks {
            let mut items = Vec::new();
            for it in &track.items {
                let mut n = it.clone();
                n.id = filmcraft_project::ClipId(pr.alloc_id());
                n.link = new_links(pr, it.link);
                items.push(n);
            }
            audios.push((track.name.clone(), items));
        }
        let Some(seq) = pr.sequence_mut(seq_id) else {
            return Err(EngineError::NoSequence);
        };
        if let Some(t) = seq.video_tracks.first_mut() {
            t.name = "Screen".into();
            t.items = video;
        }
        for (i, (name, items)) in audios.into_iter().enumerate() {
            if let Some(t) = seq.audio_tracks.get_mut(i) {
                t.name = name;
                t.items = items;
            }
        }
        seq.check().map_err(EngineError::Other)?;
        Ok(seq_id)
    })?;
    Ok(new_id)
}

fn vertical_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let width = u64_p(p, "width").and_then(|n| u32::try_from(n).ok()).unwrap_or(s.capture.settings.assist_vertical_width);
    let height = u64_p(p, "height").and_then(|n| u32::try_from(n).ok()).unwrap_or(s.capture.settings.assist_vertical_height);
    let new_id = create_vertical_sequence(s, seq_id, width, height)?;
    if !s.state.open_sequences.contains(&new_id) {
        s.state.open_sequences.push(new_id);
    }
    s.state.active_sequence = Some(new_id);
    s.state.playheads.insert(new_id, Tick::ZERO);
    Ok(json!({"sequence": new_id.0, "width": width.max(16) & !1, "height": height.max(16) & !1}))
}

/// Audio clips cleanup acts on: `clip`/`clips` named, else the current selection, else every
/// audio clip in the active sequence. When a video clip is named its linked audio and any capture
/// audio overlapping it are included, so `capture.audio.cleanup {clip: screen}` cleans the take.
fn capture_audio_targets(s: &Session, p: &Value, cmd: &str) -> Result<Vec<filmcraft_project::ClipId>> {
    let Some(seq) = s.active_sequence() else { return Ok(Vec::new()) };
    let named: Vec<filmcraft_project::ClipId> = match p.get("clips").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(|v| v.as_u64().map(filmcraft_project::ClipId)).collect(),
        None => match u64_p(p, "clip") {
            Some(c) => vec![filmcraft_project::ClipId(c)],
            None => s.state.selection.clone(),
        },
    };
    let audio: Vec<(filmcraft_project::ClipId, &filmcraft_project::TrackItem, &str)> =
        seq.audio_tracks.iter().flat_map(|t| t.items.iter().map(move |i| (i.id, i, t.name.as_str()))).collect();
    if named.is_empty() {
        return Ok(audio.into_iter().map(|(id, ..)| id).collect());
    }
    let mut out = Vec::new();
    for c in &named {
        if audio.iter().any(|(id, ..)| id == c) && !out.contains(c) {
            out.push(*c);
        }
        if let Some((_, item)) = seq.find_item(*c) {
            for (id, a, _) in &audio {
                let linked = item.link.is_some() && a.link == item.link;
                let overlaps = a.start < item.end() && item.start < a.end();
                if (linked || overlaps) && !out.contains(id) {
                    out.push(*id);
                }
            }
        }
    }
    if out.is_empty() {
        return Err(bad(cmd, "no audio clip belongs to that take"));
    }
    Ok(out)
}

fn audio_cleanup_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.audio.cleanup";
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let sr = seq.settings.sample_rate.max(1);
    let on = match p.get("on").and_then(Value::as_str) {
        Some("microphone" | "system" | "both") => p["on"].as_str().unwrap_or("both").to_string(),
        Some(_) => return Err(bad(CMD, "`on` must be `microphone`, `system` or `both`")),
        None => "both".to_string(),
    };
    let amount = p.get("amount").and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 100.0));
    let normalize = match p.get("normalize") {
        Some(v) => v.as_bool().ok_or_else(|| bad(CMD, "`normalize` must be true or false"))?,
        None => false,
    };
    let denoise = match p.get("denoise") {
        Some(Value::Bool(b)) => b.then_some(amount.unwrap_or(40.0)),
        Some(v) => Some(v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad(CMD, "`denoise` must be true, false or an amount 0..100"))?.clamp(0.0, 100.0)),
        None => (p.get("normalize").is_none() || amount.is_some()).then_some(amount.unwrap_or(40.0)),
    };
    if denoise.is_none() && !normalize {
        return Err(bad(CMD, "nothing to do: pass `denoise`, `normalize` or both"));
    }
    let target = p.get("target").and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(-16.0).clamp(-40.0, -6.0);
    let clips = capture_audio_targets(s, p, CMD)?;
    if clips.is_empty() {
        return Err(bad(CMD, "the capture has no audio clip to clean up"));
    }
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let mut loudness: Vec<(filmcraft_project::ClipId, Option<f64>)> = Vec::new();
    if normalize {
        for (id, it, _) in seq.audio_tracks.iter().flat_map(|t| t.items.iter().map(move |i| (i.id, i, t.name.as_str()))) {
            if clips.contains(&id) {
                loudness.push((id, crate::essential_sound::clip_loudness(it, sr, &provider)));
            }
        }
    }
    let mut report: Vec<Value> = Vec::new();
    let clips_for_edit = clips.clone();
    let loud_copy = loudness.clone();
    s.edit_sequence("Clean Up Capture Audio", |q, _, _| {
        for ti in 0..q.audio_tracks.len() {
            let track_name = q.audio_tracks[ti].name.clone();
            for it in q.audio_tracks[ti].items.iter_mut() {
                let id = it.id;
                if !clips_for_edit.contains(&id) {
                    continue;
                }
                let is_system = track_name.to_lowercase().contains("system");
                let matches_on = match on.as_str() {
                    "microphone" => !is_system,
                    "system" => is_system,
                    _ => true,
                };
                if !matches_on {
                    report.push(json!({"clip": id.0, "skipped": format!("track `{track_name}` not selected by `{on}`")}));
                    continue;
                }
                if let Some(amount) = denoise {
                    let mut def = filmcraft_project::find_effect("denoise").ok_or_else(|| bad(CMD, "DeNoise effect definition missing"))?.instance();
                    def.effect = "denoise".into();
                    if let Some(par) = def.param_mut("amount") {
                        par.value = filmcraft_project::ParamValue::Float(amount);
                    }
                    if let Some(existing) = it.effects.iter_mut().find(|e| e.effect == "denoise" && !e.essential) {
                        *existing = def;
                    } else {
                        it.effects.push(def);
                    }
                }
                let mut item_report = json!({"clip": id.0, "track": track_name});
                if let Some(amount) = denoise {
                    item_report["denoised"] = json!(amount);
                }
                if normalize {
                    let measured = loud_copy.iter().find(|(c, _)| *c == id).and_then(|(_, l)| *l);
                    match measured {
                        Some(l) => {
                            let gain = filmcraft_audio_dsp::normalize_gain_db(l, target);
                            it.gain_db = (it.gain_db + gain).clamp(-96.0, 96.0);
                            item_report["measuredLufs"] = json!(l);
                            item_report["gainDb"] = json!(gain);
                        }
                        None => item_report["normalizeSkipped"] = json!("silent or no audio"),
                    }
                }
                report.push(item_report);
            }
        }
        Ok(())
    })?;
    let changed = report.iter().filter(|r| r.get("skipped").is_none()).count();
    if changed == 0 {
        return Err(bad(CMD, "no captured audio matched the cleanup selection"));
    }
    Ok(json!({"clips": report, "changed": changed, "denoise": denoise, "normalize": normalize, "on": on}))
}

/// `capture.audio.duckMusic`: lower music/ambience clips under the capture's voice using the
/// existing Essential Sound ducking (`essentialSound.generateDucking`). Music clips that overlap
/// the take and are typed Music/Ambience, or sit on a track named Music/Ambience, are targeted;
/// untyped ones get the matching type first.
fn duck_music_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.audio.duckMusic";
    let clip = take_clip_id(s, p, CMD)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let candidates: Vec<(u64, String)> = {
        let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
        let (_, screen) = seq.find_item(clip).ok_or_else(|| bad(CMD, "clip is not in the active timeline"))?;
        let (a, b) = (screen.start, screen.end());
        let mut out = Vec::new();
        for track in &seq.audio_tracks {
            let lname = track.name.to_lowercase();
            let track_kind = if lname.contains("music") {
                Some("music")
            } else if lname.contains("ambien") || lname.contains("ambience") {
                Some("ambience")
            } else {
                None
            };
            for it in &track.items {
                if !(it.start < b && a < it.end()) {
                    continue;
                }
                let kind = match it.essential.as_ref().map(|e| e.kind) {
                    Some(filmcraft_project::AudioType::Music) => Some("music"),
                    Some(filmcraft_project::AudioType::Ambience) => Some("ambience"),
                    Some(_) => None,
                    None => track_kind,
                };
                if let Some(kind) = kind {
                    out.push((it.id.0, kind.to_string()));
                }
            }
        }
        out
    };
    if candidates.is_empty() {
        return Err(bad(CMD, "no Music or Ambience clip overlaps this capture (add a music track or set a clip's audio type to Music)"));
    }
    for (id, kind) in &candidates {
        let set = s.execute("essentialSound.setType", json!({"clips": [id], "type": kind})).err();
        if let Some(e) = set {
            return Err(bad(CMD, e.to_string()));
        }
    }
    let ids: Vec<u64> = candidates.iter().map(|(id, _)| *id).collect();
    let ducked = s.execute("essentialSound.generateDucking", json!({"clips": ids}))?;
    Ok(json!({"clips": ids, "ducking": ducked}))
}

/// Runs the configured assisted edit on `seq_id`: pause/silence cuts, audio cleanup, automatic captions, a vertical
/// sequence and chapter markers, each step reporting whether it ran or why it was skipped.
fn run_assisted_edit(s: &mut Session, seq_id: filmcraft_project::ItemId, settings: &Settings) -> Result<Value> {
    if s.project.sequence(seq_id).is_none() {
        return Err(bad("capture.assist", "no capture sequence to edit"));
    }
    s.state.active_sequence = Some(seq_id);
    let mut result = json!({});
    if settings.assist_cut_pauses {
        let params = json!({"minSeconds": settings.assist_pause_seconds, "keepSeconds": 0.15});
        let step = match remove_pauses(s, &params) {
            Ok(v) => json!({"done": v["removed"].as_u64().unwrap_or(0) > 0, "removed": v["removed"], "seconds": v["seconds"], "detected": v["detected"]}),
            Err(e) => json!({"done": false, "error": e.to_string()}),
        };
        result["cutPauses"] = step;
    }
    if settings.assist_cut_silences {
        let params = json!({"minSeconds": settings.assist_silence_seconds, "keepSeconds": 0.15, "thresholdDb": -45.0});
        let step = match remove_silences(s, &params) {
            Ok(v) => json!({"done": v["removed"].as_u64().unwrap_or(0) > 0, "removed": v["removed"], "seconds": v["seconds"], "detected": v["detected"]}),
            Err(e) => json!({"done": false, "error": e.to_string()}),
        };
        result["cutSilences"] = step;
    } else {
        result["cutSilences"] = json!({"done": false, "skipped": "not enabled"});
    }
    if settings.assist_denoise || settings.assist_normalize {
        let params = json!({
            "denoise": settings.assist_denoise.then_some(settings.assist_denoise_amount),
            "normalize": settings.assist_normalize,
            "on": settings.assist_denoise_on,
        });
        let step = match audio_cleanup_cmd(s, &params) {
            Ok(v) => json!({"done": v["changed"].as_u64().unwrap_or(0) > 0, "changed": v["changed"], "clips": v["clips"]}),
            Err(e) => json!({"done": false, "skipped": e.to_string()}),
        };
        result["cleanup"] = step;
    } else {
        result["cleanup"] = json!({"done": false, "skipped": "not enabled"});
    }
    if settings.assist_chapters {
        match add_chapters(s, seq_id) {
            Ok(n) => result["chapters"] = json!({"done": n > 0, "markers": n}),
            Err(e) => result["chapters"] = json!({"done": false, "error": e.to_string()}),
        }
    } else {
        result["chapters"] = json!({"done": false, "skipped": "not enabled"});
    }
    if settings.assist_captions {
        let items: Vec<filmcraft_project::ItemId> = s
            .project
            .sequence(seq_id)
            .map(|q| q.video_tracks.iter().flat_map(|t| t.items.iter().map(|i| i.item)).collect::<std::collections::BTreeSet<_>>().into_iter().collect())
            .unwrap_or_default();
        let step = if items.is_empty() {
            json!({"done": false, "skipped": "no video to transcribe"})
        } else {
            match s.execute("transcript.generate", json!({"items": items})) {
                Err(e) => json!({"done": false, "error": e.to_string()}),
                Ok(_) => match s.execute("transcript.createCaptions", json!({})) {
                    Err(e) => json!({"done": false, "error": e.to_string()}),
                    Ok(created) => {
                        let track = created["track"].clone();
                        let style = if let Some(tid) = created["track"].as_u64() {
                            s.execute(
                                "captions.setStyle",
                                json!({"track": tid, "highlight": settings.assist_highlight_color, "animation": settings.assist_caption_style}),
                            )
                            .err()
                            .map(|e| e.to_string())
                        } else {
                            None
                        };
                        let mut out = json!({"done": true, "track": track, "captions": created["captions"]});
                        if let Some(e) = style {
                            out["styleError"] = json!(e);
                        }
                        out
                    }
                },
            }
        };
        result["captions"] = step;
    } else {
        result["captions"] = json!({"done": false, "skipped": "not enabled"});
    }
    if settings.assist_vertical {
        match create_vertical_sequence(s, seq_id, settings.assist_vertical_width, settings.assist_vertical_height) {
            Ok(new_id) => {
                if !s.state.open_sequences.contains(&new_id) {
                    s.state.open_sequences.push(new_id);
                }
                s.state.active_sequence = Some(new_id);
                s.state.playheads.insert(new_id, Tick::ZERO);
                result["vertical"] = json!({"done": true, "sequence": new_id.0, "width": settings.assist_vertical_width.max(16) & !1, "height": settings.assist_vertical_height.max(16) & !1});
            }
            Err(e) => result["vertical"] = json!({"done": false, "error": e.to_string()}),
        }
    } else {
        result["vertical"] = json!({"done": false, "skipped": "not enabled"});
    }
    Ok(result)
}

/// Adds chapter markers at the starts of the sequence's clips (and at the start when the sequence
/// is a single clip).
fn add_chapters(s: &mut Session, seq_id: filmcraft_project::ItemId) -> Result<usize> {
    let times: Vec<Tick> = match s.project.sequence(seq_id) {
        Some(q) => {
            let mut t: Vec<Tick> = q.video_tracks.iter().flat_map(|tr| tr.items.iter().map(|i| i.start)).collect();
            t.sort();
            t.dedup();
            if t.is_empty() { vec![Tick::ZERO] } else { t }
        }
        None => return Err(EngineError::NoSequence),
    };
    let mut n = 0;
    for (i, t) in times.into_iter().enumerate() {
        let name = format!("Part {}", i + 1);
        if s.execute("markers.add", json!({"time": t.0, "name": name})).is_ok() {
            n += 1;
        }
    }
    Ok(n)
}

fn take_clip_id(s: &Session, p: &Value, cmd: &str) -> Result<filmcraft_project::ClipId> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let clip = if let Some(id) = u64_p(p, "clip") {
        filmcraft_project::ClipId(id)
    } else if let Some(&id) = s.state.selection.first() {
        id
    } else if let Some(id) = s.capture.last.as_ref().and_then(|t| t.clip) {
        filmcraft_project::ClipId(id)
    } else {
        return Err(bad(cmd, "select a capture clip (or pass `clip`)"));
    };
    if seq.find_item(clip).is_none() {
        return Err(bad(cmd, format!("clip {} is not in the active timeline", clip.0)));
    }
    Ok(clip)
}

fn annotation_effect_mut(it: &mut filmcraft_project::TrackItem) -> Result<&mut filmcraft_project::EffectInstance> {
    if !it.effects.iter().any(|e| e.effect == "capture_annotations") {
        let mut instance = filmcraft_project::find_effect("capture_annotations")
            .ok_or_else(|| bad("capture.annotation", "Capture Annotations effect definition missing"))?
            .instance();
        instance.effect = "capture_annotations".into();
        it.effects.push(instance);
    }
    it.effects.iter_mut().find(|e| e.effect == "capture_annotations").ok_or_else(|| bad("capture.annotation", "annotations effect missing"))
}

fn read_annotations(e: &filmcraft_project::EffectInstance, cmd: &str) -> Result<Vec<CaptureAnnotation>> {
    let raw = match e.param("items").map(|p| &p.value) {
        Some(filmcraft_project::ParamValue::Text(s)) => s.as_str(),
        _ => "",
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut list: Vec<CaptureAnnotation> = serde_json::from_str(raw).map_err(|e| bad(cmd, format!("annotations data is damaged: {e}")))?;
    list.truncate(200);
    Ok(list)
}

fn write_annotations(e: &mut filmcraft_project::EffectInstance, list: &[CaptureAnnotation], cmd: &str) -> Result<()> {
    let json = serde_json::to_string(list).map_err(|e| bad(cmd, format!("could not store annotations: {e}")))?;
    set_effect_param(e, "items", filmcraft_project::ParamValue::Text(json));
    Ok(())
}

fn annotation_kind(p: &Value, cmd: &str) -> Result<String> {
    let kind = p.get("kind").and_then(Value::as_str).unwrap_or("");
    if !matches!(kind, "arrow" | "box" | "ellipse" | "text" | "step") {
        return Err(bad(cmd, "`kind` must be `arrow`, `box`, `ellipse`, `text` or `step`"));
    }
    Ok(kind.to_string())
}

fn annotation_seconds(p: &Value, key: &str, cmd: &str) -> Result<Option<f64>> {
    match p.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => {
            v.as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(Some).ok_or_else(|| bad(cmd, format!("`{key}` must be a non-negative number of seconds")))
        }
    }
}

fn annotation_geometry(p: &Value, cmd: &str) -> Result<[Option<f32>; 4]> {
    let axis = |key: &str, min: f32| -> Result<Option<f32>> {
        match p.get(key).filter(|v| !v.is_null()) {
            None => Ok(None),
            Some(v) => v
                .as_f64()
                .filter(|n| n.is_finite())
                .map(|n| Some((n as f32).clamp(min, 1.0)))
                .ok_or_else(|| bad(cmd, format!("`{key}` must be a finite number"))),
        }
    };
    Ok([axis("x", 0.0)?, axis("y", 0.0)?, axis("width", 0.01)?, axis("height", 0.01)?])
}

fn annotation_color_value(v: &Value, cmd: &str) -> Result<[f32; 4]> {
    let arr = v.as_array().filter(|a| a.len() == 4).ok_or_else(|| bad(cmd, "`color` must be [r,g,b,a]"))?;
    let mut out = [0.0f32; 4];
    for (i, c) in arr.iter().enumerate() {
        out[i] = c.as_f64().filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 1.0) as f32).ok_or_else(|| bad(cmd, "`color` components must be finite numbers"))?;
    }
    Ok(out)
}

fn annotation_list_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.annotation.list";
    let clip = take_clip_id(s, p, CMD)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad(CMD, "clip is not in the active timeline"))?;
    let list = match it.effect("capture_annotations") {
        Some(e) => read_annotations(e, CMD)?,
        None => Vec::new(),
    };
    Ok(json!({"clip": clip.0, "annotations": list}))
}

fn annotation_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.annotation.add";
    let clip = take_clip_id(s, p, CMD)?;
    let kind = annotation_kind(p, CMD)?;
    let start_s = annotation_seconds(p, "start", CMD)?;
    let duration_s = annotation_seconds(p, "duration", CMD)?;
    let fade_s = annotation_seconds(p, "fade", CMD)?;
    let geom = annotation_geometry(p, CMD)?;
    let color = match p.get("color").filter(|v| !v.is_null()) {
        Some(v) => Some(annotation_color_value(v, CMD)?),
        None => None,
    };
    let text = match p.get("text").filter(|v| !v.is_null()) {
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.len() > 512 {
                return Err(bad(CMD, "`text` is too long (512 bytes at most)"));
            }
            Some(s.to_string())
        }
        Some(_) => return Err(bad(CMD, "`text` must be a string")),
        None => None,
    };
    let (clip_start, clip_duration) = {
        let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
        let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
        let (_, it) = seq.find_item(clip).ok_or_else(|| bad(CMD, "clip is not in the active timeline"))?;
        (it.start, it.duration)
    };
    let default_start = (s.playhead().0 - clip_start.0).clamp(0, clip_duration.0);
    let start = start_s.map(cursor_ticks).unwrap_or(default_start);
    let duration = duration_s.map(cursor_ticks).unwrap_or(2 * filmcraft_time::TICKS_PER_SECOND).clamp(1, 3600 * filmcraft_time::TICKS_PER_SECOND);
    let fade = fade_s.map(cursor_ticks).unwrap_or(filmcraft_time::TICKS_PER_SECOND * 15 / 100).clamp(0, duration);
    let thickness = match p.get("thickness").filter(|v| !v.is_null()) {
        Some(v) => v.as_f64().filter(|n| n.is_finite()).map(|n| n.clamp(0.001, 0.05) as f32).ok_or_else(|| bad(CMD, "`thickness` must be a finite number"))?,
        None => 0.008,
    };
    let font_size = match p.get("fontSize").filter(|v| !v.is_null()) {
        Some(v) => v.as_f64().filter(|n| n.is_finite()).map(|n| n.clamp(0.01, 0.5) as f32).ok_or_else(|| bad(CMD, "`fontSize` must be a finite number"))?,
        None => 0.06,
    };
    s.edit_sequence("Add Capture Annotation", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = annotation_effect_mut(it)?;
        let mut list = read_annotations(e, CMD)?;
        if list.len() >= 200 {
            return Err(bad(CMD, "too many annotations on this clip (200 at most)"));
        }
        let id = list.iter().map(|a| a.id).max().unwrap_or(0).saturating_add(1).max(1);
        let default_geom = match kind.as_str() {
            "text" | "step" => [0.4, 0.4, 0.2, 0.12],
            "box" | "ellipse" => [0.3, 0.3, 0.3, 0.25],
            _ => [0.1, 0.1, 0.4, 0.3],
        };
        let x: f32 = geom[0].unwrap_or(default_geom[0]).clamp(0.0, 1.0);
        let y: f32 = geom[1].unwrap_or(default_geom[1]).clamp(0.0, 1.0);
        let width: f32 = geom[2].unwrap_or(default_geom[2]).clamp(0.01, (1.0 - x).max(0.01));
        let height: f32 = geom[3].unwrap_or(default_geom[3]).clamp(0.01, (1.0 - y).max(0.01));
        let text = match text {
            Some(t) => t,
            None if kind == "step" => {
                let n = list.iter().filter(|a| a.kind == "step").count() + 1;
                n.to_string()
            }
            None if kind == "text" => "Text".to_string(),
            None => String::new(),
        };
        let ann = CaptureAnnotation {
            id,
            kind,
            start,
            duration,
            fade,
            x,
            y,
            width,
            height,
            color: color.unwrap_or([1.0, 0.78, 0.1, 1.0]),
            text,
            thickness,
            font_size,
        };
        list.push(ann.clone());
        write_annotations(e, &list, CMD)?;
        Ok(json!(ann))
    })
}

fn annotation_set_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.annotation.set";
    let clip = take_clip_id(s, p, CMD)?;
    let id = u64_p(p, "id").ok_or_else(|| bad(CMD, "need `id`"))?;
    let kind = if p.get("kind").filter(|v| !v.is_null()).is_some() { Some(annotation_kind(p, CMD)?) } else { None };
    let start_s = annotation_seconds(p, "start", CMD)?;
    let duration_s = annotation_seconds(p, "duration", CMD)?;
    let fade_s = annotation_seconds(p, "fade", CMD)?;
    let geom = annotation_geometry(p, CMD)?;
    let color = match p.get("color").filter(|v| !v.is_null()) {
        Some(v) => Some(annotation_color_value(v, CMD)?),
        None => None,
    };
    let text = match p.get("text").filter(|v| !v.is_null()) {
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.len() > 512 {
                return Err(bad(CMD, "`text` is too long (512 bytes at most)"));
            }
            Some(s.to_string())
        }
        Some(_) => return Err(bad(CMD, "`text` must be a string")),
        None => None,
    };
    let thickness = match p.get("thickness").filter(|v| !v.is_null()) {
        Some(v) => {
            Some(v.as_f64().filter(|n| n.is_finite()).map(|n| n.clamp(0.001, 0.05) as f32).ok_or_else(|| bad(CMD, "`thickness` must be a finite number"))?)
        }
        None => None,
    };
    let font_size = match p.get("fontSize").filter(|v| !v.is_null()) {
        Some(v) => Some(v.as_f64().filter(|n| n.is_finite()).map(|n| n.clamp(0.01, 0.5) as f32).ok_or_else(|| bad(CMD, "`fontSize` must be a finite number"))?),
        None => None,
    };
    s.edit_sequence("Edit Capture Annotation", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = annotation_effect_mut(it)?;
        let mut list = read_annotations(e, CMD)?;
        let Some(ann) = list.iter_mut().find(|a| a.id == id) else {
            return Err(bad(CMD, format!("no annotation {id} on this clip")));
        };
        if let Some(k) = kind {
            ann.kind = k;
        }
        if let Some(v) = start_s {
            ann.start = cursor_ticks(v);
        }
        if let Some(v) = duration_s {
            ann.duration = cursor_ticks(v).clamp(1, 3600 * filmcraft_time::TICKS_PER_SECOND);
        }
        if let Some(v) = fade_s {
            ann.fade = cursor_ticks(v).clamp(0, ann.duration);
        }
        if let Some(v) = geom[0] {
            ann.x = v.clamp(0.0, 1.0);
        }
        if let Some(v) = geom[1] {
            ann.y = v.clamp(0.0, 1.0);
        }
        if let Some(v) = geom[2] {
            ann.width = v.clamp(0.01, (1.0 - ann.x).max(0.01));
        }
        if let Some(v) = geom[3] {
            ann.height = v.clamp(0.01, (1.0 - ann.y).max(0.01));
        }
        if let Some(c) = color {
            ann.color = c;
        }
        if let Some(t) = text {
            ann.text = t;
        }
        if let Some(t) = thickness {
            ann.thickness = t;
        }
        if let Some(f) = font_size {
            ann.font_size = f;
        }
        let out = ann.clone();
        write_annotations(e, &list, CMD)?;
        Ok(json!(out))
    })
}

fn annotation_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.annotation.remove";
    let clip = take_clip_id(s, p, CMD)?;
    let id = u64_p(p, "id").ok_or_else(|| bad(CMD, "need `id`"))?;
    s.edit_sequence("Remove Capture Annotation", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = annotation_effect_mut(it)?;
        let mut list = read_annotations(e, CMD)?;
        let before = list.len();
        list.retain(|a| a.id != id);
        if list.len() == before {
            return Err(bad(CMD, format!("no annotation {id} on this clip")));
        }
        write_annotations(e, &list, CMD)?;
        Ok(json!({"removed": true, "remaining": list.len()}))
    })
}

fn overlay_effect_index(p: &Value, cmd: &str) -> Result<usize> {
    let idx = u64_p(p, "effect").ok_or_else(|| bad(cmd, "need `effect` (the effect index on the clip)"))? as usize;
    Ok(idx)
}

fn overlay_json(index: usize, e: &filmcraft_project::EffectInstance) -> Value {
    let boolean = |id: &str, default: bool| e.param(id).and_then(|p| p.value.as_bool()).unwrap_or(default);
    let choice = |id: &str| match e.param(id).map(|p| &p.value) {
        Some(filmcraft_project::ParamValue::Choice(i)) => *i,
        _ => 0,
    };
    json!({
        "effect": index,
        "id": e.effect,
        "x": e.f64_at("x", Tick::ZERO),
        "y": e.f64_at("y", Tick::ZERO),
        "width": e.f64_at("width", Tick::ZERO),
        "height": e.f64_at("height", Tick::ZERO),
        "style": if e.effect == "capture_privacy" { Some(choice("style")) } else { None },
        "shape": if e.effect == "capture_spotlight" { Some(choice("shape")) } else { None },
        "strength": e.f64_at("strength", Tick::ZERO),
        "dim": e.f64_at("dim", Tick::ZERO),
        "feather": e.f64_at("feather", Tick::ZERO),
        "opacity": e.f64_at("opacity", Tick::ZERO),
        "enabled": boolean("enabled", e.enabled),
    })
}

fn overlay_list_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.overlay.list";
    let clip = take_clip_id(s, p, CMD)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad(CMD, "clip is not in the active timeline"))?;
    let overlays: Vec<Value> = it
        .effects
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e.effect.as_str(), "capture_privacy" | "capture_spotlight"))
        .map(|(i, e)| overlay_json(i, e))
        .collect();
    Ok(json!({"clip": clip.0, "overlays": overlays}))
}

fn overlay_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.overlay.add";
    let clip = take_clip_id(s, p, CMD)?;
    let kind = p.get("kind").and_then(Value::as_str).unwrap_or("privacy");
    let effect_id = match kind {
        "privacy" | "capture_privacy" => "capture_privacy",
        "spotlight" | "capture_spotlight" => "capture_spotlight",
        _ => return Err(bad(CMD, "`kind` must be `privacy` or `spotlight`")),
    };
    s.edit_sequence("Add Capture Overlay", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let mut instance = filmcraft_project::find_effect(effect_id).ok_or_else(|| bad(CMD, "effect definition missing"))?.instance();
        instance.effect = effect_id.to_string();
        it.effects.push(instance);
        let index = it.effects.len() - 1;
        Ok(overlay_json(index, &it.effects[index]))
    })
}

fn overlay_set_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.overlay.set";
    let clip = take_clip_id(s, p, CMD)?;
    let index = overlay_effect_index(p, CMD)?;
    s.edit_sequence("Edit Capture Overlay", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = it.effects.get_mut(index).ok_or_else(|| bad(CMD, "no such effect on clip"))?;
        if !matches!(e.effect.as_str(), "capture_privacy" | "capture_spotlight") {
            return Err(bad(CMD, "that effect is not a capture privacy/spotlight overlay"));
        }
        for (key, min, max) in [("x", 0.0, 1.0), ("y", 0.0, 1.0), ("width", 0.02, 1.0), ("height", 0.02, 1.0)] {
            if let Some(v) = p.get(key).filter(|v| !v.is_null()) {
                let n = v
                    .as_f64()
                    .filter(|n| n.is_finite() && (*n >= min) && (*n <= max))
                    .ok_or_else(|| bad(CMD, format!("`{key}` must be between {min} and {max}")))?;
                set_effect_param(e, key, filmcraft_project::ParamValue::Float(n));
            }
        }
        for (key, min, max) in [("feather", 0.0, 0.5), ("opacity", 0.0, 100.0), ("dim", 0.0, 100.0), ("strength", 1.0, 80.0)] {
            if let Some(v) = p.get(key).filter(|v| !v.is_null()) {
                let n = v
                    .as_f64()
                    .filter(|n| n.is_finite() && (*n >= min) && (*n <= max))
                    .ok_or_else(|| bad(CMD, format!("`{key}` must be between {min} and {max}")))?;
                set_effect_param(e, key, filmcraft_project::ParamValue::Float(n));
            }
        }
        if let Some(v) = p.get("style").filter(|v| !v.is_null()) {
            let idx = v.as_u64().filter(|v| *v <= 1).ok_or_else(|| bad(CMD, "`style` must be 0 (blur) or 1 (mosaic)"))? as u32;
            set_effect_param(e, "style", filmcraft_project::ParamValue::Choice(idx));
        }
        if let Some(v) = p.get("shape").filter(|v| !v.is_null()) {
            let idx = v.as_u64().filter(|v| *v <= 1).ok_or_else(|| bad(CMD, "`shape` must be 0 (rectangle) or 1 (ellipse)"))? as u32;
            set_effect_param(e, "shape", filmcraft_project::ParamValue::Choice(idx));
        }
        Ok(overlay_json(index, e))
    })
}

fn overlay_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.overlay.remove";
    let clip = take_clip_id(s, p, CMD)?;
    let index = overlay_effect_index(p, CMD)?;
    s.edit_sequence("Remove Capture Overlay", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = it.effects.get(index).ok_or_else(|| bad(CMD, "no such effect on clip"))?;
        if !matches!(e.effect.as_str(), "capture_privacy" | "capture_spotlight") {
            return Err(bad(CMD, "that effect is not a capture privacy/spotlight overlay"));
        }
        it.effects.remove(index);
        Ok(json!({"removed": true, "index": index}))
    })
}

fn take_trim_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.take.trim";
    let clip = take_clip_id(s, p, CMD)?;
    let ripple = bool_p(p, "ripple").unwrap_or(true);
    let result = s.edit_sequence("Trim Capture", |q, _ctx, _| {
        let rate = q.settings.frame_rate;
        let (_, it) = q.find_item(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let old_start = it.start;
        let old_duration = it.duration;
        let secs_to_tick = |key: &str, default: f64| -> Result<Tick> {
            let secs = match p.get(key).filter(|v| !v.is_null()) {
                Some(v) => {
                    v.as_f64().filter(|n| n.is_finite() && *n >= 0.0).ok_or_else(|| bad(CMD, format!("`{key}` must be a non-negative number of seconds")))?
                }
                None => default,
            };
            Ok(rate.snap_nearest(Tick::from_seconds_f64(secs)))
        };
        let in_t = secs_to_tick("inSeconds", 0.0)?;
        let out_default = old_duration.seconds();
        let out_t = secs_to_tick("outSeconds", out_default)?;
        let frame = rate.frame_duration();
        if out_t > old_duration + frame {
            return Err(bad(CMD, "`outSeconds` is past the end of the clip"));
        }
        let out_t = out_t.min(old_duration);
        if in_t.saturating_add(frame) > out_t || out_t - in_t < frame {
            return Err(bad(CMD, "the trim would leave less than one frame"));
        }
        if in_t <= Tick::ZERO && out_t == old_duration {
            return Ok(json!({"clip": clip.0, "in": 0, "out": out_t.seconds(), "duration": old_duration.0, "removed": 0, "seconds": 0.0}));
        }
        let new_duration = out_t - in_t;
        let head_removed = in_t;
        let tail_removed = old_duration - out_t;
        let removed = head_removed + tail_removed;
        let target_link = q.find_item(clip).and_then(|(_, it)| it.link);
        let mut targets = Vec::new();
        for track in q.all_tracks() {
            for item in &track.items {
                let linked = item.id == clip || (item.link.is_some() && item.link == target_link);
                let aligned_camera = item.start == old_start && item.duration == old_duration;
                if linked || aligned_camera {
                    targets.push(item.id);
                }
            }
        }
        let target_set: std::collections::HashSet<filmcraft_project::ClipId> = targets.iter().copied().collect();
        let old_end = old_start + old_duration;
        for track in q.all_tracks_mut() {
            for item in &mut track.items {
                if target_set.contains(&item.id) {
                    item.source_in += in_t;
                    item.duration = new_duration;
                    item.start = old_start + if ripple { Tick::ZERO } else { in_t };
                } else if ripple && item.start >= old_end {
                    item.start -= removed;
                }
            }
            track.sort();
        }
        Ok(json!({
            "clip": clip.0,
            "in": in_t.seconds(),
            "out": out_t.seconds(),
            "duration": new_duration.0,
            "removed": removed.0,
            "seconds": removed.seconds(),
            "ripple": ripple,
        }))
    })?;
    Ok(result)
}

const CURSOR_KINDS: &[&str] = &["move", "down", "up", "drag", "key", "zoom"];

fn resolve_cursor_clip(s: &Session, p: &Value, cmd: &str) -> Result<filmcraft_project::ClipId> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let clip = if let Some(id) = u64_p(p, "clip") {
        filmcraft_project::ClipId(id)
    } else if let Some(&id) = s.state.selection.first() {
        id
    } else if let Some(id) = s.capture.last.as_ref().and_then(|t| t.clip) {
        filmcraft_project::ClipId(id)
    } else {
        return Err(bad(cmd, "select a clip with Cursor Effects (or pass `clip`)"));
    };
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    if seq.find_item(clip).is_none() {
        return Err(bad(cmd, format!("clip {} is not in the active timeline", clip.0)));
    }
    Ok(clip)
}

fn cursor_track_parts(e: &filmcraft_project::EffectInstance) -> Option<(Vec<CursorEvent>, Vec<KeyEvent>, Vec<ZoomEvent>)> {
    let track = e.cursor.as_deref()?;
    Some((track.events()?, track.key_events()?, track.zoom_events()?))
}

fn cursor_params_json(e: &filmcraft_project::EffectInstance) -> Value {
    let mode_idx = match e.param("zoom_mode").map(|p| &p.value) {
        Some(filmcraft_project::ParamValue::Choice(i)) => *i,
        _ => 0,
    };
    let mode = ["off", "click", "follow", "action", "manual"].get(mode_idx as usize).copied().unwrap_or("off");
    let boolean = |id: &str, default: bool| e.param(id).and_then(|p| p.value.as_bool()).unwrap_or(default);
    json!({
        "zoom_mode": mode,
        "zoom_mode_index": mode_idx,
        "zoom_factor": e.f64_at("zoom_factor", Tick::ZERO),
        "zoom_duration": e.f64_at("zoom_duration", Tick::ZERO),
        "zoom_action_keys": boolean("zoom_action_keys", false),
        "cursor_smoothing": e.f64_at("cursor_smoothing", Tick::ZERO),
        "cursor_idle_hide": e.f64_at("cursor_idle_hide", Tick::ZERO),
        "cursor_visible": boolean("cursor_visible", true),
        "click_highlight": boolean("click_highlight", true),
        "keystroke_callouts": boolean("keystroke_callouts", false),
        "keystroke_duration": e.f64_at("keystroke_duration", Tick::ZERO),
    })
}

fn cursor_seconds(v: &Value, key: &str, cmd: &str) -> Result<f64> {
    v.as_f64().filter(|n| n.is_finite() && *n >= 0.0).ok_or_else(|| bad(cmd, format!("`{key}` must be a non-negative number of seconds")))
}

fn cursor_ticks(seconds: f64) -> i64 {
    (seconds * filmcraft_time::TICKS_PER_SECOND as f64).round() as i64
}

fn cursor_time_range(p: &Value, cmd: &str) -> Result<(i64, i64)> {
    if let Some(v) = p.get("at").filter(|v| !v.is_null()) {
        let t = cursor_ticks(cursor_seconds(v, "at", cmd)?);
        return Ok((t.saturating_sub(1), t.saturating_add(1)));
    }
    let from_s = match p.get("from").filter(|v| !v.is_null()) {
        Some(v) => cursor_seconds(v, "from", cmd)?,
        None => 0.0,
    };
    let to_s = match p.get("to").filter(|v| !v.is_null()) {
        Some(v) => cursor_seconds(v, "to", cmd)?,
        None => f64::INFINITY,
    };
    if from_s > to_s {
        return Err(bad(cmd, "`from` must not be after `to`"));
    }
    let from_t = cursor_ticks(from_s);
    let to_t = if to_s.is_finite() { cursor_ticks(to_s) } else { i64::MAX };
    Ok((from_t, to_t))
}

fn cursor_kinds_filter(p: &Value, cmd: &str) -> Result<Option<Vec<String>>> {
    match p.get("kinds") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return Err(bad(cmd, "`kinds` must list at least one event kind"));
            }
            let mut kinds = Vec::with_capacity(items.len());
            for item in items {
                let kind = item.as_str().ok_or_else(|| bad(cmd, "`kinds` entries must be strings"))?;
                if !CURSOR_KINDS.contains(&kind) {
                    return Err(bad(cmd, format!("unknown cursor event kind `{kind}`; expected one of {CURSOR_KINDS:?}")));
                }
                kinds.push(kind.to_string());
            }
            Ok(Some(kinds))
        }
        Some(_) => Err(bad(cmd, "`kinds` must be an array of event kinds")),
    }
}

fn set_effect_param(e: &mut filmcraft_project::EffectInstance, id: &str, value: filmcraft_project::ParamValue) {
    if let Some(param) = e.param_mut(id) {
        param.value = value;
    } else {
        e.params.insert(id.to_string(), filmcraft_project::Param::new(value));
    }
}

fn cursor_track_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.cursor.track";
    let clip = resolve_cursor_clip(s, p, CMD)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad(CMD, "clip is not in the active timeline"))?;
    let e = it.effect("cursor_effects").ok_or_else(|| bad(CMD, "the clip has no Cursor Effects"))?;
    let (events, keys, zooms) = cursor_track_parts(e).ok_or_else(|| bad(CMD, "the clip's Cursor Effects data is damaged"))?;
    Ok(json!({
        "clip": clip.0,
        "start": it.start.0,
        "duration": it.duration.0,
        "events": events,
        "keys": keys,
        "zooms": zooms,
        "params": cursor_params_json(e),
    }))
}

fn cursor_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.cursor.remove";
    let clip = resolve_cursor_clip(s, p, CMD)?;
    let (from_t, to_t) = cursor_time_range(p, CMD)?;
    let kinds = cursor_kinds_filter(p, CMD)?;
    s.edit_sequence("Edit Cursor Track", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = it.effect_mut("cursor_effects").ok_or_else(|| bad(CMD, "the clip has no Cursor Effects"))?;
        let (events, keys, zooms) = cursor_track_parts(e).ok_or_else(|| bad(CMD, "the clip's Cursor Effects data is damaged"))?;
        let before = events.len() + keys.len() + zooms.len();
        let hit = |kind: &str, time: i64| time >= from_t && time <= to_t && kinds.as_ref().is_none_or(|ks| ks.iter().any(|k| k == kind));
        let events: Vec<CursorEvent> = events.into_iter().filter(|e| !hit(&e.kind, e.time)).collect();
        let keys: Vec<KeyEvent> = keys.into_iter().filter(|e| !hit("key", e.time)).collect();
        let zooms: Vec<ZoomEvent> = zooms.into_iter().filter(|e| !hit("zoom", e.time)).collect();
        let removed = before - (events.len() + keys.len() + zooms.len());
        if removed > 0 {
            e.cursor = Some(Box::new(filmcraft_project::CursorTrack::from_parts(&events, &keys, &zooms)));
            if zooms.is_empty() && matches!(e.param("zoom_mode").map(|p| &p.value), Some(filmcraft_project::ParamValue::Choice(4))) {
                set_effect_param(e, "zoom_mode", filmcraft_project::ParamValue::Choice(0));
            }
        }
        Ok(json!({
            "removed": removed,
            "events": events.len(),
            "keys": keys.len(),
            "zooms": zooms.len(),
        }))
    })
}

fn cursor_move_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.cursor.move";
    let clip = resolve_cursor_clip(s, p, CMD)?;
    let kind = p
        .get("kind")
        .and_then(Value::as_str)
        .filter(|k| CURSOR_KINDS.contains(k))
        .ok_or_else(|| bad(CMD, format!("`kind` must be one of {CURSOR_KINDS:?}")))?;
    let from_s = cursor_seconds(p.get("from").ok_or_else(|| bad(CMD, "need `from`"))?, "from", CMD)?;
    let to_s = cursor_seconds(p.get("to").ok_or_else(|| bad(CMD, "need `to`"))?, "to", CMD)?;
    let from_t = cursor_ticks(from_s);
    let to_t = cursor_ticks(to_s);
    s.edit_sequence("Move Cursor Event", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = it.effect_mut("cursor_effects").ok_or_else(|| bad(CMD, "the clip has no Cursor Effects"))?;
        let (mut events, mut keys, mut zooms) = cursor_track_parts(e).ok_or_else(|| bad(CMD, "the clip's Cursor Effects data is damaged"))?;
        let tolerance = filmcraft_time::TICKS_PER_SECOND / 25;
        let mut moved = false;
        let pick_nearest = |times: &[i64]| -> Option<usize> {
            times
                .iter()
                .enumerate()
                .filter_map(|(i, &t)| {
                    let d = (t - from_t).abs();
                    (d <= tolerance).then_some((d, i))
                })
                .min_by_key(|(d, _)| *d)
                .map(|(_, i)| i)
        };
        if kind == "key" {
            let times: Vec<i64> = keys.iter().map(|k| k.time).collect();
            if let Some(i) = pick_nearest(&times) {
                keys[i].time = to_t;
                moved = true;
            }
        } else if kind == "zoom" {
            let times: Vec<i64> = zooms.iter().map(|z| z.time).collect();
            if let Some(i) = pick_nearest(&times) {
                zooms[i].time = to_t;
                moved = true;
            }
        } else {
            let times: Vec<i64> = events.iter().filter(|ev| ev.kind == kind).map(|ev| ev.time).collect();
            if let Some(i) = pick_nearest(&times)
                && let Some(ev) = events.iter_mut().filter(|ev| ev.kind == kind).nth(i)
            {
                ev.time = to_t;
                moved = true;
            }
        }
        if moved {
            e.cursor = Some(Box::new(filmcraft_project::CursorTrack::from_parts(&events, &keys, &zooms)));
        }
        Ok(json!({"moved": moved, "kind": kind, "time": to_t}))
    })
}

fn cursor_smooth_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.cursor.smooth";
    let clip = resolve_cursor_clip(s, p, CMD)?;
    let amount = p
        .get("amount")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
        .ok_or_else(|| bad(CMD, "`amount` must be a number between 0 and 1"))?;
    s.edit_sequence("Change Effect Parameter", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = it.effect_mut("cursor_effects").ok_or_else(|| bad(CMD, "the clip has no Cursor Effects"))?;
        set_effect_param(e, "cursor_smoothing", filmcraft_project::ParamValue::Float(amount));
        Ok(json!({"cursor_smoothing": amount}))
    })
}

fn cursor_idle_hide_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.cursor.idleHide";
    let clip = resolve_cursor_clip(s, p, CMD)?;
    let seconds = p
        .get("seconds")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && (0.0..=10.0).contains(v))
        .ok_or_else(|| bad(CMD, "`seconds` must be a number between 0 and 10"))?;
    s.edit_sequence("Change Effect Parameter", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = it.effect_mut("cursor_effects").ok_or_else(|| bad(CMD, "the clip has no Cursor Effects"))?;
        set_effect_param(e, "cursor_idle_hide", filmcraft_project::ParamValue::Float(seconds));
        Ok(json!({"cursor_idle_hide": seconds}))
    })
}

fn cursor_zoom_add_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.cursor.zoom.add";
    let clip = resolve_cursor_clip(s, p, CMD)?;
    let at_s = cursor_seconds(p.get("at").ok_or_else(|| bad(CMD, "need `at`"))?, "at", CMD)?;
    let axis = |key: &str| -> Result<f32> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(0.5),
            Some(v) => {
                v.as_f64().filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 1.0) as f32).ok_or_else(|| bad(CMD, format!("`{key}` must be a finite number")))
            }
        }
    };
    let x = axis("x")?;
    let y = axis("y")?;
    s.edit_sequence("Add Cursor Zoom", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = it.effect_mut("cursor_effects").ok_or_else(|| bad(CMD, "the clip has no Cursor Effects"))?;
        let (events, keys, mut zooms) = cursor_track_parts(e).ok_or_else(|| bad(CMD, "the clip's Cursor Effects data is damaged"))?;
        let default_factor = e.f64_at("zoom_factor", Tick::ZERO);
        let default_duration = e.f64_at("zoom_duration", Tick::ZERO);
        let factor = match p.get("factor").filter(|v| !v.is_null()) {
            Some(v) => v.as_f64().filter(|n| n.is_finite() && (1.0..=4.0).contains(n)).ok_or_else(|| bad(CMD, "`factor` must be between 1 and 4"))? as f32,
            None => default_factor.clamp(1.0, 4.0) as f32,
        };
        let duration = match p.get("duration").filter(|v| !v.is_null()) {
            Some(v) => {
                v.as_f64().filter(|n| n.is_finite() && (0.1..=5.0).contains(n)).ok_or_else(|| bad(CMD, "`duration` must be between 0.1 and 5 seconds"))? as f32
            }
            None => default_duration.clamp(0.1, 5.0) as f32,
        };
        let time = cursor_ticks(at_s);
        zooms.push(ZoomEvent { time, x, y, factor, duration });
        zooms.sort_by_key(|z| z.time);
        e.cursor = Some(Box::new(filmcraft_project::CursorTrack::from_parts(&events, &keys, &zooms)));
        set_effect_param(e, "zoom_mode", filmcraft_project::ParamValue::Choice(4));
        Ok(json!({
            "added": {"time": time, "x": x, "y": y, "factor": factor, "duration": duration},
            "zooms": zooms.len(),
            "zoom_mode": "manual",
        }))
    })
}

fn cursor_zoom_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.cursor.zoom.remove";
    let clip = resolve_cursor_clip(s, p, CMD)?;
    let at_s = cursor_seconds(p.get("at").ok_or_else(|| bad(CMD, "need `at`"))?, "at", CMD)?;
    let at = cursor_ticks(at_s);
    s.edit_sequence("Remove Cursor Zoom", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        let e = it.effect_mut("cursor_effects").ok_or_else(|| bad(CMD, "the clip has no Cursor Effects"))?;
        let (events, keys, mut zooms) = cursor_track_parts(e).ok_or_else(|| bad(CMD, "the clip's Cursor Effects data is damaged"))?;
        let tolerance = filmcraft_time::TICKS_PER_SECOND / 20;
        let Some((idx, _)) = zooms
            .iter()
            .enumerate()
            .filter_map(|(i, z)| {
                let d = (z.time - at).abs();
                (d <= tolerance).then_some((i, d))
            })
            .min_by_key(|(_, d)| *d)
        else {
            return Err(bad(CMD, "no manual zoom near `at`"));
        };
        zooms.remove(idx);
        e.cursor = Some(Box::new(filmcraft_project::CursorTrack::from_parts(&events, &keys, &zooms)));
        if zooms.is_empty() {
            set_effect_param(e, "zoom_mode", filmcraft_project::ParamValue::Choice(0));
        }
        Ok(json!({"removed": true, "zooms": zooms.len()}))
    })
}

const MAX_CAPTURE_LAYOUTS: usize = 32;

fn layouts_json(s: &Session) -> Value {
    let mut list: Vec<CaptureLayout> = builtin_layouts();
    list.extend(s.prefs.capture.layouts.iter().filter_map(|l| l.clone().checked().ok()));
    json!({"layouts": list})
}

fn layouts_cmd(s: &mut Session, _p: &Value) -> Result<Value> {
    Ok(layouts_json(s))
}

fn layout_id_p(p: &Value, cmd: &str) -> Result<String> {
    match p.get("layout").or_else(|| p.get("id")) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        Some(Value::Number(n)) if n.as_u64().is_some() => Ok(format!("user:{}", n.as_u64().unwrap_or(0))),
        _ => Err(bad(cmd, "need `layout` (a layout id or name)")),
    }
}

fn find_layout(s: &Session, wanted: &str, cmd: &str) -> Result<CaptureLayout> {
    let mut list: Vec<CaptureLayout> = builtin_layouts();
    list.extend(s.prefs.capture.layouts.iter().filter_map(|l| l.clone().checked().ok()));
    list.into_iter()
        .find(|l| l.id.eq_ignore_ascii_case(wanted) || l.name.eq_ignore_ascii_case(wanted))
        .ok_or_else(|| bad(cmd, format!("no capture layout `{wanted}`")))
}

/// The rectangle a clip's Motion placement (and Capture Frame radius) describes on the canvas.
fn layout_rect_of(item: &filmcraft_project::TrackItem, w: u32, h: u32) -> LayoutRect {
    let motion = item.effect("motion");
    let scale = motion.and_then(|e| e.param("scale")).and_then(|p| p.value.as_f64()).map(|s| (s / 100.0).clamp(0.02, 1.0) as f32).unwrap_or(1.0);
    let pos = motion
        .and_then(|e| e.param("position"))
        .map(|p| p.vec2_at(Tick::ZERO))
        .unwrap_or_else(|| filmcraft_geom::Vec2::new(f64::from(w) * 0.5, f64::from(h) * 0.5));
    let radius =
        item.effect("capture_frame").and_then(|e| e.param("radius")).and_then(|p| p.value.as_f64()).map(|r| (r / f64::from(h.max(1))) as f32).unwrap_or(0.0);
    LayoutRect {
        x: ((pos.x as f32 / w.max(1) as f32) - scale * 0.5).clamp(0.0, 1.0 - scale),
        y: ((pos.y as f32 / h.max(1) as f32) - scale * 0.5).clamp(0.0, 1.0 - scale),
        width: scale,
        height: scale,
        radius: radius.clamp(0.0, 0.25),
    }
}

fn layout_save_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.layout.save";
    if s.capture.recording() {
        return Err(bad(CMD, "capture layouts cannot be changed while a capture is recording"));
    }
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(CMD, "need `name`"))?;
    if name.len() > 120 || name.chars().any(|c| c.is_control()) {
        return Err(bad(CMD, "layout name must be 1..=120 printable characters"));
    }
    let seq_id =
        s.state.active_sequence.or_else(|| s.capture.last.as_ref().and_then(|t| t.sequence.map(filmcraft_project::ItemId))).ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let (w, h) = (seq.settings.width, seq.settings.height);
    let screen_track = seq.video_tracks.iter().find(|t| t.name.to_lowercase().contains("screen")).or_else(|| seq.video_tracks.first());
    let screen = screen_track.and_then(|t| t.items.first()).map(|it| layout_rect_of(it, w, h)).unwrap_or_default();
    let camera_track = seq.video_tracks.iter().find(|t| t.name.to_lowercase().contains("camera"));
    let camera = camera_track.and_then(|t| t.items.first().filter(|it| it.enabled)).map(|it| layout_rect_of(it, w, h));
    let mut user = s.prefs.capture.layouts.clone();
    let existing = user.iter().position(|l| l.name.eq_ignore_ascii_case(name));
    if existing.is_none() && user.len() >= MAX_CAPTURE_LAYOUTS {
        return Err(bad(CMD, format!("capture layouts are limited to {MAX_CAPTURE_LAYOUTS}")));
    }
    let id = match existing {
        Some(i) => user[i].id.clone(),
        None => {
            let n = user.iter().filter_map(|l| l.id.strip_prefix("user:").and_then(|s| s.parse::<u64>().ok())).max().unwrap_or(0) + 1;
            format!("user:{n}")
        }
    };
    let layout =
        CaptureLayout { id: id.clone(), name: name.to_string(), width: Some(w), height: Some(h), screen, camera, built_in: false, ..Default::default() }
            .checked()
            .map_err(|e| bad(CMD, e))?;
    let mut saved = layout.clone();
    saved.built_in = false;
    match existing {
        Some(i) => user[i] = saved.clone(),
        None => user.push(saved.clone()),
    }
    let mut all = s.prefs.clone();
    all.capture.layouts = user;
    s.set_prefs(all).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
    Ok(json!({"layout": saved, "layouts": layouts_json(s)["layouts"]}))
}

fn layout_remove_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.layout.remove";
    if s.capture.recording() {
        return Err(bad(CMD, "capture layouts cannot be changed while a capture is recording"));
    }
    let id = layout_id_p(p, CMD)?;
    let before = s.prefs.capture.layouts.len();
    let user: Vec<CaptureLayout> = s.prefs.capture.layouts.iter().filter(|l| l.id != id).cloned().collect();
    if user.len() == before {
        if builtin_layouts().iter().any(|l| l.id == id) {
            return Err(bad(CMD, "built-in capture layouts cannot be removed"));
        }
        return Err(bad(CMD, format!("no user capture layout `{id}`")));
    }
    let mut all = s.prefs.clone();
    all.capture.layouts = user;
    s.set_prefs(all).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
    Ok(json!({"removed": true, "layouts": layouts_json(s)["layouts"]}))
}

fn ensure_motion(item: &mut filmcraft_project::TrackItem) -> std::result::Result<&mut filmcraft_project::EffectInstance, String> {
    if !item.effects.iter().any(|e| e.effect == "motion") {
        let mut inst = filmcraft_project::find_effect("motion").ok_or_else(|| "Motion effect definition missing".to_string())?.instance();
        inst.effect = "motion".into();
        item.effects.insert(0, inst);
    }
    item.effects.iter_mut().find(|e| e.effect == "motion").ok_or_else(|| "Motion effect missing".to_string())
}

fn apply_layout_effects(
    item: &mut filmcraft_project::TrackItem,
    rect: LayoutRect,
    seq_w: u32,
    seq_h: u32,
    background: [u8; 4],
) -> std::result::Result<(), String> {
    let w = f64::from(seq_w.max(2));
    let h = f64::from(seq_h.max(2));
    let x = (f64::from(rect.x) + f64::from(rect.width) * 0.5) * w;
    let y = (f64::from(rect.y) + f64::from(rect.height) * 0.5) * h;
    let motion = ensure_motion(item)?;
    if let Some(p) = motion.param_mut("position") {
        p.value = filmcraft_project::ParamValue::Vec2(filmcraft_geom::Vec2::new(x, y));
        p.keyframes.clear();
    }
    if let Some(p) = motion.param_mut("scale") {
        p.value = filmcraft_project::ParamValue::Float(f64::from(rect.width) * 100.0);
        p.keyframes.clear();
    }
    if let Some(p) = motion.param_mut("scale_width") {
        p.value = filmcraft_project::ParamValue::Float(f64::from(rect.width) * 100.0);
    }
    let radius_px = f64::from(rect.radius) * h;
    if radius_px > 0.01 {
        if !item.effects.iter().any(|e| e.effect == "capture_frame") {
            let mut inst = filmcraft_project::find_effect("capture_frame").ok_or_else(|| "Capture Frame definition missing".to_string())?.instance();
            inst.effect = "capture_frame".into();
            item.effects.push(inst);
        }
        if let Some(e) = item.effects.iter_mut().find(|e| e.effect == "capture_frame") {
            if let Some(p) = e.param_mut("radius") {
                p.value = filmcraft_project::ParamValue::Float(radius_px);
            }
            if let Some(p) = e.param_mut("background") {
                let a = f32::from(background[3]) / 255.0;
                p.value = filmcraft_project::ParamValue::Color([
                    f32::from(background[0]) / 255.0,
                    f32::from(background[1]) / 255.0,
                    f32::from(background[2]) / 255.0,
                    a,
                ]);
            }
        }
    }
    Ok(())
}

fn layout_apply_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.layout.apply";
    let wanted = layout_id_p(p, CMD)?;
    let layout = find_layout(s, &wanted, CMD)?;
    let seq_id = match u64_p(p, "sequence") {
        Some(id) => filmcraft_project::ItemId(id),
        None => s.state.active_sequence.ok_or(EngineError::NoSequence)?,
    };
    if s.project.sequence(seq_id).is_none() {
        return Err(bad(CMD, "no such sequence"));
    }
    let (width, height, screen, camera, background) = (layout.width, layout.height, layout.screen, layout.camera, layout.background);
    let applied = s.edit("Apply Capture Layout", |pr, _| -> Result<Value> {
        let q = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        let old_size = (q.settings.width, q.settings.height);
        if let (Some(w), Some(h)) = (width, height) {
            q.settings.width = w;
            q.settings.height = h;
            q.settings.preset = format!("{w}x{h}");
            let scaled = filmcraft_edit::frame_size::scale_motion(q, old_size, (w, h));
            let _ = scaled;
        }
        q.settings.validate().map_err(|e| bad(CMD, e))?;
        let (sw, sh) = (q.settings.width, q.settings.height);
        let screen_idx = q.video_tracks.iter().position(|t| t.name.to_lowercase().contains("screen")).or_else(|| (!q.video_tracks.is_empty()).then_some(0));
        if let Some(idx) = screen_idx {
            for item in &mut q.video_tracks[idx].items {
                item.enabled = true;
                apply_layout_effects(item, screen, sw, sh, background).map_err(EngineError::Other)?;
            }
        }
        let camera_idx = q.video_tracks.iter().position(|t| t.name.to_lowercase().contains("camera"));
        if let Some(idx) = camera_idx {
            for item in &mut q.video_tracks[idx].items {
                match camera {
                    Some(rect) => {
                        item.enabled = true;
                        apply_layout_effects(item, rect, sw, sh, background).map_err(EngineError::Other)?;
                    }
                    None => item.enabled = false,
                }
            }
        }
        q.check().map_err(EngineError::Other)?;
        Ok(json!({
            "layout": layout.id,
            "name": layout.name,
            "sequence": seq_id.0,
            "width": sw,
            "height": sh,
            "camera": camera.is_some(),
        }))
    })?;
    Ok(applied)
}

fn sanitize_file_stem(name: &str) -> String {
    let cleaned: String = name.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() { "Capture".into() } else { trimmed }
}

fn capture_output_path(s: &Session, base: &str, ext: &str) -> String {
    let dir = crate::export_tools::configured_export_dir(s)
        .or_else(|| s.capture.last.as_ref().and_then(|t| std::path::Path::new(&t.path).parent().map(std::path::Path::to_path_buf)))
        .or_else(|| s.path.as_deref().and_then(|p| std::path::Path::new(p).parent().map(std::path::Path::to_path_buf)))
        .unwrap_or_default();
    let base = sanitize_file_stem(base);
    (1..=9999)
        .map(|n| if n == 1 { dir.join(format!("{base}.{ext}")) } else { dir.join(format!("{base} {n}.{ext}")) }.to_string_lossy().into_owned())
        .find(|p| s.services.file_size(p).is_err())
        .unwrap_or_else(|| dir.join(format!("{base}.{ext}")).to_string_lossy().into_owned())
}

/// `capture.exportGif`: export a bounded range of the capture clip's sequence to an animated GIF
/// using the normal export pipeline (one export job; progress and cancellation through `jobs.*`).
fn export_gif_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.exportGif";
    let clip = take_clip_id(s, p, CMD)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let (clip_start, clip_duration, seq_w, seq_h) = {
        let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
        let (_, it) = seq.find_item(clip).ok_or_else(|| bad(CMD, "clip is not in the active timeline"))?;
        (it.start, it.duration, seq.settings.width, seq.settings.height)
    };
    let clip_secs = clip_duration.seconds();
    let in_s = match p.get("inSeconds").filter(|v| !v.is_null()) {
        Some(v) => v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad(CMD, "`inSeconds` must be a finite number"))?,
        None => 0.0,
    };
    let out_s = match p.get("outSeconds").filter(|v| !v.is_null()) {
        Some(v) => v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad(CMD, "`outSeconds` must be a finite number"))?,
        None => clip_secs,
    };
    if in_s < 0.0 || out_s <= in_s || in_s >= clip_secs {
        return Err(bad(CMD, format!("range must satisfy 0 <= inSeconds < outSeconds <= {clip_secs:.3}")));
    }
    let out_s = out_s.min(clip_secs);
    if out_s - in_s > 120.0 {
        return Err(bad(CMD, "GIF range is limited to 120 seconds; trim the range or use the full export"));
    }
    let fps = match p.get("fps").filter(|v| !v.is_null()) {
        Some(v) => v.as_f64().filter(|n| n.is_finite() && *n >= 1.0 && *n <= 50.0).ok_or_else(|| bad(CMD, "`fps` must be between 1 and 50"))?,
        None => 15.0,
    };
    let width = match p.get("width").filter(|v| !v.is_null()) {
        Some(v) => v.as_u64().filter(|n| (16..=3840).contains(n)).ok_or_else(|| bad(CMD, "`width` must be an integer between 16 and 3840"))? as u32,
        None => 640u32,
    };
    let width = (width & !1).max(16);
    let height = match p.get("height").filter(|v| !v.is_null()) {
        Some(v) => v.as_u64().filter(|n| (16..=2160).contains(n)).ok_or_else(|| bad(CMD, "`height` must be an integer between 16 and 2160"))? as u32,
        None => ((u64::from(width) * u64::from(seq_h.max(1)) / u64::from(seq_w.max(1))).max(16) as u32) & !1,
    };
    let height = (height & !1).max(16);
    let path = match p.get("path").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()) {
        Some(path) => crate::export_tools::expand_home(path),
        None => capture_output_path(s, "Capture", "gif"),
    };
    if let Some(parent) = std::path::Path::new(&path).parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    let start_secs = clip_start.seconds() + in_s;
    let end_secs = clip_start.seconds() + out_s;
    let mut params = json!({
        "sequence": seq_id.0,
        "path": path,
        "format": "gif",
        "width": width,
        "height": height,
        "fps": fps,
        "range": "custom",
        "startSeconds": start_secs,
        "endSeconds": end_secs,
    });
    if let Some(wait) = bool_p(p, "wait") {
        params["wait"] = json!(wait);
    }
    let out = s.execute("file.exportMedia", params)?;
    Ok(json!({
        "job": out["job"],
        "path": out["path"],
        "poll": out.get("poll"),
        "cancel": out.get("cancel"),
        "width": width,
        "height": height,
        "fps": fps,
        "clip": clip.0,
        "range": {"startSeconds": start_secs, "endSeconds": end_secs, "seconds": end_secs - start_secs},
    }))
}

/// `capture.thumbnail`: render a still of the capture clip at a clip-local time, write PNG/JPEG
/// and optionally set the take media's poster frame.
fn thumbnail_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.thumbnail";
    let clip = take_clip_id(s, p, CMD)?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad(CMD, "clip is not in the active timeline"))?;
    let clip_start = it.start;
    let clip_duration = it.duration;
    let media_item = it.item;
    let source_in = it.source_in;
    let media_secs = clip_duration.seconds();
    let time_s = match p.get("timeSeconds").filter(|v| !v.is_null()) {
        Some(v) => v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| bad(CMD, "`timeSeconds` must be a finite number"))?,
        None => media_secs * 0.1,
    };
    let local = Tick::from_seconds_f64(time_s.clamp(0.0, (media_secs - 0.001).max(0.0)));
    let at = (clip_start + local).clamp(clip_start, (clip_start + clip_duration - Tick(1)).max(clip_start));
    let format = match p.get("format").and_then(Value::as_str) {
        None | Some("png") => "png",
        Some("jpeg") | Some("jpg") => "jpg",
        Some(other) => return Err(bad(CMD, format!("`format` must be png or jpeg (not `{other}`)"))),
    };
    let width_cap = match p.get("width").filter(|v| !v.is_null()) {
        Some(v) => v.as_u64().filter(|n| (16..=3840).contains(n)).ok_or_else(|| bad(CMD, "`width` must be an integer between 16 and 3840"))? as u32,
        None => 0,
    };
    let path = match p.get("path").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()) {
        Some(path) => crate::export_tools::expand_home(path),
        None => {
            let stem = s.project.item(media_item).map(|i| i.name.clone()).unwrap_or_else(|| "Capture".into());
            let stem = std::path::Path::new(&stem).file_stem().and_then(|s| s.to_str()).unwrap_or("Capture").to_string();
            capture_output_path(s, &stem, format)
        }
    };
    let scale = if width_cap > 0 { (f32::from(width_cap as u16).max(16.0) / seq.settings.width.max(1) as f32).clamp(0.02, 1.0) } else { 1.0 };
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let opts = filmcraft_render::RenderOptions { scale, captions: true, ..Default::default() };
    let img = filmcraft_render::render_sequence(&s.project, seq_id, at, opts, &provider);
    let (w, h) = (img.w as u32, img.h as u32);
    if w == 0 || h == 0 {
        return Err(bad(CMD, "cannot render the capture frame"));
    }
    let still = filmcraft_export::still::StillFormat::parse(format).map_err(|e| bad(CMD, e.to_string()))?;
    let bytes = filmcraft_export::still::encode(&img, still, 8).map_err(|e| EngineError::Other(e.to_string()))?;
    if let Some(parent) = std::path::Path::new(&path).parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    s.services.write_file(&path, &bytes).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let mut out = json!({"path": path, "width": w, "height": h, "format": format, "clip": clip.0, "seconds": local.seconds()});
    if bool_p(p, "setAsPoster").unwrap_or(false) {
        let media_t = source_in + local;
        s.execute("clip.setPosterFrame", json!({"item": media_item.0, "time": media_t.0}))?;
        out["setAsPoster"] = json!(true);
    }
    Ok(out)
}

fn camera_matte_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "capture.camera.matte";
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let clip = if let Some(c) = u64_p(p, "clip") {
        filmcraft_project::ClipId(c)
    } else if let Some(&c) = s.state.selection.first() {
        c
    } else {
        let seq = s.project.sequence(seq_id).ok_or(EngineError::NoSequence)?;
        seq.video_tracks
            .iter()
            .find(|t| t.name.to_lowercase().contains("camera"))
            .and_then(|t| t.items.first().map(|i| i.id))
            .or_else(|| seq.video_tracks.first().and_then(|t| t.items.first().map(|i| i.id)))
            .ok_or_else(|| bad(CMD, "select a camera clip (or pass `clip`)"))?
    };
    let mode = match p.get("mode").and_then(Value::as_str) {
        Some("blur") => 0u32,
        Some("remove") => 1,
        Some("keep") => 2,
        Some(_) => return Err(bad(CMD, "`mode` must be `blur`, `remove` or `keep`")),
        None => 0,
    };
    let color = match p.get("color") {
        Some(v) => {
            let arr = v.as_array().filter(|a| a.len() == 4).ok_or_else(|| bad(CMD, "`color` must be [r,g,b,a]"))?;
            let mut out = [0.0f32; 4];
            for (i, x) in arr.iter().enumerate() {
                out[i] = x
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .map(|n| n.clamp(0.0, 1.0) as f32)
                    .ok_or_else(|| bad(CMD, "`color` components must be finite numbers"))?;
            }
            Some(out)
        }
        None => None,
    };
    let blur = p.get("blur").and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 100.0));
    let feather = p.get("feather").and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 50.0));
    let shrink = p.get("shrink").and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n.clamp(-20.0, 20.0));
    let out = s.edit_sequence("Camera Background", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or_else(|| bad(CMD, "the clip is no longer in the timeline"))?;
        if !it.effects.iter().any(|e| e.effect == "camera_background") {
            let mut inst = filmcraft_project::find_effect("camera_background").ok_or_else(|| bad(CMD, "Camera Background definition missing"))?.instance();
            inst.effect = "camera_background".into();
            it.effects.push(inst);
        }
        let e = it.effects.iter_mut().find(|e| e.effect == "camera_background").ok_or_else(|| bad(CMD, "camera_background missing"))?;
        if let Some(par) = e.param_mut("mode") {
            par.value = filmcraft_project::ParamValue::Choice(mode);
        }
        if let Some(c) = color
            && let Some(par) = e.param_mut("background_color")
        {
            par.value = filmcraft_project::ParamValue::Color(c);
        }
        if let Some(v) = blur
            && let Some(par) = e.param_mut("blur_strength")
        {
            par.value = filmcraft_project::ParamValue::Float(v);
        }
        if let Some(v) = feather
            && let Some(par) = e.param_mut("edge_feather")
        {
            par.value = filmcraft_project::ParamValue::Float(v);
        }
        if let Some(v) = shrink
            && let Some(par) = e.param_mut("shrink")
        {
            par.value = filmcraft_project::ParamValue::Float(v);
        }
        let index = it.effects.iter().position(|e| e.effect == "camera_background").unwrap_or(0);
        Ok(json!({"clip": clip.0, "index": index, "mode": mode}))
    })?;
    Ok(out)
}

fn assist_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let next = apply_settings(&s.capture.settings, p)?.checked();
    s.capture.settings = next.clone();
    let seq_id = s
        .state
        .active_sequence
        .or_else(|| s.capture.last.as_ref().and_then(|t| t.sequence.map(filmcraft_project::ItemId)))
        .ok_or_else(|| bad("capture.assist", "no capture sequence is open"))?;
    let out = run_assisted_edit(s, seq_id, &next)?;
    Ok(json!({"sequence": seq_id.0, "assisted": out}))
}

fn spec(
    id: &'static str,
    label: &'static str,
    params: &'static str,
    enabled: fn(&Session) -> std::result::Result<(), String>,
    run: fn(&mut Session, &Value) -> Result<Value>,
    journal: bool,
) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled, run, journal, named: crate::commands::NamedKeys::NONE }
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        spec("capture.sources", "Capture Sources", "{}", always, sources_cmd, false),
        spec("capture.scenes", "Capture Scenes", r#"{"scenes":[scene]?,"activeScene":n|null?}"#, always, scenes_cmd, true),
        spec("capture.scene.activate", "Activate Capture Scene", r#"{"scene":n?,"delta":n?}"#, always, scene_activate_cmd, true),
        spec(
            "capture.settings",
            "Capture Settings",
            r#"{"source":str?,"width":n?,"height":n?,"fps":n?,"quality":n?,"autoSequence":bool?,"targetSequence":n|null?,"targetTrack":n|null?,"region":{x,y,width,height}?,"microphone":str?,"systemAudio":bool?,"micGain":n?,"systemGain":n?,"countdownSeconds":n?,"countdownSound":bool?,"cursorVisible":bool?,"cursorScale":n?,"clickHighlight":bool?,"zoomMode":"off"|"click"|"follow"|"action"?,"zoomFactor":n?,"zoomDuration":n?,"zoomActionKeys":bool?,"cursorSmoothing":n?,"cursorIdleHide":n?,"keystrokeCallouts":bool?,"keystrokeStyle":n?,"keystrokePosition":n?,"keystrokeSize":n?,"keystrokeOpacity":n?,"keystrokeShortcutsOnly":bool?,"camera":bool?,"cameraDevice":str?,"cameraWidth":n?,"cameraHeight":n?,"cameraQuality":n?,"cameraSize":n?,"cameraCorner":"topRight"|"topLeft"|"bottomRight"|"bottomLeft"?,"cameraMatte":"off"|"blur"|"remove"?,"cameraMatteBackground":[r,g,b,a]?,"cameraMatteBlur":n?,"cameraMatteFeather":n?,"segmentSeconds":n?,"codec":"auto"|"mjpeg"|"h264"|"hevc"?,"hardwareEncoding":bool?,"gpuCompositing":bool?,"bitrateKbps":n?}"#,
            always,
            settings_cmd,
            true,
        ),
        spec(
            "capture.start",
            "Start Screen Capture",
            r#"{"source":str?,"width":n?,"height":n?,"fps":n?,"quality":n?,"autoSequence":bool?,"targetSequence":n|null?,"targetTrack":n|null?,"region":{x,y,width,height}?,"microphone":str?,"systemAudio":bool?,"micGain":n?,"systemGain":n?,"countdownSeconds":n?,"countdownSound":bool?,"cursorVisible":bool?,"cursorScale":n?,"clickHighlight":bool?,"zoomMode":"off"|"click"|"follow"|"action"?,"zoomFactor":n?,"zoomDuration":n?,"zoomActionKeys":bool?,"cursorSmoothing":n?,"cursorIdleHide":n?,"keystrokeCallouts":bool?,"keystrokeStyle":n?,"keystrokePosition":n?,"keystrokeSize":n?,"keystrokeOpacity":n?,"keystrokeShortcutsOnly":bool?,"camera":bool?,"cameraDevice":str?,"cameraWidth":n?,"cameraHeight":n?,"cameraQuality":n?,"cameraSize":n?,"cameraCorner":"topRight"|"topLeft"|"bottomRight"|"bottomLeft"?,"cameraMatte":"off"|"blur"|"remove"?,"cameraMatteBackground":[r,g,b,a]?,"cameraMatteBlur":n?,"cameraMatteFeather":n?,"segmentSeconds":n?,"codec":"auto"|"mjpeg"|"h264"|"hevc"?,"hardwareEncoding":bool?,"gpuCompositing":bool?,"bitrateKbps":n?,"dir":str?}"#,
            can_start,
            start,
            true,
        ),
        spec("capture.pause", "Pause Screen Capture", "{}", is_paused, pause, true),
        spec("capture.resume", "Resume Screen Capture", "{}", is_running, resume, true),
        spec("capture.stop", "Stop Screen Capture", r#"{"discard":bool?}"#, can_stop, stop, true),
        spec("capture.status", "Capture Status", "{}", always, status_cmd, false),
        spec(
            "capture.shortcuts",
            "Capture Shortcuts",
            r#"{"start":str?,"pauseResume":str?,"stop":str?,"discard":str?,"nextScene":str?,"previousScene":str?,"marker":str?}"#,
            always,
            shortcuts_cmd,
            true,
        ),
        spec("capture.shortcuts.get", "Get Capture Shortcuts", "{}", always, shortcuts_get, false),
        spec(
            "capture.panel",
            "Capture Panel Layout",
            r#"{"leftWidth":n?,"inspectorWidth":n?,"leftCollapsed":bool?,"inspectorCollapsed":bool?}"#,
            always,
            panel_cmd,
            true,
        ),
        spec("capture.recoveries", "List Interrupted Captures", r#"{"dir":str?}"#, always, recoveries_cmd, false),
        spec("capture.recovery.inspect", "Inspect Interrupted Capture", r#"{"manifest":str}"#, always, recovery_inspect_cmd, false),
        spec(
            "capture.recover",
            "Recover Interrupted Capture",
            r#"{"manifest":str,"discard":bool?,"segments":[n]?,"partial":bool?}"#,
            always,
            recover_cmd,
            true,
        ),
        spec(
            "sequence.detectPauses",
            "Detect Pauses",
            r#"{"minSeconds":f?,"keepSeconds":f?,"motionThreshold":f?,"audioThresholdDb":f?}"#,
            always,
            detect_pauses_cmd,
            false,
        ),
        spec(
            "sequence.removePauses",
            "Remove Pauses",
            r#"{"minSeconds":f?,"keepSeconds":f?,"motionThreshold":f?,"audioThresholdDb":f?}"#,
            always,
            remove_pauses_cmd,
            true,
        ),
        spec("sequence.detectSilence", "Detect Silence", r#"{"minSeconds":f?,"thresholdDb":f?,"keepSeconds":f?}"#, always, detect_silence_cmd, false),
        spec("sequence.removeSilence", "Remove Silence", r#"{"minSeconds":f?,"thresholdDb":f?,"keepSeconds":f?}"#, always, remove_silence_cmd, true),
        spec(
            "capture.assist",
            "Assisted Capture Edit",
            r#"{"assistCutSilences":bool?,"assistSilenceSeconds":f?,"assistCutPauses":bool?,"assistPauseSeconds":f?,"assistCaptions":bool?,"assistCaptionStyle":str?,"assistHighlightColor":str?,"assistVertical":bool?,"assistVerticalWidth":n?,"assistVerticalHeight":n?,"assistChapters":bool?,"assistDenoise":bool?,"assistDenoiseAmount":f?,"assistDenoiseOn":"microphone"|"system"|"both"?,"assistNormalize":bool?}"#,
            always,
            assist_cmd,
            true,
        ),
        spec("capture.vertical", "Make Vertical Capture", r#"{"width":n?,"height":n?}"#, always, vertical_cmd, true),
        spec(
            "capture.exportGif",
            "Export Capture GIF",
            r#"{"clip":id?,"inSeconds":f?,"outSeconds":f?,"fps":f?,"width":n?,"height":n?,"path":str?,"wait":bool?}"#,
            always,
            export_gif_cmd,
            true,
        ),
        spec(
            "capture.thumbnail",
            "Save Capture Thumbnail",
            r#"{"clip":id?,"timeSeconds":f?,"path":str?,"width":n?,"format":"png"|"jpeg"?,"setAsPoster":bool?}"#,
            always,
            thumbnail_cmd,
            true,
        ),
        spec(
            "capture.camera.matte",
            "Apply Camera Background",
            r#"{"clip":id?,"mode":"blur"|"remove"|"keep"?,"color":[r,g,b,a]?,"blur":f?,"feather":f?,"shrink":f?}"#,
            always,
            camera_matte_cmd,
            true,
        ),
        spec("capture.layouts", "Capture Layouts", "{}", always, layouts_cmd, false),
        spec("capture.layout.save", "Save Capture Layout", r#"{"name":str}"#, always, layout_save_cmd, true),
        spec("capture.layout.apply", "Apply Capture Layout", r#"{"layout":str|n?,"id":str?,"sequence":id?}"#, always, layout_apply_cmd, true),
        spec("capture.layout.remove", "Remove Capture Layout", r#"{"id":str}"#, always, layout_remove_cmd, true),
        spec("capture.audio.duckMusic", "Duck Music Under Capture", r#"{"clip":id?}"#, always, duck_music_cmd, true),
        spec(
            "capture.audio.cleanup",
            "Clean Up Capture Audio",
            r#"{"clip":id?,"clips":[id]?,"denoise":bool|n?,"amount":f?,"normalize":bool?,"on":"microphone"|"system"|"both"?,"target":f?}"#,
            always,
            audio_cleanup_cmd,
            true,
        ),
        spec("capture.annotation.list", "List Capture Annotations", r#"{"clip":id?}"#, always, annotation_list_cmd, false),
        spec(
            "capture.annotation.add",
            "Add Capture Annotation",
            r#"{"clip":id?,"kind":"arrow"|"box"|"ellipse"|"text"|"step","x":f?,"y":f?,"width":f?,"height":f?,"start":f?,"duration":f?,"fade":f?,"text":str?,"color":[r,g,b,a]?,"thickness":f?,"fontSize":f?}"#,
            always,
            annotation_add_cmd,
            true,
        ),
        spec(
            "capture.annotation.set",
            "Edit Capture Annotation",
            r#"{"clip":id?,"id":n,"kind":str?,"x":f?,"y":f?,"width":f?,"height":f?,"start":f?,"duration":f?,"fade":f?,"text":str?,"color":[r,g,b,a]?,"thickness":f?,"fontSize":f?}"#,
            always,
            annotation_set_cmd,
            true,
        ),
        spec("capture.annotation.remove", "Remove Capture Annotation", r#"{"clip":id?,"id":n}"#, always, annotation_remove_cmd, true),
        spec("capture.overlay.list", "List Capture Overlays", r#"{"clip":id?}"#, always, overlay_list_cmd, false),
        spec("capture.overlay.add", "Add Capture Overlay", r#"{"clip":id?,"kind":"privacy"|"spotlight"}"#, always, overlay_add_cmd, true),
        spec(
            "capture.overlay.set",
            "Edit Capture Overlay",
            r#"{"clip":id?,"effect":n,"x":f?,"y":f?,"width":f?,"height":f?,"feather":f?,"opacity":f?,"dim":f?,"strength":f?,"style":0|1?,"shape":0|1?}"#,
            always,
            overlay_set_cmd,
            true,
        ),
        spec("capture.overlay.remove", "Remove Capture Overlay", r#"{"clip":id?,"effect":n}"#, always, overlay_remove_cmd, true),
        spec("capture.take.trim", "Trim Capture", r#"{"clip":id?,"inSeconds":f?,"outSeconds":f?,"ripple":bool?}"#, always, take_trim_cmd, true),
        spec("capture.marker", "Mark Recording", r#"{"label":str?}"#, always, marker_cmd, false),
        spec("capture.presets", "Capture Presets", "{}", always, presets_cmd, false),
        spec("capture.preset.save", "Save Capture Preset", r#"{"name":str,"id":n?}"#, always, preset_save_cmd, true),
        spec("capture.preset.apply", "Apply Capture Preset", r#"{"id":n?,"preset":n?}"#, always, preset_apply_cmd, true),
        spec("capture.preset.remove", "Remove Capture Preset", r#"{"id":n}"#, always, preset_remove_cmd, true),
        spec("capture.cursor.track", "Read Cursor Track", r#"{"clip":id?}"#, always, cursor_track_cmd, false),
        spec(
            "capture.cursor.remove",
            "Remove Cursor Events",
            r#"{"clip":id?,"from":f?,"to":f?,"at":f?,"kinds":["move"|"down"|"up"|"drag"|"key"|"zoom"]?}"#,
            always,
            cursor_remove_cmd,
            true,
        ),
        spec(
            "capture.cursor.move",
            "Move Cursor Event",
            r#"{"clip":id?,"kind":"move"|"down"|"up"|"drag"|"key"|"zoom","from":f,"to":f}"#,
            always,
            cursor_move_cmd,
            true,
        ),
        spec("capture.cursor.smooth", "Smooth Cursor", r#"{"clip":id?,"amount":f}"#, always, cursor_smooth_cmd, true),
        spec("capture.cursor.idleHide", "Hide Idle Cursor", r#"{"clip":id?,"seconds":f}"#, always, cursor_idle_hide_cmd, true),
        spec("capture.cursor.zoom.add", "Add Cursor Zoom", r#"{"clip":id?,"at":f,"x":f?,"y":f?,"factor":f?,"duration":f?}"#, always, cursor_zoom_add_cmd, true),
        spec("capture.cursor.zoom.remove", "Remove Cursor Zoom", r#"{"clip":id?,"at":f}"#, always, cursor_zoom_remove_cmd, true),
    ]
}

#[cfg(test)]
mod gpu_rule_tests {
    use super::*;

    #[test]
    fn gpu_scene_rule_requires_real_sources_and_stays_within_layer_limits() {
        let mut scene = CaptureScene::from_settings(&Settings::default(), "screen:1");
        assert!(gpu_scene_supported(&scene), "a real display layer is GPU-compatible");
        scene.layers[0].source = LayerSource::Capture { source: "synthetic".into() };
        assert!(!gpu_scene_supported(&scene), "the synthetic test pattern stays on the CPU path");
        scene.layers[0].source = LayerSource::Camera { device: "synthetic".into() };
        assert!(!gpu_scene_supported(&scene), "the synthetic camera stays on the CPU path");
        scene.layers[0].source = LayerSource::Camera { device: "camera-1".into() };
        assert!(gpu_scene_supported(&scene), "a real camera layer is GPU-compatible");
        scene.layers[0].source = LayerSource::Color { rgba: [0, 0, 0, 255] };
        let mut many = scene.clone();
        for id in 2..=GPU_MAX_LAYERS as u64 + 1 {
            many.layers.push(SceneLayer { id, source: LayerSource::Color { rgba: [255, 0, 0, 255] }, ..Default::default() });
        }
        assert!(!gpu_scene_supported(&many), "more visible layers than one GPU pass takes fall back to CPU");
        let mut textures = scene.clone();
        let text_source =
            LayerSource::Text { text: "t".into(), size: 0.7, color: [255; 4], background: None, align: 1, bold: false, shadow: true, font: "Inter".into() };
        for id in 2..=GPU_MAX_TEXTURES as u64 + 2 {
            textures.layers.push(SceneLayer { id, source: text_source.clone(), ..Default::default() });
        }
        assert!(!gpu_scene_supported(&textures), "more texture layers than one GPU pass takes fall back to CPU");
    }

    #[test]
    fn gpu_codec_choice_matches_the_encoder_settings() {
        let mut s = Settings::default();
        assert_eq!(gpu_codec_for(&s), Some("h264"), "auto with hardware encoding uses the GPU path");
        s.hardware_encoding = false;
        assert_eq!(gpu_codec_for(&s), None, "software H.264 stays on the CPU path");
        s.hardware_encoding = true;
        s.codec = "hevc".into();
        assert_eq!(gpu_codec_for(&s), Some("hevc"));
        s.codec = "mjpeg".into();
        assert_eq!(gpu_codec_for(&s), None, "Motion JPEG stays on the CPU path");
        s.codec = "auto".into();
        s.gpu_compositing = false;
        assert_eq!(gpu_codec_for(&s), None, "turning GPU composition off falls back to CPU");
    }
}

#[cfg(test)]
mod cursor_follow_tests {
    use super::*;
    use filmcraft_project::CursorEvent;

    fn gradient(w: u32, h: u32) -> Frame {
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = (x * 255 / (w - 1)) as u8;
                rgba[i + 1] = (y * 255 / (h - 1)) as u8;
                rgba[i + 3] = 255;
            }
        }
        Frame { width: w, height: h, rgba }
    }

    fn red(frame: &Frame, x: u32, y: u32) -> u8 {
        frame.rgba[((y * frame.width + x) * 4) as usize]
    }

    #[test]
    fn follow_zoom_crops_around_the_pointer_and_off_mode_stays_plain() {
        let base = gradient(160, 90);
        let mut follow = Settings { zoom_mode: "follow".into(), zoom_factor: 2.0, cursor_visible: false, click_highlight: false, ..Default::default() };
        let obs = CursorObs { x: 0.5, y: 0.5, down: false };
        let mut state = CursorState::default();
        let mut zoomed = base.clone();
        apply_cursor_effects(&mut zoomed, &follow, Some(obs), &mut state, std::time::Duration::ZERO, &[]);
        assert!(red(&zoomed, 0, 45) > red(&base, 0, 45), "left edge shows an interior column");
        assert!(red(&zoomed, 159, 45) < red(&base, 159, 45), "right edge shows an interior column");
        assert!(red(&zoomed, 80, 45).abs_diff(red(&base, 80, 45)) <= 2, "the centre stays centred");

        let mut click_only = base.clone();
        follow.zoom_mode = "click".into();
        let mut click_state = CursorState::default();
        apply_cursor_effects(&mut click_only, &follow, Some(obs), &mut click_state, std::time::Duration::ZERO, &[]);
        assert_eq!(click_only.rgba, base.rgba, "click zoom without a click leaves the preview unchanged");

        // A click with zoom off must not displace the preview drawing (no crop happened).
        follow.zoom_mode = "off".into();
        let mut plain = base.clone();
        let mut off_state = CursorState::default();
        apply_cursor_effects(&mut plain, &follow, Some(CursorObs { x: 0.2, y: 0.8, down: true }), &mut off_state, std::time::Duration::ZERO, &[]);
        apply_cursor_effects(&mut plain, &follow, Some(CursorObs { x: 0.2, y: 0.8, down: false }), &mut off_state, std::time::Duration::from_millis(200), &[]);
        assert_eq!(plain.rgba, base.rgba, "zoom off keeps the frame untouched during the click window");
    }

    #[test]
    fn keystroke_callout_preview_follows_the_recorded_keys() {
        let base = gradient(160, 90);
        let settings = Settings { keystroke_callouts: true, cursor_visible: false, click_highlight: false, ..Default::default() };
        let keys = [KeyEvent { time: filmcraft_time::TICKS_PER_SECOND / 2, text: "Cmd+C".into() }];
        let mut state = CursorState::default();
        let mut shown = base.clone();
        apply_cursor_effects(&mut shown, &settings, None, &mut state, std::time::Duration::from_millis(700), &keys);
        assert_ne!(shown.rgba, base.rgba, "the key callout draws on the preview even without a pointer sample");
        let mut later = base.clone();
        apply_cursor_effects(&mut later, &settings, None, &mut state, std::time::Duration::from_millis(2500), &keys);
        assert_eq!(later.rgba, base.rgba, "the callout hides after its duration");
        let mut off = settings.clone();
        off.keystroke_callouts = false;
        let mut hidden = base.clone();
        apply_cursor_effects(&mut hidden, &off, None, &mut state, std::time::Duration::from_millis(700), &keys);
        assert_eq!(hidden.rgba, base.rgba, "callouts off leave the preview untouched");
        let effect = cursor_effect(&Settings { keystroke_callouts: true, ..Default::default() }, &[], &keys).expect("cursor effect");
        assert_eq!(effect.param("keystroke_callouts").unwrap().value, filmcraft_project::ParamValue::Bool(true));
        assert_eq!(effect.cursor.as_ref().unwrap().key_events().unwrap(), keys);
    }

    #[test]
    fn preview_idle_hides_the_cursor_and_action_mode_zooms() {
        let base = gradient(160, 90);
        let idle_settings = Settings { cursor_visible: true, click_highlight: false, cursor_idle_hide: 0.5, ..Default::default() };
        let obs = CursorObs { x: 0.4, y: 0.5, down: false };
        let mut state = CursorState::default();
        let mut visible = base.clone();
        apply_cursor_effects(&mut visible, &idle_settings, Some(obs), &mut state, std::time::Duration::ZERO, &[]);
        assert_ne!(visible.rgba, base.rgba, "a fresh cursor is visible");
        let mut hidden = base.clone();
        apply_cursor_effects(&mut hidden, &idle_settings, Some(obs), &mut state, std::time::Duration::from_millis(900), &[]);
        assert_eq!(hidden.rgba, base.rgba, "the cursor hides after sitting still");
        let action_settings = Settings { zoom_mode: "action".into(), zoom_factor: 2.0, cursor_visible: false, click_highlight: false, ..Default::default() };
        let mut zoom_state = CursorState::default();
        let mut clicked = gradient(160, 90);
        apply_cursor_effects(&mut clicked, &action_settings, Some(CursorObs { x: 0.4, y: 0.5, down: true }), &mut zoom_state, std::time::Duration::ZERO, &[]);
        apply_cursor_effects(
            &mut clicked,
            &action_settings,
            Some(CursorObs { x: 0.4, y: 0.5, down: false }),
            &mut zoom_state,
            std::time::Duration::from_millis(200),
            &[],
        );
        assert_ne!(clicked.rgba, base.rgba, "an action click zooms the preview");
    }

    #[test]
    fn cursor_effect_keeps_follow_mode_editable_after_the_take() {
        let events = [CursorEvent { time: 0, kind: "move".into(), x: 0.3, y: 0.4 }];
        let effect = |mode: &str| {
            let settings = Settings { zoom_mode: mode.into(), zoom_factor: 2.0, ..Default::default() };
            cursor_effect(&settings, &events, &[]).expect("cursor effect instance").param("zoom_mode").expect("zoom_mode").value.clone()
        };
        assert_eq!(effect("off"), filmcraft_project::ParamValue::Choice(0));
        assert_eq!(effect("click"), filmcraft_project::ParamValue::Choice(1));
        assert_eq!(effect("follow"), filmcraft_project::ParamValue::Choice(2));
        assert!(Settings { zoom_mode: "bogus".into(), ..Default::default() }.checked().zoom_mode == "off", "unknown modes clamp to off");
    }
}
