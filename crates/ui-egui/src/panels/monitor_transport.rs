//! The transport row under a monitor.

#![allow(dead_code)] // P3(monitors-w7): mn.A9, no reader yet

use crate::FilmcraftApp;
use crate::panels::monitor::Which;

/// The transport row of `which`.
pub(crate) fn row(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which) {
    let _ = (app, ui, which);
    todo!("mn.A9")
}

/// The transport bar settings with the buttons in `hidden` hidden.
pub(crate) fn settings(hidden: &[String], which: Which) -> craft::timeline::ui::TransportBarSettings {
    let _ = (hidden, which);
    todo!("mn.A9")
}

/// The ids of the hidden buttons after an edit: walks `saved` in order, drops the known ids
/// `edited` no longer hides and appends the newly hidden ones in bar order; unknown saved ids
/// keep their place.
pub(crate) fn hidden_ids(saved: &[String], edited: &craft::timeline::ui::TransportBarSettings, which: Which) -> Vec<String> {
    let _ = (saved, edited, which);
    todo!("mn.A9")
}

/// Whether looping is on for `which`.
pub(crate) fn loop_on(app: &FilmcraftApp, which: Which) -> bool {
    let _ = (app, which);
    todo!("mn.A9")
}
