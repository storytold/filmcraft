//! The Show/Hide Tracks dialog of the Audio Track Mixer.

#![allow(dead_code)] // P3(audio-w7): au.A27, no reader yet

use craft_ui::dialog::{DialogId, DialogResult, DialogStack, StackDialog};
use serde_json::Value;

use crate::FilmcraftApp;

/// The dialog (key `mixer.showHide`); its result is the hidden strips' labels.
pub(crate) struct ShowHideTracksDialog {}

impl StackDialog for ShowHideTracksDialog {
    type Result = Vec<String>;

    fn id(&self) -> DialogId {
        todo!("au.A27")
    }

    fn show(&mut self, ui: &mut egui::Ui, stack: &DialogStack) -> Option<DialogResult<Self::Result>> {
        let _ = (ui, stack);
        todo!("au.A27")
    }
}

/// Show the mixer and open the dialog unless it is open; answers `{"dialog": "showHideTracks"}`.
// owed by audio-w7: au.A27 (the pilot app batch reaches it; audio-w7 writes the behaviour)
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Value {
    let _ = (app, ctx);
    // No dialog opens, so the reply names none.
    Value::Null
}

/// Every frame: write each reported hidden list to `app.ui.mixer_hidden`.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let _ = (app, ctx);
    todo!("au.A27")
}
