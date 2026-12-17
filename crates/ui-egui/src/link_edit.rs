//! Clip ▸ Edit in EffectCraft from the interface: save first, then run, and say why a refusal.

use serde_json::Value;

use crate::FilmcraftApp;

/// Engine id of the command.
pub(crate) const EDIT_IN: &str = "link.editIn";

/// Run `link.editIn` for a menu, a key or the clip menu.
///
/// The result movie goes next to the project file, so an unsaved project is saved first: ask where
/// (Save As), then run on the selection that was current when the command started. A cancelled
/// dialog cancels the command and says so in the status line. The check comes first: a call the
/// command would refuse anyway (nothing selected) must not ask for a file name. An automation call
/// (`engine.execute`) never opens a dialog; the command refuses an unsaved project itself.
pub(crate) fn invoke(app: &mut FilmcraftApp, ctx: &egui::Context, params: Value) -> Result<Value, String> {
    let result =
        if app.session.path.is_none() && !app.engine_call && app.session.is_enabled(EDIT_IN) { save_first(app, ctx, params) } else { run(app, params) };
    if let Err(why) = &result {
        report(app, why);
    }
    result
}

fn run(app: &mut FilmcraftApp, params: Value) -> Result<Value, String> {
    app.session.execute(EDIT_IN, params).map_err(|e| e.to_string())
}

/// A failed `link.editIn` must be seen wherever it started, so the status line says why. While a
/// Craft Link dialog is up (EffectCraft is starting, a choice is waiting) that dialog is the
/// message and the status line stays as it is.
fn report(app: &mut FilmcraftApp, why: &str) {
    if app.hooks.dialog_label.as_ref().is_some_and(|label| label().is_some()) {
        return;
    }
    app.ui.status = why.to_string();
}

fn save_first(app: &mut FilmcraftApp, ctx: &egui::Context, params: Value) -> Result<Value, String> {
    let selection = app.session.state.selection.clone();
    app.save_project_dialog(
        ctx,
        "file.save",
        Some(Box::new(move |app, saved| {
            match saved {
                // The save failed. Its message is already on the status line.
                Some(Err(_)) => return,
                Some(Ok(_)) if app.session.path.is_some() => {}
                _ => {
                    app.ui.status = tl!("Edit in EffectCraft cancelled").to_string();
                    return;
                }
            }
            // Saving does not move the selection, but the user may have clicked while the dialog was
            // open. The command must link the clip that was selected when it started.
            if app.session.state.selection != selection {
                app.session.state.selection = selection;
            }
            if let Err(why) = run(app, params) {
                report(app, &why);
            }
        })),
    )
}
