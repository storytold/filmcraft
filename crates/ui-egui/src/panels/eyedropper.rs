//! The Program monitor's eyedropper: it samples the half-scale, effect-off frame.

#![allow(dead_code)] // P3(monitors-w10): mn.A13, no reader yet

use craft_ui::canvas::CanvasTool;

use crate::FilmcraftApp;

/// The armed eyedropper's state (`app.eyedropper`).
#[derive(Clone, Debug, Default)]
pub struct EyedropperSession {}

/// Request the sampling frame while the eyedropper is armed.
pub fn prepare(app: &mut FilmcraftApp) {
    let _ = app;
    todo!("mn.A13")
}

/// The framework eyedropper tool while armed.
pub fn tool(app: &mut FilmcraftApp) -> Option<&mut dyn CanvasTool> {
    let _ = app;
    todo!("mn.A13")
}

/// Clear the armed state and the slot after a pick or a dismissal.
pub fn finish(app: &mut FilmcraftApp) {
    let _ = app;
    todo!("mn.A13")
}
