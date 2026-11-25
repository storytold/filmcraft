//! The framework About dialog.

#![allow(dead_code)] // P3(shell-w17): sh.A17, no reader yet

use craft_ui::patterns::form_dialogs::{AboutImage, AboutInfo, Credits};

use crate::FilmcraftApp;

/// Draw the dialog while it is open; true while it stays open.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) -> bool {
    let _ = (app, ui);
    todo!("sh.A17")
}

/// The one wordmark source.
pub(crate) fn wordmark() -> AboutImage {
    todo!("sh.A17")
}

/// The name, version and links the dialog shows.
pub(crate) fn info() -> AboutInfo {
    todo!("sh.A17")
}

/// The contributor credits.
pub(crate) fn credits() -> &'static Credits {
    todo!("sh.A17")
}
