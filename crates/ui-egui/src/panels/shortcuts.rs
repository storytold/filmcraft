//! The framework Keyboard Shortcuts dialog.

#![allow(dead_code)] // P3(shell-w14): sh.A17, no reader yet

use serde_json::Value;

use crate::FilmcraftApp;

/// Open the dialog; answers `{"dialog": ..}`.
pub(crate) fn open(app: &mut FilmcraftApp) -> Result<Value, String> {
    let _ = app;
    todo!("sh.A17")
}

/// Draw the dialog while it is open; true while it stays open.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) -> bool {
    let _ = (app, ui);
    todo!("sh.A17")
}
