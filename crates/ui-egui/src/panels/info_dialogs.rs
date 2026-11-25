//! The information dialogs: properties, source settings and reports.

#![allow(dead_code)] // P3(dialogs-w5): dg.A4, no reader yet

use serde_json::Value;

use crate::FilmcraftApp;

/// Open the Properties dialog for `info`.
pub(crate) fn open_properties(app: &mut FilmcraftApp, ctx: &egui::Context, info: &Value) {
    let _ = (app, ctx, info);
    todo!("dg.A4")
}

/// Open the Source Settings dialog.
pub(crate) fn open_source_settings(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let _ = (app, ctx);
    todo!("dg.A4")
}

/// Open the report dialog.
pub(crate) fn open_report(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let _ = (app, ctx);
    todo!("dg.A4")
}

/// Every frame: take the open dialogs' answers.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let _ = (app, ctx);
    todo!("dg.A4")
}
