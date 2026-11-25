//! Sequence tabs in the Timeline group header (tl.A9).

use craft::ui::tabs::DocumentTabsEvent;

use crate::FilmcraftApp;

/// Applies the events the sequence tabs reported.
#[allow(dead_code)] // P3(timeline-w16): tl.A9
pub fn apply(app: &mut FilmcraftApp, ctx: &egui::Context, events: Vec<DocumentTabsEvent<u64>>) {
    let _ = (app, ctx, events);
    todo!("tl.A9")
}
