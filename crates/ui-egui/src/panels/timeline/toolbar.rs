//! The Timeline's toolbar host slot (tl.A7).

use craft::timeline::ui::TimelineToolbar;
use egui::{Response, Ui};

use crate::FilmcraftApp;

/// Nests the toolbar's host slot.
#[allow(dead_code)] // P3(timeline-w14): tl.A7
pub(crate) fn nest(ui: &mut Ui) {
    let _ = ui;
    todo!("tl.A7")
}

/// Handles what the toolbar reported.
#[allow(dead_code)] // P3(timeline-w14): tl.A7
pub(crate) fn after(app: &mut FilmcraftApp, toolbar: &TimelineToolbar) {
    let _ = (app, toolbar);
    todo!("tl.A7")
}

/// The Timeline settings popover opened from `opener`.
#[allow(dead_code)] // P3(timeline-w14): tl.A7
pub(crate) fn settings(app: &mut FilmcraftApp, ui: &mut Ui, opener: &Response) {
    let _ = (app, ui, opener);
    todo!("tl.A7")
}
