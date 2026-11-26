//! The startup recovery offer.

#![allow(dead_code)] // P3(dialogs-w3): dg.A4, no reader yet

use crate::FilmcraftApp;

/// Offer the recovered projects, `remaining` of them still to ask about.
// owed by dialogs-w3: dg.A4 (the pilot app batch reaches it; dialogs-w3 writes the behaviour)
pub(crate) fn offer(app: &mut FilmcraftApp, ctx: &egui::Context, remaining: usize) {
    let _ = (app, ctx, remaining);
}

/// Every frame: take the offer's answer.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let _ = (app, ctx);
    todo!("dg.A4")
}
