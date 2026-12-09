//! Save decisions before replacing or closing the current project.

use craft::host::{PickRequest, Picked};
use craft::quit::{CloseAnswer, CloseGuard, CloseScope, GuardStep};
use craft::ui::dialog::{DialogId, HostedUnsavedChangesDialog, UnsavedChangesDialog};
use serde_json::{Value, json};

use crate::{FilmcraftApp, state::Mode};

/// The operation waiting for the decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum After {
    /// Close the project.
    Close,
    /// Quit the application.
    Quit,
    /// Open the selected project.
    Open {
        /// Project path.
        path: String,
        /// Switch from Home to editing after opening.
        edit_after_open: bool,
    },
    /// Restore the saved project.
    Revert,
    /// Start the project a Home card's command starts: `file.newProject` or `file.openDemoProject`.
    Start(&'static str),
}

/// The decision and its pending operation.
pub(crate) struct SavePrompt {
    guard: CloseGuard<u64>,
    /// The hosted dialog's identity.
    pub(crate) id: DialogId,
    /// The operation awaiting the answer.
    pub(crate) after: After,
    /// The project was just saved to a new file; the next pass goes on with `after`.
    saved: bool,
}

fn scope_of(after: &After) -> CloseScope {
    match after {
        After::Quit => CloseScope::Quit,
        After::Revert => CloseScope::Revert,
        After::Close | After::Open { .. } | After::Start(_) => CloseScope::Close,
    }
}

/// Opens a first prompt for `after`, guarded by the current document epoch.
fn ask(app: &mut FilmcraftApp, ctx: &egui::Context, after: After) {
    let guard = CloseGuard::new(scope_of(&after), [app.session.document_epoch]);
    open(app, ctx, after, guard, None);
}

/// Opens the prompt for `after` with `guard`, replacing any open prompt. The prompt gets a fresh identity, so an
/// answer to an earlier prompt is rejected; the guard's epoch carries over.
fn open(app: &mut FilmcraftApp, ctx: &egui::Context, after: After, guard: CloseGuard<u64>, reason: Option<String>) {
    let scope = scope_of(&after);
    let name = app.session.project.name.clone();
    let key = match &after {
        After::Close => "closeProject",
        After::Quit => "quit",
        After::Open { .. } => "openProject",
        After::Revert => "revert",
        After::Start(command) => command.trim_start_matches("file."),
    };
    let mut dialog = UnsavedChangesDialog::new(scope, &name).automation_key(key);
    if scope != CloseScope::Revert {
        // Production's Save Project stood 360 points across, less its margins.
        dialog = dialog
            .title(tl!("Save Project"))
            .message(tlf!("Save changes to “{name}” before closing?", name))
            .box_width(craft::ui::contract::LeastWidth::Points(344));
    }
    if let Some(reason) = reason {
        dialog = dialog.reason(reason);
    }
    let host = super::dialogs::host(ctx);
    if let Some(old) = app.save_prompt.take() {
        host.with(|h| {
            h.cancel_by_id(ctx, old.id);
            h.take_by_id::<HostedUnsavedChangesDialog>(old.id);
        });
    }
    let id = host.with(|h| h.open(HostedUnsavedChangesDialog::new(dialog)));
    app.save_prompt = Some(SavePrompt { guard, after, id, saved: false });
}

/// Routes commands that require a save decision.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    if id == "file.open" {
        return params.get("path").and_then(Value::as_str).and_then(|path| ask_before_open(app, ctx, path, false));
    }
    if !params.as_object().is_none_or(|p| p.is_empty()) || !app.session.is_dirty() {
        return None;
    }
    match id {
        "file.closeProject" | "file.closeAllProjects" => {
            ask(app, ctx, After::Close);
            Some(Ok(json!({"dialog": "closeProject"})))
        }
        "file.revert" => {
            if app.session.path.is_none() {
                return Some(Err("the project has not been saved yet".into()));
            }
            ask(app, ctx, After::Revert);
            Some(Ok(json!({"dialog": "revert"})))
        }
        _ => None,
    }
}

/// Asks before replacing a dirty project, or returns `None` when it is clean.
pub(crate) fn ask_before_open(app: &mut FilmcraftApp, ctx: &egui::Context, path: &str, edit_after_open: bool) -> Option<Result<Value, String>> {
    if !app.session.is_dirty() {
        return None;
    }
    ask(app, ctx, After::Open { path: path.into(), edit_after_open });
    Some(Ok(json!({"dialog": "openProject"})))
}

/// Asks before a Home card's `command` starts a project in place of a dirty one, or returns `None` when it is clean.
pub(crate) fn ask_before_start(app: &mut FilmcraftApp, ctx: &egui::Context, command: &'static str) -> Option<Result<Value, String>> {
    if !app.session.is_dirty() {
        return None;
    }
    ask(app, ctx, After::Start(command));
    Some(Ok(json!({"dialog": command.trim_start_matches("file.")})))
}

/// Holds a window close until the save decision is answered.
pub(crate) fn intercept_quit(app: &mut FilmcraftApp, ctx: &egui::Context) -> bool {
    if app.quit_confirmed || !app.session.is_dirty() {
        return false;
    }
    if !app.save_prompt.as_ref().is_some_and(|p| p.after == After::Quit) {
        ask(app, ctx, After::Quit);
    }
    true
}

fn retry(app: &mut FilmcraftApp, ctx: &egui::Context, mut prompt: SavePrompt, reason: Option<String>) {
    prompt.guard.retry_after_failure();
    if let Some(ref error) = reason {
        app.ui.status = error.clone();
    }
    open(app, ctx, prompt.after, prompt.guard, reason);
}

fn finish(app: &mut FilmcraftApp, ctx: &egui::Context, after: After) {
    match after {
        After::Close => match app.session.execute("file.closeProject", json!({"force": true})) {
            Ok(_) => app.show_home_without_project(),
            Err(e) => app.ui.status = e.to_string(),
        },
        After::Quit => {
            if app.session.is_dirty()
                && let Err(e) = app.session.execute("file.closeProject", json!({"force": true}))
            {
                app.ui.status = e.to_string();
            }
            app.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Saved, or the user chose to discard the changes: either way `force`, for nothing is left to keep.
        After::Open { path, edit_after_open } => match app.session.execute("file.open", json!({"path": path, "force": true})) {
            Ok(_) if edit_after_open => app.ui.mode = Mode::Edit,
            Ok(_) => {}
            Err(e) => app.ui.status = e.to_string(),
        },
        After::Revert => {}
        After::Start(command) => match app.session.execute(command, json!({"force": true})) {
            // From Home, the editor shows the project.
            Ok(_) if app.ui.mode == Mode::Home => app.ui.mode = Mode::Edit,
            Ok(_) => {}
            Err(e) => app.ui.status = e.to_string(),
        },
    }
}

/// Takes this pass's answer and advances the pending operation once.
pub(crate) fn pump(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(mut prompt) = app.save_prompt.take() else { return };
    let host = super::dialogs::host(ctx);
    if prompt.guard.current().is_some_and(|epoch: &u64| *epoch != app.session.document_epoch) {
        if let Some(epoch) = prompt.guard.current().copied() {
            prompt.guard.forget(&epoch);
        }
        host.with(|h| {
            h.cancel_by_id(ctx, prompt.id);
            h.take_by_id::<HostedUnsavedChangesDialog>(prompt.id);
        });
        return;
    }
    if prompt.saved {
        // Something changed it again since.
        if app.session.is_dirty() {
            retry(app, ctx, prompt, None);
        } else {
            prompt.guard.saved();
            finish(app, ctx, prompt.after);
        }
        return;
    }
    let blocked = if app.session.path.is_some() {
        None
    } else if app.pending_pick() {
        Some(tl!("A file dialog is already open"))
    } else if !craft::host::Host::try_of_ctx(ctx).is_some_and(|h| h.files().can_pick() || h.files().browser_saves()) {
        Some(tl!("A save dialog is unavailable"))
    } else {
        None
    };
    let answer = host.with(|h| {
        if let Some(dialog) = h.get_mut_by_id::<HostedUnsavedChangesDialog>(prompt.id) {
            dialog.set_save_blocked(blocked.map(Into::into));
        }
        h.take_by_id::<HostedUnsavedChangesDialog>(prompt.id)
    });
    let Some(answer) = answer else {
        app.save_prompt = Some(prompt);
        return;
    };
    let answer = answer.ok().map_or(CloseAnswer::Cancel, |a| a.answer);
    match prompt.guard.answer(answer) {
        GuardStep::Save(epoch) if app.session.path.is_none() => {
            if app.pending_pick() {
                retry(app, ctx, prompt, Some(tl!("A file dialog is already open").into()));
                return;
            }
            let request = PickRequest::save("project").file_name(format!("{}.fcproj", app.session.project.name)).filter(tl!("FilmCraft Project"), &["fcproj"]);
            let context = ctx.clone();
            app.save_prompt = Some(prompt);
            // In a browser, which picks no save path, this saves at once, as File ▸ Save As does.
            let asked = app.pick_save(ctx, request, "/projects", move |app, picked| {
                // A late answer finishes the newest prompt of the document it was asked for, whichever prompt asked.
                if app.session.document_epoch != epoch || !app.save_prompt.as_ref().is_some_and(|p| p.guard.current() == Some(&epoch)) {
                    return;
                }
                let Some(mut prompt) = app.save_prompt.take() else { return };
                let result = if picked.records_file() {
                    picked.first_path().map(|path| app.session.execute("file.saveAs", json!({"path": path.to_string_lossy()})).map_err(|e| e.to_string()))
                } else {
                    None
                };
                match result {
                    // A web page hosting the app hears between passes of the file the project now saves to, so the
                    // project stays open until the next one.
                    Some(Ok(_)) if !app.session.is_dirty() => {
                        prompt.saved = true;
                        app.save_prompt = Some(prompt);
                        context.request_repaint();
                    }
                    Some(Err(e)) => retry(app, &context, prompt, Some(e)),
                    _ => {
                        let reason = match picked {
                            Picked::Unavailable(e) | Picked::Failed(e) => Some(e),
                            _ => None,
                        };
                        retry(app, &context, prompt, reason);
                    }
                }
            });
            if let Err(e) = asked {
                app.ui.status = e;
            }
        }
        GuardStep::Save(_) => match app.session.execute("file.save", json!({})) {
            Ok(_) if !app.session.is_dirty() => {
                prompt.guard.saved();
                finish(app, ctx, prompt.after);
            }
            Ok(_) => retry(app, ctx, prompt, None),
            Err(e) => retry(app, ctx, prompt, Some(e.to_string())),
        },
        GuardStep::Discard(_) => {
            if prompt.after == After::Revert
                && let Err(e) = app.session.execute("file.revert", json!({}))
            {
                app.ui.status = e.to_string();
            }
            prompt.guard.discarded();
            finish(app, ctx, prompt.after);
        }
        GuardStep::Finished => finish(app, ctx, prompt.after),
        GuardStep::Cancelled => {}
        GuardStep::Ask(_) => app.save_prompt = Some(prompt),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_command_with_a_save_prompt_can_be_bound() {
        super::super::clip_dialogs::tests::assert_dialog_commands_bindable(
            "save prompts",
            |id| matches!(id, "file.closeProject" | "file.closeAllProjects" | "file.open" | "file.revert"),
            &[],
        );
    }
}
