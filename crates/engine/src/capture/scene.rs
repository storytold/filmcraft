//! Capture scenes: a canvas with layered sources (screen/window captures, camera, colours) composed
//! into one recorded picture. Scenes are saved with the capture preferences; the implicit default
//! scene mirrors the capture settings' source and region so existing projects keep their behaviour.

use serde::{Deserialize, Serialize};

use super::{Region, Settings};

/// Active-application trigger: when the application in front matches `app` (case-insensitive
/// bundle id or name) and/or its window title contains `window_title_contains`, the scene becomes
/// the recorded scene automatically. At least one pattern must be set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SceneTrigger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title_contains: Option<String>,
}

impl SceneTrigger {
    pub fn matches(&self, app: &super::ActiveApp) -> bool {
        let app_ok = match self.app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(pattern) => app.id.eq_ignore_ascii_case(pattern) || app.name.eq_ignore_ascii_case(pattern),
            None => true,
        };
        let title_ok = match self.window_title_contains.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(pattern) => app.window_title.as_deref().is_some_and(|title| title.to_lowercase().contains(&pattern.to_lowercase())),
            None => true,
        };
        app_ok && title_ok && (self.app.is_some() || self.window_title_contains.is_some())
    }

    fn checked(mut self) -> Result<Self, String> {
        let clean = |v: Option<String>, what: &str| -> Result<Option<String>, String> {
            match v {
                None => Ok(None),
                Some(text) => {
                    let text = text.trim().to_string();
                    if text.is_empty() {
                        return Ok(None);
                    }
                    if text.len() > 160 || text.chars().any(|c| c.is_control()) {
                        return Err(format!("{what} must be at most 160 printable characters"));
                    }
                    Ok(Some(text))
                }
            }
        };
        self.app = clean(self.app, "trigger app")?;
        self.window_title_contains = clean(self.window_title_contains, "trigger window title")?;
        if self.app.is_none() && self.window_title_contains.is_none() {
            return Err("a scene trigger needs `app` or `windowTitleContains`".into());
        }
        Ok(self)
    }
}

/// Id of the implicit default scene built from the capture settings when no scene is stored.
pub const DEFAULT_SCENE_ID: u64 = 1;

/// A capture scene: a canvas painted with its background and then its layers from bottom to top.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureScene {
    pub id: u64,
    pub name: String,
    /// Opaque or translucent RGBA background (`[0, 0, 0, 255]` by default).
    pub background: [u8; 4],
    pub layers: Vec<SceneLayer>,
    /// Active-application triggers that select this scene automatically while recording.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<SceneTrigger>,
}

impl Default for CaptureScene {
    fn default() -> Self {
        Self { id: DEFAULT_SCENE_ID, name: "Default".into(), background: [0, 0, 0, 255], layers: Vec::new(), triggers: Vec::new() }
    }
}

/// One source placed on a scene canvas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SceneLayer {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    /// Locked layers stay in the picture but keep their placement and crop in the preview.
    pub locked: bool,
    pub source: LayerSource,
    pub transform: LayerTransform,
    /// 0..1, multiplied with the source's alpha.
    pub opacity: f32,
    /// Normalized crop of the source before placing it on the canvas.
    pub crop: Option<Region>,
}

impl Default for SceneLayer {
    fn default() -> Self {
        Self {
            id: 1,
            name: String::new(),
            visible: true,
            locked: false,
            source: LayerSource::default(),
            transform: LayerTransform::default(),
            opacity: 1.0,
            crop: None,
        }
    }
}

/// What a layer shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum LayerSource {
    /// A screen, window or synthetic source id from the capture source list (`screen:1`,
    /// `window:12`, `synthetic`).
    Capture { source: String },
    /// A camera device id from the camera list (`synthetic` for the generated test camera).
    Camera { device: String },
    /// A solid colour.
    Color { rgba: [u8; 4] },
    /// A text box rendered into its layer rectangle.
    Text {
        #[serde(default)]
        text: String,
        /// Font size as a fraction of the layer box height (0.05..2.0).
        #[serde(default = "default_text_size")]
        size: f32,
        #[serde(default = "default_text_color")]
        color: [u8; 4],
        /// Optional opaque/translucent box behind the text.
        #[serde(default)]
        background: Option<[u8; 4]>,
        /// 0 left, 1 centre, 2 right.
        #[serde(default)]
        align: u32,
        #[serde(default)]
        bold: bool,
        #[serde(default)]
        shadow: bool,
        #[serde(default = "default_text_font")]
        font: String,
    },
}

fn default_text_size() -> f32 {
    0.7
}
fn default_text_color() -> [u8; 4] {
    [255, 255, 255, 255]
}
fn default_text_font() -> String {
    filmcraft_text::fonts::DEFAULT_FAMILY.into()
}

impl Default for LayerSource {
    fn default() -> Self {
        Self::Color { rgba: [0, 0, 0, 255] }
    }
}

/// Placement of a layer on the canvas, in normalized canvas coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LayerTransform {
    /// Center of the layer on the canvas (0..1).
    pub x: f32,
    pub y: f32,
    /// Size as a fraction of the canvas width and height (1 = full canvas).
    pub width: f32,
    pub height: f32,
    /// Rotation around the layer center, in degrees.
    pub rotation: f32,
}

impl Default for LayerTransform {
    fn default() -> Self {
        Self { x: 0.5, y: 0.5, width: 1.0, height: 1.0, rotation: 0.0 }
    }
}

impl LayerTransform {
    pub fn full() -> Self {
        Self::default()
    }

    /// Whether this places a layer exactly over the whole canvas without rotation.
    pub fn is_full(&self) -> bool {
        (self.x - 0.5).abs() < 1e-4
            && (self.y - 0.5).abs() < 1e-4
            && (self.width - 1.0).abs() < 1e-4
            && (self.height - 1.0).abs() < 1e-4
            && self.rotation.rem_euclid(360.0).min(360.0 - self.rotation.rem_euclid(360.0)).abs() < 1e-4
    }

    /// Maps a normalized point inside the layer (0..1) to a normalized canvas point.
    pub fn map_to_canvas(&self, nx: f32, ny: f32, canvas_width: u32, canvas_height: u32) -> (f32, f32) {
        let cw = canvas_width.max(1) as f32;
        let ch = canvas_height.max(1) as f32;
        let dx = (nx - 0.5) * self.width * cw;
        let dy = (ny - 0.5) * self.height * ch;
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let rx = dx * cos - dy * sin;
        let ry = dx * sin + dy * cos;
        (self.x + rx / cw, self.y + ry / ch)
    }

    /// Maps a normalized canvas point back into the layer's own normalized coordinates (which may
    /// fall outside 0..1 when the point is outside the layer).
    pub fn map_from_canvas(&self, x: f32, y: f32, canvas_width: u32, canvas_height: u32) -> (f32, f32) {
        let cw = canvas_width.max(1) as f32;
        let ch = canvas_height.max(1) as f32;
        let rx = (x - self.x) * cw;
        let ry = (y - self.y) * ch;
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let lx = rx * cos + ry * sin;
        let ly = -rx * sin + ry * cos;
        (lx / (self.width * cw) + 0.5, ly / (self.height * ch) + 0.5)
    }

    fn checked(self) -> Result<Self, String> {
        if ![self.x, self.y, self.width, self.height, self.rotation].iter().all(|v| v.is_finite()) {
            return Err("layer transform values must be finite numbers".into());
        }
        Ok(Self {
            x: self.x.clamp(-10.0, 10.0),
            y: self.y.clamp(-10.0, 10.0),
            width: self.width.clamp(0.01, 16.0),
            height: self.height.clamp(0.01, 16.0),
            rotation: self.rotation.rem_euclid(360.0),
        })
    }
}

impl CaptureScene {
    /// The scene that mirrors the capture settings: the chosen source and region as one full-canvas
    /// layer. The legacy camera movie stays on its own track until a scene adds a camera layer.
    pub fn from_settings(settings: &Settings, source: &str) -> Self {
        let source = if source.trim().is_empty() { "synthetic" } else { source.trim() };
        let layer = SceneLayer {
            id: 1,
            name: "Screen".into(),
            visible: true,
            locked: false,
            source: LayerSource::Capture { source: source.to_string() },
            transform: LayerTransform::full(),
            opacity: 1.0,
            crop: settings.region,
        };
        Self { id: DEFAULT_SCENE_ID, name: "Default".into(), background: [0, 0, 0, 255], layers: vec![layer], triggers: Vec::new() }
    }

    /// Whether any layer shows a camera (so a legacy separate camera movie must not also record).
    pub fn has_camera_layer(&self) -> bool {
        self.layers.iter().any(|l| matches!(l.source, LayerSource::Camera { .. }))
    }

    /// Validates and clamps a scene read from commands or preferences.
    pub fn checked(mut self) -> Result<Self, String> {
        if self.id == 0 {
            return Err("scene id must be a positive integer".into());
        }
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            self.name = format!("Scene {}", self.id);
        }
        if self.triggers.len() > 8 {
            return Err(format!("scene {}: at most 8 automatic triggers", self.id));
        }
        self.triggers = self.triggers.into_iter().map(|t| t.checked().map_err(|e| format!("scene {}: {e}", self.id))).collect::<Result<Vec<_>, _>>()?;
        let mut ids = std::collections::HashSet::new();
        for layer in &mut self.layers {
            if layer.id == 0 {
                return Err(format!("scene {}: layer id must be a positive integer", self.id));
            }
            if !ids.insert(layer.id) {
                return Err(format!("scene {}: duplicate layer id {}", self.id, layer.id));
            }
            layer.name = layer.name.trim().to_string();
            if layer.name.is_empty() {
                layer.name = format!("Layer {}", layer.id);
            }
            if !layer.opacity.is_finite() {
                return Err(format!("scene {}: layer {} opacity must be a finite number", self.id, layer.id));
            }
            layer.opacity = layer.opacity.clamp(0.0, 1.0);
            layer.transform = layer.transform.checked().map_err(|e| format!("scene {} layer {}: {e}", self.id, layer.id))?;
            if let Some(crop) = layer.crop {
                if ![crop.x, crop.y, crop.width, crop.height].iter().all(|v| v.is_finite()) || crop.width <= 0.0 || crop.height <= 0.0 {
                    return Err(format!("scene {} layer {}: crop must be a finite rectangle", self.id, layer.id));
                }
                layer.crop = Some(crop.checked());
            }
            match &mut layer.source {
                LayerSource::Capture { source } => {
                    *source = source.trim().to_string();
                    if source.is_empty() {
                        return Err(format!("scene {} layer {}: capture source is empty", self.id, layer.id));
                    }
                }
                LayerSource::Camera { device } => {
                    *device = device.trim().to_string();
                }
                LayerSource::Color { .. } => {}
                LayerSource::Text { text, size, align, font, .. } => {
                    if text.len() > 4096 {
                        return Err(format!("scene {} layer {}: text is too long (at most 4096 bytes)", self.id, layer.id));
                    }
                    if !size.is_finite() {
                        return Err(format!("scene {} layer {}: text size must be a finite number", self.id, layer.id));
                    }
                    *size = size.clamp(0.05, 2.0);
                    *align = (*align).min(2);
                    *font = font.trim().to_string();
                    if font.is_empty() {
                        *font = default_text_font();
                    }
                }
            }
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings { region: Some(Region { x: 0.1, y: 0.2, width: 0.5, height: 0.6 }), ..Default::default() }
    }

    #[test]
    fn default_scene_mirrors_source_and_region() {
        let s = settings();
        let scene = CaptureScene::from_settings(&s, "screen:1");
        assert_eq!(scene.id, DEFAULT_SCENE_ID);
        assert_eq!(scene.layers.len(), 1);
        assert_eq!(scene.layers[0].source, LayerSource::Capture { source: "screen:1".into() });
        assert_eq!(scene.layers[0].crop, s.region);
        assert!(scene.layers[0].transform.is_full());
        assert!(!scene.has_camera_layer());
    }

    #[test]
    fn validation_rejects_duplicate_ids_and_bad_values() {
        let mut scene = CaptureScene::from_settings(&Settings::default(), "synthetic");
        scene.layers.push(scene.layers[0].clone());
        assert!(scene.checked().unwrap_err().contains("duplicate layer id"));

        let mut scene = CaptureScene::from_settings(&Settings::default(), "synthetic");
        scene.id = 0;
        assert!(scene.checked().unwrap_err().contains("scene id"));

        let mut scene = CaptureScene::from_settings(&Settings::default(), "synthetic");
        scene.layers[0].source = LayerSource::Capture { source: "  ".into() };
        assert!(scene.checked().unwrap_err().contains("capture source is empty"));

        let mut scene = CaptureScene::from_settings(&Settings::default(), "synthetic");
        scene.layers[0].transform = LayerTransform { x: f32::NAN, ..Default::default() };
        assert!(scene.checked().unwrap_err().contains("finite"));
    }

    #[test]
    fn transform_maps_points_and_keeps_full_identity() {
        let full = LayerTransform::full();
        let (x, y) = full.map_to_canvas(0.25, 0.75, 1920, 1080);
        assert!((x - 0.25).abs() < 1e-6 && (y - 0.75).abs() < 1e-6);
        let t = LayerTransform { x: 0.25, y: 0.5, width: 0.5, height: 1.0, rotation: 0.0 };
        let (x, y) = t.map_to_canvas(0.5, 0.5, 100, 100);
        assert!((x - 0.25).abs() < 1e-6 && (y - 0.5).abs() < 1e-6);
        let (x, y) = t.map_to_canvas(0.0, 0.0, 100, 100);
        assert!((x - 0.0).abs() < 1e-6 && (y - 0.0).abs() < 1e-6);
        // Rotating the layer 90° clockwise around its centre sends a point right of centre down.
        let r = LayerTransform { x: 0.5, y: 0.5, width: 0.5, height: 0.5, rotation: 90.0 };
        let (x, y) = r.map_to_canvas(1.0, 0.5, 100, 100);
        assert!((x - 0.5).abs() < 1e-5 && (y - 0.75).abs() < 1e-5, "{x}, {y}");
    }

    #[test]
    fn inverse_transform_matches_forward_and_text_json_uses_defaults() {
        let t = LayerTransform { x: 0.3, y: 0.6, width: 0.4, height: 0.25, rotation: 35.0 };
        let (cx, cy) = t.map_to_canvas(0.2, 0.8, 1920, 1080);
        let (lx, ly) = t.map_from_canvas(cx, cy, 1920, 1080);
        assert!((lx - 0.2).abs() < 1e-5 && (ly - 0.8).abs() < 1e-5, "{lx}, {ly}");
        let source: LayerSource = serde_json::from_str(r#"{"type":"text","text":"Hello"}"#).unwrap();
        match source {
            LayerSource::Text { text, color, font, size, align, .. } => {
                assert_eq!(text, "Hello");
                assert_eq!(color, [255, 255, 255, 255]);
                assert!(!font.is_empty());
                assert!((size - 0.7).abs() < 1e-6);
                assert_eq!(align, 0);
            }
            other => panic!("unexpected source {other:?}"),
        }
    }

    #[test]
    fn scene_round_trips_through_json() {
        let mut scene = CaptureScene::from_settings(&Settings::default(), "synthetic");
        scene.layers.push(SceneLayer {
            id: 2,
            name: "Logo".into(),
            locked: true,
            source: LayerSource::Color { rgba: [255, 0, 0, 255] },
            transform: LayerTransform { x: 0.8, y: 0.8, width: 0.25, height: 0.25, rotation: 10.0 },
            opacity: 0.5,
            ..Default::default()
        });
        let scene = scene.checked().unwrap();
        assert!(scene.layers[1].locked, "a locked layer keeps its lock");
        let text = serde_json::to_string(&scene).unwrap();
        let back: CaptureScene = serde_json::from_str(&text).unwrap();
        assert_eq!(back, scene);
        let without_lock: CaptureScene = serde_json::from_str(r#"{"id":1,"layers":[{"id":1,"visible":true}]}"#).unwrap();
        assert!(!without_lock.layers[0].locked, "a layer from before locks is unlocked by default");
    }
}
