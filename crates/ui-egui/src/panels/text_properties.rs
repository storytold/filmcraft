//! The Text Properties dialog of a graphic's text layer.

#![allow(dead_code)] // P3(graphics-w5): gr.A9, no reader yet

use filmcraft_project::EffectInstance;
use filmcraft_time::Tick;

use crate::FilmcraftApp;

/// Open the Text Properties dialog for `layer` of graphic `clip`, with `e` as its text effect at `mt`.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context, clip: u64, layer: usize, e: &EffectInstance, mt: Tick) {
    let _ = (app, ctx, clip, layer, e, mt);
    todo!("gr.A9")
}
