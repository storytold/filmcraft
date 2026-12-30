//! Capture layout templates: ready-made arrangements of the Screen and Camera tracks (screen plus
//! camera corner, side by side, vertical with camera, clean full screen) and user layouts saved
//! from a take. Applying one is one undoable edit that resizes the sequence and places the clips
//! with Motion and Capture Frame effects; media is never re-encoded.

use serde::{Deserialize, Serialize};

/// A normalized rectangle on the canvas (`x`, `y` top-left, `width`, `height` in 0..1) with a
/// corner radius as a fraction of the frame height.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LayoutRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub radius: f32,
}

impl Default for LayoutRect {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, width: 1.0, height: 1.0, radius: 0.0 }
    }
}

impl LayoutRect {
    fn checked(self, what: &str) -> Result<Self, String> {
        if ![self.x, self.y, self.width, self.height, self.radius].iter().all(|v| v.is_finite()) {
            return Err(format!("{what} must have finite numbers"));
        }
        let width = self.width.clamp(0.02, 1.0);
        let height = self.height.clamp(0.02, 1.0);
        Ok(Self { x: self.x.clamp(0.0, 1.0 - width), y: self.y.clamp(0.0, 1.0 - height), width, height, radius: self.radius.clamp(0.0, 0.25) })
    }
}

/// One stored capture layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureLayout {
    pub id: String,
    pub name: String,
    /// Output canvas; `None` keeps the sequence's current size.
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub screen: LayoutRect,
    /// Camera placement; `None` hides the camera track (Clean full screen, or integrated camera).
    pub camera: Option<LayoutRect>,
    /// Canvas background RGBA.
    pub background: [u8; 4],
    /// Optional safe-area margin as a fraction of the frame (0 = none).
    pub safe_area: f32,
    /// Set on the built-in layouts; user layouts never set it.
    #[serde(default)]
    pub built_in: bool,
}

impl Default for CaptureLayout {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            width: None,
            height: None,
            screen: LayoutRect::default(),
            camera: None,
            background: [15, 18, 24, 255],
            safe_area: 0.0,
            built_in: false,
        }
    }
}

pub fn builtin_layouts() -> Vec<CaptureLayout> {
    vec![
        CaptureLayout {
            id: "screen-camera-corner".into(),
            name: "Screen + camera corner".into(),
            width: Some(1920),
            height: Some(1080),
            screen: LayoutRect { x: 0.0, y: 0.0, width: 1.0, height: 1.0, radius: 0.0 },
            camera: Some(LayoutRect { x: 0.72, y: 0.05, width: 0.24, height: 0.24, radius: 0.04 }),
            built_in: true,
            ..Default::default()
        },
        CaptureLayout {
            id: "side-by-side".into(),
            name: "Side by side".into(),
            width: Some(1920),
            height: Some(1080),
            screen: LayoutRect { x: 0.02, y: 0.2, width: 0.6, height: 0.6, radius: 0.02 },
            camera: Some(LayoutRect { x: 0.65, y: 0.33, width: 0.33, height: 0.34, radius: 0.04 }),
            built_in: true,
            ..Default::default()
        },
        CaptureLayout {
            id: "vertical-camera".into(),
            name: "Vertical with camera".into(),
            width: Some(1080),
            height: Some(1920),
            screen: LayoutRect { x: 0.04, y: 0.16, width: 0.92, height: 0.291, radius: 0.015 },
            camera: Some(LayoutRect { x: 0.27, y: 0.62, width: 0.46, height: 0.259, radius: 0.05 }),
            built_in: true,
            ..Default::default()
        },
        CaptureLayout {
            id: "clean-full-screen".into(),
            name: "Clean full screen".into(),
            width: None,
            height: None,
            screen: LayoutRect::default(),
            camera: None,
            built_in: true,
            ..Default::default()
        },
    ]
}

impl CaptureLayout {
    pub fn checked(mut self) -> Result<Self, String> {
        self.id = self.id.trim().to_string();
        if self.id.is_empty() || self.id.len() > 80 || self.id.chars().any(|c| c.is_control()) {
            return Err("layout id must be 1..=80 printable characters".into());
        }
        self.name = self.name.trim().to_string();
        if self.name.is_empty() || self.name.len() > 120 || self.name.chars().any(|c| c.is_control()) {
            return Err("layout name must be 1..=120 printable characters".into());
        }
        self.width = self.width.map(|w| (w.clamp(16, 3840) & !1).max(2));
        self.height = self.height.map(|h| (h.clamp(16, 2160) & !1).max(2));
        if self.width.is_some() != self.height.is_some() {
            return Err("layout width and height must be given together".into());
        }
        self.screen = self.screen.checked("screen placement")?;
        self.camera = match self.camera {
            Some(c) => Some(c.checked("camera placement")?),
            None => None,
        };
        if !self.safe_area.is_finite() {
            return Err("safe area must be a finite number".into());
        }
        self.safe_area = self.safe_area.clamp(0.0, 0.25);
        self.built_in = false;
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_stay_inside_the_canvas_and_validate() {
        for layout in builtin_layouts() {
            assert!(layout.screen.x >= 0.0 && layout.screen.y >= 0.0);
            assert!(layout.screen.x + layout.screen.width <= 1.0001);
            assert!(layout.screen.y + layout.screen.height <= 1.0001);
            if let Some(c) = layout.camera {
                assert!(c.x + c.width <= 1.0001 && c.y + c.height <= 1.0001, "{} camera leaves the canvas", layout.name);
            }
            layout.checked().expect("built-in layout is valid");
        }
        let vertical = builtin_layouts().into_iter().find(|l| l.id == "vertical-camera").unwrap();
        assert_eq!((vertical.width, vertical.height), (Some(1080), Some(1920)));
    }

    #[test]
    fn user_layouts_clamp_and_refuse_bad_values() {
        let bad = CaptureLayout { id: "x".into(), name: "Mine".into(), screen: LayoutRect { x: f32::NAN, ..Default::default() }, ..Default::default() };
        assert!(bad.checked().is_err());
        let clamped = CaptureLayout {
            id: "mine".into(),
            name: " Mine ".into(),
            width: Some(1001),
            height: Some(565),
            screen: LayoutRect { x: 0.9, y: 0.9, width: 0.5, height: 0.5, radius: 1.0 },
            camera: Some(LayoutRect { x: 0.8, y: 0.8, width: 0.4, height: 0.4, radius: 0.0 }),
            safe_area: 5.0,
            ..Default::default()
        }
        .checked()
        .unwrap();
        assert_eq!(clamped.name, "Mine");
        assert!(clamped.screen.x + clamped.screen.width <= 1.0001);
        assert!(clamped.screen.width >= 0.02 && clamped.safe_area <= 0.25);
        assert_eq!((clamped.width, clamped.height), (Some(1000), Some(564)));
    }
}
