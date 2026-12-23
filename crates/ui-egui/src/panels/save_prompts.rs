//! Save decisions before replacing or closing the current project.

use std::sync::Arc;

use craft::host::{PickRequest, Picked};
use craft::quit::{CloseAnswer, CloseGuard, CloseScope, GuardStep};
use craft::ui::dialog::{DialogId, DialogResult, HostedUnsavedChangesDialog, PromptChoice, StandardPrompt, UnsavedChangesDialog};
use serde_json::{Value, json};

use crate::panels::{new_project, voiceover};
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
        /// Media to import once the project is open.
        media: Vec<String>,
    },
    /// Restore the saved project.
    Revert,
    /// Start the project this command starts: `file.openDemoProject`.
    Start(&'static str),
    /// Create the project the New Project form asked for.
    Create(Arc<new_project::Request>),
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

/// The question about a voice-over take that could not be saved.
pub(crate) struct TakePrompt {
    id: DialogId,
    /// The operation awaiting the answer.
    after: After,
    /// The take it is about: a newer one is not the answer's to drop.
    take: u64,
}

fn scope_of(after: &After) -> CloseScope {
    match after {
        After::Quit => CloseScope::Quit,
        After::Revert => CloseScope::Revert,
        After::Close | After::Open { .. } | After::Start(_) | After::Create(_) => CloseScope::Close,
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
        After::Create(_) => "newProject.save",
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

/// Routes commands that require a save decision. `menu`: the command comes from the interface, not `engine.execute`.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value, menu: bool) -> Option<Result<Value, String>> {
    if !menu && let Err(e) = voiceover::end_take_before(app, id, params) {
        return Some(Err(e));
    }
    if id == "file.open" {
        return params.get("path").and_then(Value::as_str).and_then(|path| ask_before_open(app, ctx, path, false, Vec::new()));
    }
    if !params.as_object().is_none_or(|p| p.is_empty()) {
        return None;
    }
    let after = match id {
        "file.closeProject" | "file.closeAllProjects" => Some(After::Close),
        "file.revert" if app.session.path.is_some() => Some(After::Revert),
        "file.openDemoProject" if menu => Some(After::Start("file.openDemoProject")),
        _ => None,
    };
    // The saved take is a change to ask about.
    if let Some(after) = after
        && !end_take(app, ctx, after)
    {
        return Some(Ok(json!({"dialog": "voiceoverTake"})));
    }
    if !app.session.is_dirty() {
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
        // A script is not asked: the engine keeps a copy of the changes or refuses.
        "file.openDemoProject" if menu => {
            ask(app, ctx, After::Start("file.openDemoProject"));
            Some(Ok(json!({"dialog": "openDemoProject"})))
        }
        _ => None,
    }
}

/// Asks before replacing a dirty project, or returns `None` when it is clean. Once the project at `path` is open,
/// `media` is imported into it.
pub(crate) fn ask_before_open(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    path: &str,
    edit_after_open: bool,
    media: Vec<String>,
) -> Option<Result<Value, String>> {
    let after = After::Open { path: path.into(), edit_after_open, media };
    if !filmcraft_engine::voiceover::nothing_to_open(&app.session, path) && !end_take(app, ctx, after.clone()) {
        return Some(Ok(json!({"dialog": "voiceoverTake"})));
    }
    if !app.session.is_dirty() {
        return None;
    }
    ask(app, ctx, after);
    Some(Ok(json!({"dialog": "openProject"})))
}

/// Asks before `request`'s project replaces a dirty one.
pub(crate) fn ask_before_create(app: &mut FilmcraftApp, ctx: &egui::Context, request: Arc<new_project::Request>) {
    ask(app, ctx, After::Create(request));
}

/// Whether a save prompt still holds `request`.
pub(crate) fn waiting_to_create(app: &FilmcraftApp, request: &Arc<new_project::Request>) -> bool {
    let waiting = [app.save_prompt.as_ref().map(|prompt| &prompt.after), app.take_prompt.as_ref().map(|prompt| &prompt.after)];
    waiting.into_iter().flatten().any(|after| matches!(after, After::Create(held) if Arc::ptr_eq(held, request)))
}

/// Ends a voice-over take in progress before `after`, which would lose it. Returns whether `after` can go on: when the
/// take can't be saved, this asks whether to discard it, and `after` waits for the answer.
pub(crate) fn end_take(app: &mut FilmcraftApp, ctx: &egui::Context, after: After) -> bool {
    // Given up already, for the operation whose save prompt is open.
    if app.save_prompt.is_some() && given_up(app) {
        return true;
    }
    app.take_given_up = None;
    let Err(error) = voiceover::end_take(app) else { return true };
    app.ui.status = error.clone();
    // A take that ended without being placed (its input failed, its track is gone) is in the file the error names.
    let take = app.session.voiceover.take();
    if let Some(take) = take {
        if let Some(old) = app.take_prompt.take() {
            withdraw(ctx, old.id);
        }
        let prompt = StandardPrompt::custom(error)
            .title(tl!("The voice-over take is not saved"))
            .button(PromptChoice::Proceed, tl!("Discard take"))
            .button(PromptChoice::Cancel, tl!("Cancel"))
            .default_choice(PromptChoice::Cancel)
            .automation_key("voiceover.unsaved")
            .instance("voiceover.unsaved");
        let id = super::dialogs::host(ctx).with(|h| h.open(prompt));
        app.take_prompt = Some(TakePrompt { id, after, take });
    }
    take.is_none()
}

/// Closes [`end_take`]'s question unanswered.
fn withdraw(ctx: &egui::Context, id: DialogId) {
    super::dialogs::host(ctx).with(|h| {
        h.cancel_by_id(ctx, id);
        h.take_by_id::<StandardPrompt>(id);
    });
}

/// Whether the user gave up the take there is.
fn given_up(app: &FilmcraftApp) -> bool {
    app.take_given_up.is_some() && app.take_given_up == app.session.voiceover.take()
}

/// Runs `leave`, which leaves the project. A take given up for it is dropped once that succeeds, not before: when it
/// fails, the project and the take are still there.
fn leaving<T, E>(app: &mut FilmcraftApp, leave: impl FnOnce(&mut FilmcraftApp) -> Result<T, E>) -> Result<T, E> {
    let drop_take = given_up(app);
    app.session.voiceover.given_up = drop_take;
    let left = leave(app);
    app.session.voiceover.given_up = false;
    if drop_take
        && left.is_ok()
        && let Err(e) = voiceover::discard_take(app)
    {
        app.ui.status = e;
    }
    left
}

fn revert(app: &mut FilmcraftApp) {
    if let Err(e) = leaving(app, |app| app.session.execute("file.revert", json!({}))) {
        app.ui.status = e.to_string();
    }
}

/// Takes the answer to [`end_take`]'s question.
fn pump_take(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(prompt) = app.take_prompt.take() else { return };
    if app.session.voiceover.take() != Some(prompt.take) {
        // Saved or discarded meanwhile, by a script.
        withdraw(ctx, prompt.id);
        return;
    }
    let Some(answer) = super::dialogs::host(ctx).with(|h| h.take_by_id::<StandardPrompt>(prompt.id)) else {
        app.take_prompt = Some(prompt);
        return;
    };
    if !matches!(answer, DialogResult::Ok(answer) if answer.choice == PromptChoice::Proceed) {
        return;
    }
    app.take_given_up = Some(prompt.take);
    if app.session.is_dirty() {
        ask(app, ctx, prompt.after);
    } else if prompt.after == After::Revert {
        revert(app);
    } else {
        finish(app, ctx, prompt.after, false);
    }
}

/// Holds a window close until the save decision is answered.
pub(crate) fn intercept_quit(app: &mut FilmcraftApp, ctx: &egui::Context) -> bool {
    if app.quit_confirmed {
        return false;
    }
    // The question about the take is the same one: its answer now quits.
    let take = app.session.voiceover.take();
    if let Some(prompt) = app.take_prompt.as_mut().filter(|prompt| take == Some(prompt.take)) {
        prompt.after = After::Quit;
        return true;
    }
    if !end_take(app, ctx, After::Quit) {
        return true;
    }
    if !app.session.is_dirty() {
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

/// Goes on with `after`. `discard`: the user chose Don't Save. Otherwise the project was saved, and a change that arrives
/// since (a mask-tracking key, which the engine applies as the command starts) is not theirs to lose: the engine keeps a
/// copy of it or refuses, and a refusal asks again.
fn finish(app: &mut FilmcraftApp, ctx: &egui::Context, after: After, discard: bool) {
    if after == After::Revert {
        return; // done by `revert`
    }
    // A take a script started since the question ends as any other before the window closes: saved, or asked about.
    if after == After::Quit && app.session.voiceover.recording() && !given_up(app) {
        if !end_take(app, ctx, After::Quit) {
            return;
        }
        if !discard && app.session.is_dirty() {
            ask(app, ctx, after); // the take was placed in the project just saved
            return;
        }
    }
    let result = leaving(app, |app| match &after {
        After::Close => app.session.execute("file.closeProject", json!({"force": discard})),
        After::Revert => Ok(Value::Null),
        After::Quit => {
            if app.session.is_dirty()
                && let Err(e) = app.session.execute("file.closeProject", json!({"force": true}))
            {
                app.ui.status = e.to_string();
            }
            Ok(Value::Null)
        }
        After::Open { path, .. } => app.session.execute("file.open", json!({"path": path, "force": discard})),
        After::Start(command) => app.session.execute(command, json!({"force": discard})),
        After::Create(request) => request.create(app, discard),
    });
    match (result, after) {
        (_, After::Quit) => {
            app.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        (Ok(_), After::Close) => app.show_home_without_project(),
        (Ok(_), After::Open { edit_after_open, media, .. }) => {
            if edit_after_open {
                app.ui.mode = Mode::Edit;
            }
            app.import_paths(ctx, media);
        }
        // From Home, the editor shows the project.
        (Ok(_), After::Start(_)) if app.ui.mode == Mode::Home => app.ui.mode = Mode::Edit,
        (Ok(_), After::Create(request)) => request.finish(app, Ok(())),
        (Ok(_), _) => {}
        (Err(filmcraft_engine::EngineError::UnsavedChanges(_)), after) => ask(app, ctx, after),
        // The form is open behind the prompt and shows why.
        (Err(e), After::Create(request)) => request.finish(app, Err(e.to_string())),
        (Err(e), _) => app.ui.status = e.to_string(),
    }
}

/// Takes this pass's answer and advances the pending operation once.
pub(crate) fn pump(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let asked = app.save_prompt.is_some() || app.take_prompt.is_some();
    pump_take(app, ctx);
    advance(app, ctx);
    if app.save_prompt.is_none() {
        app.take_given_up = None; // cancelled, or over
    }
    if asked && app.save_prompt.is_none() && app.take_prompt.is_none() && !app.os_files.is_empty() {
        ctx.request_repaint(); // the next pass opens the files that waited for the answer
    }
}

fn advance(app: &mut FilmcraftApp, ctx: &egui::Context) {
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
            finish(app, ctx, prompt.after, false);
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
                finish(app, ctx, prompt.after, false);
            }
            Ok(_) => retry(app, ctx, prompt, None),
            Err(e) => retry(app, ctx, prompt, Some(e.to_string())),
        },
        GuardStep::Discard(_) => {
            if prompt.after == After::Revert {
                revert(app);
            }
            prompt.guard.discarded();
            finish(app, ctx, prompt.after, true);
        }
        GuardStep::Finished => finish(app, ctx, prompt.after, false),
        GuardStep::Cancelled => {}
        GuardStep::Ask(_) => app.save_prompt = Some(prompt),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clean demo project whose auto-saves cannot be written, with a finished mask-tracking job whose key the next
    /// command applies.
    fn saved_with_a_mask_key_to_come() -> FilmcraftApp {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
        session.execute("timeline.select", json!({"clips": [clip]})).unwrap();
        session.execute("masks.add", json!({"effect": "opacity", "shape": "ellipse"})).unwrap();
        let job = session.execute("masks.track", json!({"direction": "forward", "frames": 1})).unwrap()["job"].as_u64().unwrap();
        // Saved meanwhile, before the first key arrives. Nowhere to keep a copy: no project file or auto-save folder.
        session.saved_revision = session.revision;
        let started = std::time::Instant::now();
        while !session.jobs.iter().any(|j| j.id == job && j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)) {
            assert!(started.elapsed().as_secs() < 60, "the mask was never tracked");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!session.is_dirty() && session.path.is_none() && session.persistence.is_none());
        FilmcraftApp::new(session, &egui::Context::default())
    }

    #[test]
    fn a_change_that_arrives_after_save_is_not_discarded() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.fcproj").to_string_lossy().into_owned();
        filmcraft_engine::Session::default().execute("file.saveAs", json!({"path": path})).unwrap();
        let all = [
            After::Start("file.openDemoProject"),
            After::Close,
            After::Open { path, edit_after_open: false, media: Vec::new() },
            After::Create(Arc::new(new_project::Request::unsaved("Next"))),
        ];
        for after in all.clone() {
            let mut app = saved_with_a_mask_key_to_come();
            let epoch = app.session.document_epoch;
            finish(&mut app, &ctx, after.clone(), false);
            assert_eq!(app.session.document_epoch, epoch, "{after:?} replaced the project");
            assert!(app.session.is_dirty(), "{after:?}: the key was applied");
            assert_eq!(app.save_prompt.as_ref().map(|p| &p.after), Some(&after), "it asks again");
        }
        // Don't Save drops the change.
        for after in all {
            let mut app = saved_with_a_mask_key_to_come();
            let epoch = app.session.document_epoch;
            finish(&mut app, &ctx, after.clone(), true);
            assert_ne!(app.session.document_epoch, epoch, "{after:?}: {}", app.ui.status);
            assert!(app.save_prompt.is_none());
        }
    }

    #[test]
    fn every_command_with_a_save_prompt_can_be_bound() {
        super::super::clip_dialogs::tests::assert_dialog_commands_bindable(
            "save prompts",
            |id| matches!(id, "file.closeProject" | "file.closeAllProjects" | "file.open" | "file.revert" | "file.openDemoProject"),
            &[],
        );
    }
}
