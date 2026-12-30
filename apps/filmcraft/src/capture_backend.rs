//! The desktop's screen capture and audio capture backends: FilmCraft's engine drives them from
//! its capture thread, and [`filmcraft_platform::screen_capture`] / cpal do the OS grabs.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use filmcraft_engine::capture::{
    ActiveApp, AudioSourceInfo, CameraBackend, CameraInfo, CameraMatteBackend, CaptureAudioBackend, CaptureAudioStream, CaptureBackend, CaptureScene, ClickObs,
    Frame, GpuCaptureBackend, GpuCaptureSession, GpuCaptureSpec, GpuFrame, GpuPacket, KeyObs, LayerSource, MatteFrame, SourceInfo,
};
use filmcraft_engine::voiceover::{AudioInput, InputFormat};
use filmcraft_platform::screen_capture;

use crate::audio_in::CpalIn;

#[derive(Default)]
pub struct ScreenCapture {
    cache: Mutex<Option<(Instant, Vec<SourceInfo>)>>,
}

fn display_id_of(source: &str) -> Option<u32> {
    match source.strip_prefix("screen:") {
        Some("main") | None => screen_capture::screens().into_iter().find(|s| s.main).map(|s| s.display_id),
        Some(text) => text.parse::<u32>().ok(),
    }
}

impl CaptureBackend for ScreenCapture {
    fn active_app(&self) -> Option<ActiveApp> {
        filmcraft_platform::active_app::active_app().map(|a| ActiveApp { id: a.id, name: a.name, window_title: a.window_title })
    }

    fn set_fps(&self, fps: u32) {
        screen_capture::set_stream_fps(fps);
    }

    fn cursor(&self, source: &str) -> Option<(f32, f32, bool)> {
        if let Some(window_id) = source.strip_prefix("window:").and_then(|id| id.parse::<u32>().ok()) {
            return screen_capture::cursor_on_window(window_id);
        }
        screen_capture::cursor_on_display(display_id_of(source)?)
    }

    fn clicks(&self, source: &str) -> Vec<ClickObs> {
        let _ = screen_capture::start_click_tap();
        let raw = screen_capture::take_clicks();
        if raw.is_empty() {
            return Vec::new();
        }
        if let Some(window_id) = source.strip_prefix("window:").and_then(|id| id.parse::<u32>().ok()) {
            return raw
                .into_iter()
                .filter_map(|c| screen_capture::window_point(window_id, c.x, c.y).map(|(x, y)| ClickObs { at: c.at, x, y, down: c.down }))
                .collect();
        }
        let Some(id) = display_id_of(source) else {
            return Vec::new();
        };
        raw.into_iter().filter_map(|c| screen_capture::display_point(id, c.x, c.y).map(|(x, y)| ClickObs { at: c.at, x, y, down: c.down })).collect()
    }

    fn keys(&self) -> Vec<KeyObs> {
        let _ = screen_capture::start_click_tap();
        screen_capture::take_keys().into_iter().map(|k| KeyObs { at: k.at, text: k.text }).collect()
    }

    fn click_tap(&self) -> bool {
        screen_capture::start_click_tap() && screen_capture::click_tap_active()
    }

    fn sources(&self) -> Vec<SourceInfo> {
        // Enumerating displays is cheap, but the panel asks every frame; a short cache keeps the
        // UI work per frame tiny.
        if let Ok(guard) = self.cache.lock()
            && let Some((at, list)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(2)
        {
            return list.clone();
        }
        let mut list: Vec<SourceInfo> = screen_capture::screens()
            .into_iter()
            .map(|info| {
                let id = format!("screen:{}", info.display_id);
                let name = if info.main { format!("{} (main)", info.name) } else { info.name };
                SourceInfo { id, kind: "screen".into(), name, detail: format!("{} × {}", info.width, info.height) }
            })
            .collect();
        for win in screen_capture::windows() {
            list.push(SourceInfo {
                id: format!("window:{}", win.id),
                kind: "window".into(),
                name: win.title,
                detail: format!("{} · {} × {}", win.application, win.width, win.height),
            });
        }
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some((Instant::now(), list.clone()));
        }
        list
    }

    fn grab(&self, source: &str, max_width: u32, max_height: u32) -> std::result::Result<Frame, String> {
        self.grab_region(source, max_width, max_height, None)
    }

    fn grab_region(
        &self,
        source: &str,
        max_width: u32,
        max_height: u32,
        region: Option<filmcraft_engine::capture::Region>,
    ) -> std::result::Result<Frame, String> {
        let region = region.map(|r| [r.x, r.y, r.width, r.height]);
        let frame = if let Some(window_id) = source.strip_prefix("window:").and_then(|id| id.parse::<u32>().ok()) {
            screen_capture::capture_window(window_id, max_width, max_height, region)?
        } else if let Some(id) = display_id_of(source) {
            screen_capture::capture_screen(id, max_width, max_height, region)?
        } else {
            return Err(format!("unknown screen capture source `{source}`"));
        };
        Ok(Frame { width: frame.width, height: frame.height, rgba: frame.rgba })
    }
}

/// A capture audio stream wrapping a cpal input.
struct MicStream {
    input: CpalIn,
    format: InputFormat,
}

impl CaptureAudioStream for MicStream {
    fn format(&self) -> InputFormat {
        self.format
    }
    fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
        AudioInput::read(&mut self.input, frames)
    }
    fn discard(&mut self) {
        AudioInput::discard(&mut self.input);
    }
    fn stop(&mut self) {
        AudioInput::stop(&mut self.input);
    }
    fn error(&self) -> Option<String> {
        AudioInput::error(&self.input)
    }
    fn take_peaks(&mut self) -> Vec<f32> {
        AudioInput::take_peaks(&mut self.input)
    }
}

/// A system-audio stream from ScreenCaptureKit wrapped as a capture audio source.
#[cfg(target_os = "macos")]
struct SystemStream {
    inner: filmcraft_platform::system_audio::SystemAudioStream,
    rate: u32,
}

#[cfg(target_os = "macos")]
impl CaptureAudioStream for SystemStream {
    fn format(&self) -> InputFormat {
        InputFormat { sample_rate: self.rate, channels: 2 }
    }
    fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
        self.inner.read(frames)
    }
    fn discard(&mut self) {
        self.inner.discard();
    }
    fn stop(&mut self) {
        self.inner.stop();
    }
    fn error(&self) -> Option<String> {
        self.inner.error()
    }
}

/// Microphone capture via cpal; system audio through ScreenCaptureKit on macOS.
pub struct DesktopAudio {
    host: String,
    cache: Mutex<Option<(Instant, Vec<AudioSourceInfo>)>>,
}

impl DesktopAudio {
    fn new(host: String) -> Self {
        Self { host, cache: Mutex::new(None) }
    }
}

impl CaptureAudioBackend for DesktopAudio {
    fn sources(&self) -> Vec<AudioSourceInfo> {
        if let Ok(guard) = self.cache.lock()
            && let Some((at, list)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(5)
        {
            return list.clone();
        }
        let input = CpalIn::new(&self.host);
        let mut list: Vec<AudioSourceInfo> = input
            .devices()
            .into_iter()
            .map(|name| {
                let channels = input.channels(&name);
                AudioSourceInfo {
                    id: format!("microphone:{name}"),
                    kind: "microphone".into(),
                    name,
                    detail: if channels > 0 { format!("{channels} channel(s)") } else { "No input channel".into() },
                    available: channels > 0,
                    reason: (channels == 0).then(|| "The device reports no input channels".to_string()),
                }
            })
            .collect();
        #[cfg(target_os = "macos")]
        let system_available = filmcraft_platform::system_audio::available();
        #[cfg(not(target_os = "macos"))]
        let system_available = false;
        list.push(AudioSourceInfo {
            id: "system:output".into(),
            kind: "system".into(),
            name: "System audio".into(),
            detail: "Output of this computer".into(),
            available: system_available,
            reason: (!system_available).then(|| "System audio capture is not available on this system yet".to_string()),
        });
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some((Instant::now(), list.clone()));
        }
        list
    }

    fn start(&self, kind: &str, device: &str, sample_rate: u32) -> std::result::Result<Box<dyn CaptureAudioStream>, String> {
        if kind == "system" {
            #[cfg(target_os = "macos")]
            {
                let stream = filmcraft_platform::system_audio::start(sample_rate)?;
                return Ok(Box::new(SystemStream { inner: stream, rate: sample_rate }));
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = sample_rate;
                return Err("system audio capture is not available on this system yet".into());
            }
        }
        let mut input = CpalIn::new(&self.host);
        let device = device.strip_prefix("microphone:").unwrap_or(device);
        let format = AudioInput::start(&mut input, device, sample_rate)?;
        Ok(Box::new(MicStream { input, format }))
    }
}

/// The desktop camera: AVFoundation on macOS; no real camera backend elsewhere.
#[derive(Default)]
pub struct DesktopCamera {
    cache: Mutex<Option<(Instant, Vec<CameraInfo>)>>,
}

impl CaptureBackend for DesktopCamera {
    fn sources(&self) -> Vec<SourceInfo> {
        Vec::new()
    }
    fn grab(&self, _source: &str, _max_width: u32, _max_height: u32) -> std::result::Result<Frame, String> {
        Err("no screen capture backend".into())
    }
}

impl DesktopCamera {
    fn new() -> Self {
        Self::default()
    }
}

impl CameraBackend for DesktopCamera {
    fn sources(&self) -> Vec<CameraInfo> {
        if let Ok(guard) = self.cache.lock()
            && let Some((at, list)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(5)
        {
            return list.clone();
        }
        #[cfg(target_os = "macos")]
        let list: Vec<CameraInfo> =
            filmcraft_platform::camera_capture::cameras().into_iter().map(|c| CameraInfo { id: c.id, name: c.name, detail: c.detail }).collect();
        #[cfg(not(target_os = "macos"))]
        let list: Vec<CameraInfo> = Vec::new();
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some((Instant::now(), list.clone()));
        }
        list
    }

    fn grab(&self, device: &str, max_width: u32, max_height: u32, _index: u64) -> std::result::Result<Frame, String> {
        #[cfg(target_os = "macos")]
        {
            let frame = filmcraft_platform::camera_capture::latest_frame(device, max_width, max_height)?;
            Ok(Frame { width: frame.width, height: frame.height, rgba: frame.rgba })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (device, max_width, max_height);
            Err("camera capture is not available on this system yet".into())
        }
    }
}

/// The macOS zero-copy GPU capture path: ScreenCaptureKit / AVFoundation pixel buffers are mapped
/// to Metal textures, composited in one compute pass into an IOSurface-backed CVPixelBuffer, and
/// encoded by VideoToolbox without full RGBA copies.
#[cfg(target_os = "macos")]
struct DesktopGpu;

#[cfg(target_os = "macos")]
struct DesktopGpuSession {
    inner: filmcraft_platform::capture_gpu::GpuCapturePipeline,
    width: u32,
    height: u32,
}

#[cfg(target_os = "macos")]
impl GpuCaptureBackend for DesktopGpu {
    fn start(&self, spec: GpuCaptureSpec) -> std::result::Result<Box<dyn GpuCaptureSession>, String> {
        use filmcraft_platform::capture_gpu::{GpuCapturePipeline, GpuCodec, GpuEncodeConfig};
        if !filmcraft_platform::capture_gpu::metal_available() {
            return Err("no Metal device for the GPU capture pipeline".into());
        }
        let codec = match spec.codec.as_str() {
            "hevc" => GpuCodec::Hevc,
            _ => GpuCodec::H264,
        };
        let pipeline =
            GpuCapturePipeline::new(GpuEncodeConfig { width: spec.width, height: spec.height, fps: spec.fps, codec, bitrate_kbps: spec.bitrate_kbps })?;
        Ok(Box::new(DesktopGpuSession { inner: pipeline, width: spec.width, height: spec.height }))
    }
}

#[cfg(target_os = "macos")]
impl GpuCaptureSession for DesktopGpuSession {
    fn encode_scene(&mut self, scene: &CaptureScene, index: u64, want_preview: bool) -> std::result::Result<GpuFrame, String> {
        use filmcraft_platform::capture_gpu::{GpuLayer, GpuScene, GpuSource, GpuTransform};
        let mut text_frames: Vec<Option<(std::sync::Arc<Frame>, u64)>> = Vec::with_capacity(scene.layers.len());
        for layer in &scene.layers {
            if !layer.visible || layer.opacity <= 0.0 {
                text_frames.push(None);
                continue;
            }
            let text = if matches!(layer.source, LayerSource::Text { .. }) {
                filmcraft_engine::capture::scene_text_frame(layer, self.width, self.height)
            } else {
                None
            };
            text_frames.push(text);
        }
        let mut layers = Vec::with_capacity(scene.layers.len());
        for (layer, text) in scene.layers.iter().zip(text_frames.iter()) {
            if !layer.visible || layer.opacity <= 0.0 {
                continue;
            }
            let source = match (&layer.source, text) {
                (LayerSource::Capture { source }, _) => {
                    GpuSource::Screen { source: source.as_str(), region: layer.crop.map(|r| [r.x, r.y, r.width, r.height]) }
                }
                (LayerSource::Camera { device }, _) => GpuSource::Camera { device: device.as_str() },
                (LayerSource::Color { rgba }, _) => GpuSource::Color { rgba: *rgba },
                (LayerSource::Text { .. }, Some((frame, key))) => {
                    GpuSource::Rgba { rgba: frame.rgba.as_slice(), width: frame.width, height: frame.height, key: *key }
                }
                (LayerSource::Text { .. }, None) => continue,
            };
            layers.push(GpuLayer {
                visible: true,
                source,
                transform: GpuTransform {
                    x: layer.transform.x,
                    y: layer.transform.y,
                    width: layer.transform.width,
                    height: layer.transform.height,
                    rotation: layer.transform.rotation,
                },
                opacity: layer.opacity,
            });
        }
        let gpu_scene = GpuScene { background: scene.background, layers: &layers };
        let out = self.inner.encode(&gpu_scene, index, want_preview)?;
        Ok(GpuFrame {
            packets: out.packets.into_iter().map(|p| GpuPacket { data: p.data, key: p.key }).collect(),
            sample_entry: out.sample_entry,
            timescale: out.timescale,
            preview: out.preview.map(|p| Frame { width: p.width, height: p.height, rgba: p.rgba }),
        })
    }
    fn flush(&mut self) -> std::result::Result<Vec<GpuPacket>, String> {
        Ok(self.inner.flush()?.into_iter().map(|p| GpuPacket { data: p.data, key: p.key }).collect())
    }
    fn hardware(&self) -> bool {
        self.inner.uses_hardware()
    }
    fn encoder_name(&self) -> &str {
        self.inner.encoder_name()
    }
    fn codec(&self) -> &str {
        self.inner.codec()
    }
}

/// The host camera matte backend: reports the platform availability and lets the engine refuse
/// `cameraMatte` with the platform's reason when person segmentation is not linked in.
#[derive(Default)]
pub struct DesktopMatte;

impl CameraMatteBackend for DesktopMatte {
    fn available(&self) -> std::result::Result<(), String> {
        filmcraft_platform::camera_matte::availability()
    }
    fn matte(&self, frame: &Frame, _index: u64) -> std::result::Result<MatteFrame, String> {
        filmcraft_platform::camera_matte::availability()?;
        Err(format!("camera matte backend cannot segment this {}x{} frame", frame.width, frame.height))
    }
}

/// Installs the host's screen, audio and camera capture in `session` (once, before the first frame).
pub fn install(session: &mut filmcraft_engine::Session) {
    session.capture.install_backend(Arc::new(ScreenCapture::default()));
    session.capture.install_audio_backend(Arc::new(DesktopAudio::new(session.prefs.audio_hardware.device_class.clone())));
    session.capture.install_camera_backend(Arc::new(DesktopCamera::new()));
    session.capture.install_matte_backend(Arc::new(DesktopMatte));
    #[cfg(target_os = "macos")]
    session.capture.install_gpu_backend(Arc::new(DesktopGpu));
}
