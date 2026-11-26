//! The File, Edit and Window menu commands that open dialogs or read menu state.

#![allow(dead_code)] // P3(dialogs-w3): dg.A4, no reader yet

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::FilmcraftApp;

/// Menu choices kept with the UI state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Extras {
    /// Whether waveforms follow the dynamic range of the clip.
    pub dynamic_waveforms: bool,
    // owed by dialogs-w11, graphics-w6, project-w9: test readers until they move to ui.inspect dialogs (sh.A22)
    /// The open menu dialog (None = closed).
    pub dialog: Option<crate::state::ClipDialogDraft>,
    // owed by dialogs-w11, graphics-w6, project-w9: test readers until they move to FrameOutput::opened (pf.C11a)
    /// Paths handed to the operating system's opener, newest last.
    pub opened: Vec<String>,
}

/// Route a menu command that opens a dialog; with `dialogs` false no picker opens.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value, dialogs: bool) -> Option<Result<Value, String>> {
    // owed by dialogs-w5: dg.A4, neutral until dialogs-w5 writes it
    let _ = (app, ctx, id, params, dialogs);
    None
}

/// The check mark of a menu command, when it has one.
pub(crate) fn checked(app: &FilmcraftApp, id: &str) -> Option<bool> {
    // owed by dialogs-w5: dg.A4, neutral until dialogs-w5 writes it
    let _ = (app, id);
    None
}

/// Whether the software renderer is in use.
pub(crate) fn software_renderer(app: &FilmcraftApp) -> bool {
    let _ = app;
    todo!("dg.A4")
}
