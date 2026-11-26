//! The Save changes prompts that stand before Close, Quit, Open and Revert.

use serde_json::Value;

use crate::FilmcraftApp;

/// What runs once the prompt is answered.
#[allow(dead_code)] // P3(dialogs-w10): dg.A5
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum After {
    /// Close the project.
    Close,
    /// Quit the app.
    Quit,
    /// Open a project.
    Open {
        /// The project to open.
        path: String,
        /// Whether to open it for editing.
        edit_after_open: bool,
    },
    /// Revert to the saved project.
    Revert,
}

/// An open prompt: its dialog id and what follows.
#[allow(dead_code)] // P3(dialogs-w10): dg.A5
pub(crate) struct SavePrompt {
    /// The prompt's dialog id.
    pub(crate) id: egui::Id,
    /// What runs once it is answered.
    pub(crate) after: After,
}

/// Routes the commands that need a prompt; `None` for `app.quit` (its only entry is
/// [`intercept_quit`]).
#[allow(dead_code)] // P3(dialogs-w10): dg.A5
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    // owed by dialogs-w10: dg.A5, neutral until dialogs-w10 writes it
    let _ = (app, ctx, id, params);
    None
}

/// Asks to save before opening `path`; `None` when nothing needs saving.
#[allow(dead_code)] // P3(dialogs-w10): dg.A5
// owed by dialogs-w10: dg.A5 (the pilot app batch reaches it; dialogs-w10 writes the behaviour)
pub(crate) fn ask_before_open(app: &mut FilmcraftApp, ctx: &egui::Context, path: &str, edit_after_open: bool) -> Option<Result<Value, String>> {
    let _ = (ctx, path, edit_after_open);
    // Without the prompt, unsaved changes are kept: the open is refused instead of discarding them.
    app.session.is_dirty().then(|| Err("the project has unsaved changes: save it first (the save prompt is not available yet)".into()))
}

/// Asks to save before quitting; true when the quit waits for the answer.
#[allow(dead_code)] // P3(dialogs-w10): dg.A5
pub(crate) fn intercept_quit(app: &mut FilmcraftApp, ctx: &egui::Context) -> bool {
    // owed by dialogs-w10: dg.A5, neutral until dialogs-w10 writes it
    let _ = (app, ctx);
    false
}

/// Takes the prompt's answer once per pass.
#[allow(dead_code)] // P3(dialogs-w10): dg.A5
pub(crate) fn pump(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let _ = (app, ctx);
    todo!("dg.A5")
}
