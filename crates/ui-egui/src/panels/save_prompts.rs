//! Save decisions before replacing or closing the current project.

use std::sync::Arc;

use craft::host::{PickRequest, Picked};
use craft::quit::{CloseAnswer, CloseGuard, CloseScope, GuardStep};
use craft::ui::dialog::{DialogId, HostedUnsavedChangesDialog, PromptChoice, StandardPrompt, UnsavedChangesDialog};
use serde_json::{Value, json};

use crate::panels::new_project;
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
    question: Question,
    /// The hosted dialog's identity.
    pub(crate) id: DialogId,
    /// The operation awaiting the answer.
    pub(crate) after: After,
    /// The project was just saved to a new file; the next pass goes on with `after`.
    saved: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Question {
    Save,
    SaveAndExport,
    ExportOnly,
}

impl Question {
    fn for_operation(app: &FilmcraftApp, after: &After) -> Self {
        if *after != After::Quit || !super::export_mode::is_export_busy(app) {
            Self::Save
        } else if app.session.is_dirty() {
            Self::SaveAndExport
        } else {
            Self::ExportOnly
        }
    }
}

impl SavePrompt {
    fn dismiss(&self, ctx: &egui::Context) {
        super::dialogs::host(ctx).with(|h| {
            h.cancel_by_id(ctx, self.id);
            if self.question == Question::ExportOnly {
                h.take_by_id::<StandardPrompt>(self.id);
            } else {
                h.take_by_id::<HostedUnsavedChangesDialog>(self.id);
            }
        });
    }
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
    if let Some(old) = app.save_prompt.take() {
        old.dismiss(ctx);
    }
    let host = super::dialogs::host(ctx);
    let question = Question::for_operation(app, &after);
    let warning = tl!("Quitting now will interrupt the export.");
    if question == Question::ExportOnly {
        let dialog = StandardPrompt::custom(warning)
            .title(tl!("Quit FilmCraft"))
            .button(PromptChoice::Proceed, tl!("Quit FilmCraft"))
            .button(PromptChoice::Cancel, tl!("Cancel"))
            .default_choice(PromptChoice::Cancel)
            .automation_key("quit")
            .answer_key(PromptChoice::Proceed, "confirm")
            .instance("quit");
        let id = host.with(|h| h.open(dialog));
        app.save_prompt = Some(SavePrompt { guard, after, id, question, saved: false });
        return;
    }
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
        let save = tlf!("Save changes to “{name}” before closing?", name);
        dialog = if question == Question::SaveAndExport {
            dialog.title(tl!("Quit FilmCraft")).message(format!("{warning}\n\n{save}"))
        } else {
            dialog.title(tl!("Save Project")).message(save)
        };
        dialog = dialog.box_width(craft::ui::contract::LeastWidth::Points(344));
    }
    if let Some(reason) = reason {
        dialog = dialog.reason(reason);
    }
    let id = host.with(|h| h.open(HostedUnsavedChangesDialog::new(dialog)));
    app.save_prompt = Some(SavePrompt { guard, after, id, question, saved: false });
}

/// Routes commands that require a save decision. `menu`: the command comes from the interface, not `engine.execute`.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value, menu: bool) -> Option<Result<Value, String>> {
    if id == "file.open" {
        return params.get("path").and_then(Value::as_str).and_then(|path| ask_before_open(app, ctx, path, false, Vec::new()));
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
    if !app.session.is_dirty() {
        return None;
    }
    ask(app, ctx, After::Open { path: path.into(), edit_after_open, media });
    Some(Ok(json!({"dialog": "openProject"})))
}

/// Asks before `request`'s project replaces a dirty one.
pub(crate) fn ask_before_create(app: &mut FilmcraftApp, ctx: &egui::Context, request: Arc<new_project::Request>) {
    ask(app, ctx, After::Create(request));
}

/// Whether a save prompt still holds `request`.
pub(crate) fn waiting_to_create(app: &FilmcraftApp, request: &Arc<new_project::Request>) -> bool {
    app.save_prompt.as_ref().is_some_and(|prompt| matches!(&prompt.after, After::Create(held) if Arc::ptr_eq(held, request)))
}

/// Hold a window close that would discard edits or interrupt a running export.
pub(crate) fn intercept_quit(app: &mut FilmcraftApp, ctx: &egui::Context) -> bool {
    if app.quit_confirmed || (!app.session.is_dirty() && !super::export_mode::is_export_busy(app)) {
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
    let result = match &after {
        After::Close => app.session.execute("file.closeProject", json!({"force": discard})),
        After::Quit => {
            if app.session.is_dirty()
                && let Err(e) = app.session.execute("file.closeProject", json!({"force": true}))
            {
                app.ui.status = e.to_string();
            }
            app.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        After::Open { path, .. } => app.session.execute("file.open", json!({"path": path, "force": discard})),
        After::Revert => return,
        After::Start(command) => app.session.execute(command, json!({"force": discard})),
        After::Create(request) => request.create(app, discard),
    };
    match (result, after) {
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
    let asked = app.save_prompt.is_some();
    advance(app, ctx);
    if asked && app.save_prompt.is_none() && !app.os_files.is_empty() {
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
        prompt.dismiss(ctx);
        return;
    }
    if prompt.saved {
        // Something changed it again since.
        if app.session.is_dirty() {
            retry(app, ctx, prompt, None);
        } else if prompt.after == After::Quit && prompt.question == Question::Save && super::export_mode::is_export_busy(app) {
            // Save As succeeded, but the export started after the user chose Save.
            ask(app, ctx, After::Quit);
        } else {
            prompt.guard.saved();
            finish(app, ctx, prompt.after, false);
        }
        return;
    }
    if prompt.question == Question::ExportOnly {
        let proceed = host.with(|h| h.take_by_id::<StandardPrompt>(prompt.id)).map(|result| result.ok().is_some_and(|a| a.choice == PromptChoice::Proceed));
        if proceed == Some(false) {
            return;
        }
        if app.session.is_dirty() {
            // An edit arrived while the export confirmation was open. It needs a save decision.
            prompt.dismiss(ctx);
            ask(app, ctx, After::Quit);
        } else if proceed == Some(true) {
            finish(app, ctx, After::Quit, false);
        } else if !super::export_mode::is_export_busy(app) {
            prompt.dismiss(ctx); // the export finished before the user answered
        } else {
            app.save_prompt = Some(prompt);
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
    let (open, answer) = host.with(|h| {
        let dialog = h.get_mut_by_id::<HostedUnsavedChangesDialog>(prompt.id);
        let open = dialog.is_some();
        if let Some(dialog) = dialog {
            dialog.set_save_blocked(blocked.map(Into::into));
        }
        (open, h.take_by_id::<HostedUnsavedChangesDialog>(prompt.id))
    });
    // A Save As picker can outlive its dialog. Refresh only a question still on screen.
    if open && prompt.question != Question::for_operation(app, &prompt.after) {
        prompt.dismiss(ctx);
        ask(app, ctx, prompt.after);
        return;
    }
    let Some(answer) = answer else {
        app.save_prompt = Some(prompt);
        return;
    };
    let answer = answer.ok().map_or(CloseAnswer::Cancel, |a| a.answer);
    if answer != CloseAnswer::Cancel && prompt.question == Question::Save && prompt.after == After::Quit && super::export_mode::is_export_busy(app) {
        ask(app, ctx, After::Quit);
        return;
    }
    match prompt.guard.answer(answer) {
        GuardStep::Save(epoch) if app.session.path.is_none() => {
            if app.pending_pick() {
                retry(app, ctx, prompt, Some(tl!("A file dialog is already open").into()));
                return;
            }
            let request = PickRequest::save("project").file_name(format!("{}.fcproj", app.session.project.name)).filter(tl!("FilmCraft Project"), &["fcproj"]);
            let context = ctx.clone();
            let answered = prompt.question;
            app.save_prompt = Some(prompt);
            // In a browser, which picks no save path, this saves at once, as File ▸ Save As does.
            let asked = app.pick_save(ctx, request, "/projects", move |app, picked| {
                // A late answer finishes the newest prompt of the document it was asked for, whichever prompt asked.
                if app.session.document_epoch != epoch || !app.save_prompt.as_ref().is_some_and(|p| p.guard.current() == Some(&epoch)) {
                    return;
                }
                let Some(mut prompt) = app.save_prompt.take() else { return };
                // Drain a superseding dialog's answer before either retrying or completing its operation.
                prompt.dismiss(&context);
                // A replacement guard must own the pending save too, or retry_after_failure cancels it.
                prompt.guard.answer(CloseAnswer::Save);
                let result = if picked.records_file() {
                    picked.first_path().map(|path| app.session.execute("file.saveAs", json!({"path": path.to_string_lossy()})).map_err(|e| e.to_string()))
                } else {
                    None
                };
                match result {
                    // A web page hosting the app hears between passes of the file the project now saves to, so the
                    // project stays open until the next one.
                    Some(Ok(_)) if !app.session.is_dirty() => {
                        // Only the warning on the prompt that launched the picker was acknowledged.
                        prompt.question = answered;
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
            if prompt.after == After::Revert
                && let Err(e) = app.session.execute("file.revert", json!({}))
            {
                app.ui.status = e.to_string();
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

    #[test]
    fn quit_confirmation_survives_the_export_finishing_before_the_next_pass() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let job = filmcraft_engine::Job::new(1, "Export demo.mp4".into(), filmcraft_engine::JobKind::Export);
        app.session.jobs.push(job.clone());
        assert!(intercept_quit(&mut app, &ctx));
        super::super::dialogs::host(&ctx).with(|host| {
            craft::automation::dialogs::dialog_method(host, &ctx, "ui.dialog.confirm", &json!({"dialog": "top", "choice": "proceed"})).unwrap().unwrap();
        });
        job.progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
        advance(&mut app, &ctx);
        assert!(app.quit_confirmed);
    }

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
