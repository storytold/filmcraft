//! The controls bar under a monitor's picture.

#![allow(dead_code)] // P3(monitors-w11): mn.A6, no reader yet

use crate::FilmcraftApp;
use crate::panels::monitor::Which;
use crate::panels::monitor_time::StripCtx;

/// The controls `Bar` of `which`, `rect_width` wide, over the time strip `strip`.
pub(crate) fn controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, rect_width: f32, strip: &StripCtx) {
    let _ = (app, ui, which, rect_width, strip);
    todo!("mn.A6")
}
