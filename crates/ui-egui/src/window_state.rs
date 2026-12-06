//! Saves and restores the desktop main window's settled rectangle (#1994).
//!
//! The native host reads [`WindowState`] before creating the hidden window. This module then
//! observes the root viewport and records a move or resize after it has settled, including one
//! made by an external window manager. Eframe's own window persistence is deliberately not used:
//! on macOS it reapplies position after native creation, which makes the two owners visibly fight.

use serde::{Deserialize, Serialize};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use web_time::Instant;

/// File beside the other per-user FilmCraft state.
pub const FILE_NAME: &str = "window-state.json";

/// Safe first-launch bounds, shared with the native window builder.
pub const DEFAULT_WIDTH: f32 = 1600.0;
pub const DEFAULT_HEIGHT: f32 = 980.0;
pub const MIN_WIDTH: f32 = 900.0;
pub const MIN_HEIGHT: f32 = 560.0;

/// A drag can produce many geometry events. Save only after the rectangle has stayed put briefly.
const SETTLE_TIME: Duration = Duration::from_millis(250);

/// A failed optional-state write is retried without hammering a full or read-only disk.
const RETRY_TIME: Duration = Duration::from_secs(30);

/// Window-state files are tiny; refuse an input-sized allocation from a corrupt file.
const MAX_FILE_BYTES: u64 = 4 * 1024;

/// Broad sanity limits for data read from disk. The viewport builder clamps a valid size further
/// to the attached monitors before showing it.
const MAX_DIMENSION: f32 = 32_768.0;
const MAX_POSITION: f32 = 1_000_000.0;

/// Normal (not minimized, maximized or full-screen) main-window geometry in OS logical points.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WindowState {
    pub width: f32,
    pub height: f32,
    /// Unknown on backends such as Wayland that cannot report global window coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    /// Unknown on backends such as Wayland that cannot report global window coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    /// Native pixels per point when saved; Windows needs this to restore across monitor scales.
    #[serde(default = "default_scale_factor")]
    pub scale_factor: f32,
}

fn default_scale_factor() -> f32 {
    1.0
}

/// Attached display bounds. On Windows they are physical pixels; elsewhere they are logical points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayBounds {
    /// macOS/Linux report logical bounds; Windows reports physical pixel bounds.
    pub rect: egui::Rect,
    /// Native pixels per logical point on this display.
    pub scale_factor: f32,
    pub primary: bool,
}

impl WindowState {
    /// Read a valid saved rectangle. A missing file is the normal first-launch case; malformed or
    /// hostile state is reported and ignored so the caller uses its safe default.
    pub fn load(path: &Path) -> Option<Self> {
        match Self::load_result(path) {
            Ok(state) => state,
            Err(error) => {
                log::warn!("can't restore {FILE_NAME}: {error}");
                None
            }
        }
    }

    fn load_result(path: &Path) -> Result<Option<Self>, String> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let mut bytes = Vec::with_capacity(MAX_FILE_BYTES as usize + 1);
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).map_err(|error| error.to_string())?;
        if bytes.len() > MAX_FILE_BYTES as usize {
            return Err(format!("file is larger than {MAX_FILE_BYTES} bytes"));
        }
        let state: Self = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        state.valid().then_some(state).ok_or_else(|| "rectangle is outside the supported range".to_owned()).map(Some)
    }

    /// Apply the saved size and, where the backend permits, position before native display.
    pub fn apply_to(self, viewport: egui::ViewportBuilder, displays: Option<&[DisplayBounds]>) -> egui::ViewportBuilder {
        let viewport = viewport.with_inner_size([self.width, self.height]);
        #[cfg(target_os = "windows")]
        {
            let _ = displays;
            viewport
        }
        #[cfg(not(target_os = "windows"))]
        {
            match self.position_for(displays) {
                Some(position) => viewport.with_position(position),
                None => viewport,
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn position_for(self, displays: Option<&[DisplayBounds]>) -> Option<[f32; 2]> {
        if self.x.is_none() || self.y.is_none() {
            return None;
        }
        let displays = displays?;
        self.position_for_logical_displays(displays)
    }

    /// On X11, validate position using the effective inner size supplied by eframe's builder hook.
    pub fn apply_clamped_position(self, viewport: egui::ViewportBuilder, displays: &[DisplayBounds]) -> egui::ViewportBuilder {
        if let Some(size) = viewport.inner_size {
            let state = Self { width: size.x, height: size.y, ..self };
            if let Some(position) = state.position_for_logical_displays(displays) {
                return viewport.with_position(position);
            }
        }
        viewport
    }

    fn position_for_logical_displays(self, displays: &[DisplayBounds]) -> Option<[f32; 2]> {
        let (Some(x), Some(y)) = (self.x, self.y) else { return None };
        let saved = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(self.width, self.height));
        if displays.iter().any(|display| saved.intersect(display.rect).area() > 0.0) {
            return Some([x, y]);
        }
        displays.iter().find(|display| display.primary).or_else(|| displays.first()).map(|display| [display.rect.min.x, display.rect.min.y])
    }

    /// Windows display bounds and native window positions are physical pixels; viewport positions
    /// are points. Keep this out of the viewport builder because eframe reapplies that builder
    /// after a DPI change and would scale the logical position a second time.
    pub fn physical_position(self, displays: Option<&[DisplayBounds]>) -> Option<[i32; 2]> {
        if !self.scale_factor.is_finite() || !(0.25..=16.0).contains(&self.scale_factor) {
            return None;
        }
        let (Some(x), Some(y)) = (self.x, self.y) else { return None };
        let saved_position = egui::pos2(x * self.scale_factor, y * self.scale_factor);
        let position_pixels = match displays {
            Some(displays) if !displays.is_empty() => {
                let primary = displays.iter().find(|display| display.primary).or_else(|| displays.first())?;
                // eframe clamps the viewport size to the largest attached monitor's logical
                // dimensions before creating the window. Use that same size here when checking
                // whether the later native physical-position restore remains visible.
                let largest_monitor_points = displays.iter().fold(egui::Vec2::ZERO, |largest, display| {
                    if display.scale_factor.is_finite() && display.scale_factor > 0.0 {
                        largest.max(display.rect.size() / display.scale_factor)
                    } else {
                        largest
                    }
                });
                let clamped_size_points = egui::vec2(self.width.min(largest_monitor_points.x), self.height.min(largest_monitor_points.y));
                let visible = displays.iter().any(|display| {
                    let size_pixels = clamped_size_points * display.scale_factor;
                    let saved = egui::Rect::from_min_size(saved_position, size_pixels);
                    saved.intersect(display.rect).area() > 0.0
                });
                if visible { saved_position } else { primary.rect.min }
            }
            _ => return None,
        };
        Some([physical_coordinate(position_pixels.x)?, physical_coordinate(position_pixels.y)?])
    }

    fn valid(self) -> bool {
        let valid_position = match (self.x, self.y) {
            (Some(x), Some(y)) => x.is_finite() && y.is_finite() && x.abs() <= MAX_POSITION && y.abs() <= MAX_POSITION,
            (None, None) => true,
            _ => false,
        };
        self.width.is_finite()
            && self.height.is_finite()
            && (MIN_WIDTH..=MAX_DIMENSION).contains(&self.width)
            && (MIN_HEIGHT..=MAX_DIMENSION).contains(&self.height)
            && valid_position
            && (0.25..=16.0).contains(&self.scale_factor)
    }

    /// Egui reports viewport rectangles in interface points. Remove interface zoom to retain OS
    /// logical points, so changing FilmCraft's UI scale does not change the native window size.
    fn from_viewport(info: &egui::ViewportInfo, zoom: f32, maximized: Option<bool>, screen_rect: Option<egui::Rect>) -> Option<Self> {
        let maximized = maximized?;
        if info.minimized == Some(true) || maximized || info.fullscreen == Some(true) || !zoom.is_finite() || zoom <= 0.0 {
            return None;
        }
        let inner_size = info.inner_rect.map(|rect| rect.size()).or_else(|| screen_rect.map(|rect| rect.size()))?;
        let position = info.outer_rect.map(|rect| [rect.min.x * zoom, rect.min.y * zoom]);
        let scale_factor = info.native_pixels_per_point.unwrap_or(1.0);
        let state = Self {
            width: inner_size.x * zoom,
            height: inner_size.y * zoom,
            x: position.map(|position| position[0]),
            y: position.map(|position| position[1]),
            scale_factor,
        };
        state.valid().then_some(state)
    }
}

fn physical_coordinate(position: f32) -> Option<i32> {
    if !position.is_finite() || position < i32::MIN as f32 || position > i32::MAX as f32 {
        return None;
    }
    Some(position.round() as i32)
}

/// Authoritative owner of the last normal rectangle for an interactive desktop session.
pub(crate) struct Tracker {
    path: Option<PathBuf>,
    current: Option<WindowState>,
    saved: Option<WindowState>,
    settle_at: Option<Instant>,
    retry_at: Option<Instant>,
    native_maximized: fn() -> Option<bool>,
}

impl Default for Tracker {
    fn default() -> Self {
        Self { path: None, current: None, saved: None, settle_at: None, retry_at: None, native_maximized: || Some(false) }
    }
}

impl Tracker {
    pub fn new(path: PathBuf, restored: Option<WindowState>, native_maximized: fn() -> Option<bool>) -> Self {
        Self { path: Some(path), current: restored, saved: restored, settle_at: None, retry_at: None, native_maximized }
    }

    /// Observe native geometry and save it after external and user-driven placement has settled.
    pub fn observe(&mut self, ctx: &egui::Context, info: &egui::ViewportInfo, screen_rect: Option<egui::Rect>) {
        self.observe_at(ctx, info, screen_rect, Instant::now());
    }

    fn observe_at(&mut self, ctx: &egui::Context, info: &egui::ViewportInfo, screen_rect: Option<egui::Rect>, now: Instant) {
        let maximized = if cfg!(target_os = "macos") { (self.native_maximized)() } else { Some(info.maximized == Some(true)) };
        if let Some(mut state) = WindowState::from_viewport(info, ctx.zoom_factor(), maximized, screen_rect) {
            if let Some(previous) = self.current.or(self.saved)
                && state.x.is_none()
                && previous.x.is_some()
            {
                state.x = previous.x;
                state.y = previous.y;
            }
            if self.current != Some(state) {
                self.current = Some(state);
                self.settle_at = Some(now + SETTLE_TIME);
            }
        }
        self.maybe_save(now, ctx);
    }

    fn maybe_save(&mut self, now: Instant, ctx: &egui::Context) {
        let Some(save_at) = self.settle_at.max(self.retry_at) else { return };
        if now < save_at {
            ctx.request_repaint_after(save_at - now);
            return;
        }
        self.settle_at = None;
        if self.write_current() {
            self.retry_at = None;
        } else {
            self.retry_at = Some(now + RETRY_TIME);
            ctx.request_repaint_after(RETRY_TIME);
        }
    }

    /// Synchronously record the last observed rectangle before native teardown.
    pub fn save_now(&mut self) {
        if self.current != self.saved {
            let _ = self.write_current();
        }
    }

    fn write_current(&mut self) -> bool {
        let (Some(path), Some(state)) = (self.path.as_deref(), self.current) else { return true };
        if self.saved == Some(state) {
            return true;
        }
        let result = serde_json::to_vec_pretty(&state).map_err(|error| error.to_string()).and_then(|bytes| {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            filmcraft_format::atomic_write(path, &bytes).map_err(|error| error.to_string())
        });
        match result {
            Ok(()) => {
                self.saved = Some(state);
                true
            }
            Err(error) => {
                log::warn!("can't save {FILE_NAME}: {error}");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(x: f32, y: f32, width: f32, height: f32) -> egui::ViewportInfo {
        egui::ViewportInfo {
            native_pixels_per_point: Some(1.0),
            outer_rect: Some(egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(width + 16.0, height + 40.0))),
            inner_rect: Some(egui::Rect::from_min_size(egui::pos2(x + 8.0, y + 32.0), egui::vec2(width, height))),
            minimized: Some(false),
            maximized: Some(false),
            fullscreen: Some(false),
            ..Default::default()
        }
    }

    #[test]
    fn viewport_geometry_removes_interface_zoom() {
        let state = WindowState::from_viewport(&info(50.0, 25.0, 800.0, 600.0), 1.5, Some(false), None);
        assert_eq!(state, Some(WindowState { width: 1200.0, height: 900.0, x: Some(75.0), y: Some(37.5), scale_factor: 1.0 }));
    }

    #[test]
    fn viewport_geometry_retains_native_scale_for_windows_restore() {
        let mut viewport = info(1500.0, 100.0, 1000.0, 700.0);
        viewport.native_pixels_per_point = Some(2.0);
        let state = WindowState::from_viewport(&viewport, 1.0, Some(false), None);
        assert_eq!(state.map(|state| state.scale_factor), Some(2.0));
    }

    #[test]
    fn missing_corrupt_and_hostile_files_fall_back() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(FILE_NAME);
        assert_eq!(WindowState::load(&path), None);
        std::fs::write(&path, b"not json").expect("write corrupt state");
        assert_eq!(WindowState::load(&path), None);
        std::fs::write(&path, br#"{"width":899,"height":700,"x":0,"y":0}"#).expect("write hostile state");
        assert_eq!(WindowState::load(&path), None);
        std::fs::write(&path, br#"{"width":1200,"height":800,"x":100,"y":50}"#).expect("write legacy state");
        assert_eq!(WindowState::load(&path).map(|state| state.scale_factor), Some(1.0));
        std::fs::write(&path, vec![b' '; MAX_FILE_BYTES as usize + 1]).expect("write oversized state");
        assert_eq!(WindowState::load(&path), None);
    }

    #[test]
    fn saved_rectangle_round_trips_and_applies_before_creation() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(FILE_NAME);
        let state = WindowState { width: 1440.0, height: 900.0, x: Some(120.0), y: Some(80.0), scale_factor: 1.0 };
        let mut tracker = Tracker::new(path.clone(), None, || Some(false));
        tracker.current = Some(state);
        tracker.save_now();
        assert_eq!(WindowState::load(&path), Some(state));

        let displays = [DisplayBounds { rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true }];
        let viewport = state.apply_to(egui::ViewportBuilder::default(), Some(&displays));
        assert_eq!(viewport.inner_size, Some(egui::vec2(1440.0, 900.0)));
        assert_eq!(viewport.position, (!cfg!(target_os = "windows")).then_some(egui::pos2(120.0, 80.0)));
    }

    #[test]
    fn pending_normal_geometry_is_saved_while_window_is_maximized() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(FILE_NAME);
        let state = WindowState { width: 1440.0, height: 900.0, x: Some(120.0), y: Some(80.0), scale_factor: 1.0 };
        let mut tracker = Tracker::new(path.clone(), None, || Some(true));
        tracker.current = Some(state);
        tracker.settle_at = Some(Instant::now() - RETRY_TIME);

        let ctx = egui::Context::default();
        let mut maximized = info(0.0, 0.0, 1600.0, 900.0);
        maximized.maximized = Some(true);
        tracker.observe(&ctx, &maximized, None);

        assert_eq!(WindowState::load(&path), Some(state));
    }

    #[test]
    fn offscreen_position_moves_to_primary_display_before_creation() {
        let state = WindowState { width: 1440.0, height: 900.0, x: Some(2400.0), y: Some(80.0), scale_factor: 1.0 };
        let displays = [DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true }];
        let viewport = state.apply_to(egui::ViewportBuilder::default(), Some(&displays));
        assert_eq!(viewport.position, (!cfg!(target_os = "windows")).then_some(egui::pos2(0.0, 0.0)));
    }

    #[test]
    fn logical_position_falls_back_when_diagonal_display_is_disconnected() {
        let state = WindowState { width: 1000.0, height: 700.0, x: Some(2200.0), y: Some(1300.0), scale_factor: 1.0 };
        let primary = DisplayBounds { rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true };
        let diagonal = DisplayBounds { rect: egui::Rect::from_min_size(primary.rect.max, egui::vec2(1280.0, 960.0)), scale_factor: 1.0, primary: false };

        assert_eq!(state.position_for_logical_displays(&[primary, diagonal]), Some([2200.0, 1300.0]));
        assert_eq!(state.position_for_logical_displays(&[primary]), Some([primary.rect.min.x, primary.rect.min.y]));
    }

    #[test]
    fn position_on_attached_secondary_display_is_preserved() {
        let state = WindowState { width: 1440.0, height: 900.0, x: Some(2400.0), y: Some(80.0), scale_factor: 1.0 };
        let displays = [
            DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true },
            DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(1920.0, 0.0), egui::vec2(2560.0, 1440.0)), scale_factor: 1.0, primary: false },
        ];
        let viewport = state.apply_to(egui::ViewportBuilder::default(), Some(&displays));
        assert_eq!(viewport.position, (!cfg!(target_os = "windows")).then_some(egui::pos2(2400.0, 80.0)));
    }

    #[test]
    fn position_is_omitted_when_display_validation_is_unavailable() {
        let state = WindowState { width: 1440.0, height: 900.0, x: Some(120.0), y: Some(80.0), scale_factor: 1.0 };
        assert_eq!(state.apply_to(egui::ViewportBuilder::default(), None).position, None);
    }

    #[test]
    fn windows_saved_position_uses_saved_scale_before_initial_creation() {
        let state = WindowState { width: 1000.0, height: 700.0, x: Some(1500.0), y: Some(100.0), scale_factor: 2.0 };
        let displays = [
            DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true },
            DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(1920.0, 0.0), egui::vec2(3840.0, 2160.0)), scale_factor: 2.0, primary: false },
        ];

        assert_eq!(state.physical_position(Some(&displays)), Some([3000, 200]));
    }

    #[test]
    fn windows_saved_position_keeps_equal_scale_placement() {
        let state = WindowState { width: 1000.0, height: 700.0, x: Some(2400.0), y: Some(80.0), scale_factor: 1.0 };
        let displays = [
            DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true },
            DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(1920.0, 0.0), egui::vec2(2560.0, 1440.0)), scale_factor: 1.0, primary: false },
        ];

        assert_eq!(state.physical_position(Some(&displays)), Some([2400, 80]));
    }

    #[test]
    fn windows_offscreen_position_falls_back_to_primary_pixels() {
        let state = WindowState { width: 1000.0, height: 700.0, x: Some(2400.0), y: Some(80.0), scale_factor: 2.0 };
        let displays =
            [DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(-1920.0, 0.0), egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true }];

        assert_eq!(state.physical_position(Some(&displays)), Some([-1920, 0]));
    }

    #[test]
    fn windows_position_falls_back_when_diagonal_high_dpi_display_is_disconnected() {
        // The saved points map to the diagonal display's pixels at the saved 2× scale.
        let state = WindowState { width: 1000.0, height: 700.0, x: Some(1100.0), y: Some(650.0), scale_factor: 2.0 };
        let primary = DisplayBounds { rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true };
        let diagonal = DisplayBounds { rect: egui::Rect::from_min_size(primary.rect.max, egui::vec2(2560.0, 1920.0)), scale_factor: 2.0, primary: false };

        assert_eq!(state.physical_position(Some(&[primary, diagonal])), Some([2200, 1300]));
        assert_eq!(state.physical_position(Some(&[primary])), Some([primary.rect.min.x as i32, primary.rect.min.y as i32]));
    }

    #[test]
    fn windows_position_is_omitted_when_display_validation_is_unavailable() {
        let state = WindowState { width: 1000.0, height: 700.0, x: Some(2400.0), y: Some(80.0), scale_factor: 1.0 };
        assert_eq!(state.physical_position(None), None);
        assert_eq!(state.physical_position(Some(&[])), None);
    }

    #[test]
    fn logical_display_bounds_are_not_scaled_again() {
        let state = WindowState { width: 800.0, height: 700.0, x: Some(1000.0), y: Some(100.0), scale_factor: 2.0 };
        let displays = [DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true }];
        assert_eq!(state.position_for_logical_displays(&displays), Some([1000.0, 100.0]));
    }

    #[test]
    fn native_maximize_does_not_replace_normal_geometry_on_macos() {
        if cfg!(target_os = "macos") {
            assert_eq!(WindowState::from_viewport(&info(0.0, 0.0, 1600.0, 900.0), 1.0, Some(true), None), None);
        }
    }

    #[test]
    fn unknown_native_maximized_state_does_not_replace_normal_geometry() {
        assert_eq!(WindowState::from_viewport(&info(0.0, 0.0, 1600.0, 900.0), 1.0, None, None), None);
    }

    #[test]
    fn wayland_screen_size_is_saved_without_inventing_a_position() {
        let mut viewport = info(0.0, 0.0, 0.0, 0.0);
        viewport.inner_rect = None;
        viewport.outer_rect = None;
        let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));

        assert_eq!(
            WindowState::from_viewport(&viewport, 1.5, Some(false), Some(screen_rect)),
            Some(WindowState { width: 1800.0, height: 1200.0, x: None, y: None, scale_factor: 1.0 })
        );
    }

    #[test]
    fn wayland_observation_keeps_last_known_position_when_saving_new_size() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(FILE_NAME);
        let previous = WindowState { width: 1440.0, height: 900.0, x: Some(120.0), y: Some(80.0), scale_factor: 1.0 };
        let mut tracker = Tracker::new(path.clone(), Some(previous), || Some(false));
        let ctx = egui::Context::default();
        let mut viewport = info(0.0, 0.0, 0.0, 0.0);
        viewport.inner_rect = None;
        viewport.outer_rect = None;
        let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0)));

        tracker.observe(&ctx, &viewport, screen_rect);
        tracker.settle_at = Some(Instant::now() - SETTLE_TIME);
        tracker.observe(&ctx, &viewport, screen_rect);

        assert_eq!(WindowState::load(&path), Some(WindowState { width: 1200.0, height: 800.0, ..previous }));
    }

    #[test]
    fn x11_position_uses_the_effective_size_after_eframe_clamps_it() {
        let state = WindowState { width: 3000.0, height: 900.0, x: Some(-2700.0), y: Some(80.0), scale_factor: 1.0 };
        let displays = [DisplayBounds { rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true }];
        assert_eq!(state.position_for_logical_displays(&displays), Some([-2700.0, 80.0]));

        let clamped = egui::ViewportBuilder::default().with_inner_size([1920.0, 900.0]);
        let viewport = state.apply_clamped_position(clamped.clone(), &displays);
        assert_eq!(viewport.position, Some(egui::Pos2::ZERO));
        assert_eq!(viewport.inner_size, clamped.inner_size);
        assert_eq!(state.apply_clamped_position(clamped, &[]).position, None);
    }

    #[test]
    fn failed_background_save_waits_for_both_retry_and_settling() {
        let dir = tempfile::tempdir().expect("temp dir");
        let parent = dir.path().join("blocked");
        let path = parent.join(FILE_NAME);
        std::fs::write(&parent, b"file blocks directory creation").expect("block state writes");
        let mut tracker = Tracker::new(path.clone(), None, || Some(false));
        let ctx = egui::Context::default();
        let now = Instant::now();
        let failed_at = now + SETTLE_TIME;
        let retry_at = failed_at + RETRY_TIME;

        tracker.observe_at(&ctx, &info(0.0, 0.0, 1400.0, 900.0), None, now);
        tracker.maybe_save(failed_at, &ctx);
        std::fs::remove_file(parent).expect("allow state writes");

        let moved_at = failed_at + SETTLE_TIME;
        tracker.observe_at(&ctx, &info(50.0, 0.0, 1400.0, 900.0), None, moved_at);
        tracker.maybe_save(moved_at + SETTLE_TIME, &ctx);
        assert!(!path.exists());

        let last_move = retry_at - SETTLE_TIME / 2;
        tracker.observe_at(&ctx, &info(100.0, 0.0, 1400.0, 900.0), None, last_move);
        tracker.maybe_save(retry_at, &ctx);
        assert!(!path.exists());

        tracker.maybe_save(last_move + SETTLE_TIME, &ctx);
        assert_eq!(WindowState::load(&path).and_then(|state| state.x), Some(100.0));
    }

    #[test]
    fn windows_position_uses_eframe_clamped_size_for_visibility() {
        let state = WindowState { width: 2400.0, height: 700.0, x: Some(-2200.0), y: Some(100.0), scale_factor: 1.0 };
        let displays = [DisplayBounds { rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0)), scale_factor: 1.0, primary: true }];
        assert_eq!(state.physical_position(Some(&displays)), Some([0, 0]));
    }
}
