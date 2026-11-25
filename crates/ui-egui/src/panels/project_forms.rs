//! The Project panel's form dialogs, one `FormOwner` per form.

#![allow(dead_code)] // P3(project-w6): pj.A3, no reader yet

use crate::FilmcraftApp;

/// Open the Freeform View options form.
pub(crate) fn open_freeform_options(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let _ = (app, ctx);
    todo!("pj.A3")
}

/// Open the Save Arrangement form for bin `bin`, `width` points wide.
pub(crate) fn open_save_arrangement(app: &mut FilmcraftApp, ctx: &egui::Context, bin: u64, width: f32) {
    let _ = (app, ctx, bin, width);
    todo!("pj.A3")
}
