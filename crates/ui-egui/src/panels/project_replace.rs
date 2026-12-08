//! Confirmation before New, Demo, or Template replaces an unsaved project.

use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::ClipDialogDraft;

/// Ask before a project-creation command replaces unsaved work. `None` lets the original command
/// run immediately when there is nothing to save or discard.
pub fn route(app: &mut FilmcraftApp, command: &str, params: &Value) -> Option<Result<Value, String>> {
    if command == "file.newProjectFromTemplate" && params.get("template").and_then(Value::as_str).is_none() {
        return None;
    }

    // A view-only change on the never-saved empty placeholder has no project contents to lose.
    // Identify that document by its path and contents, never by its user-visible name.
    let empty_placeholder = app.session.path.is_none() && app.session.project.items.is_empty() && app.session.project.sequences().next().is_none();
    if !app.session.has_unsaved_changes() || empty_placeholder {
        return None;
    }

    app.ui.clip_dialog =
        Some(ClipDialogDraft { command: command.into(), params: params.clone(), info: json!({"project": app.session.document_epoch}), error: String::new() });
    Some(Ok(json!({"dialog": "replaceProject"})))
}
