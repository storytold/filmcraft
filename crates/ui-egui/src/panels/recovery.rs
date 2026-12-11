//! The recovery offer: every session a run left unsaved, in one list, at startup and from File ▸ Recover Unsaved
//! Changes. Not Now (and Escape) closes it and keeps every session for later.

use crate::FilmcraftApp;
use craft::ui::dialog::{DialogResult, RecoveredDocument, RecoveryAnswer, RecoveryDialog, dialog_id};
use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Where the offer keeps the ids of the sessions it lists, in its order: its answer names a session by its place there.
fn offered_id() -> egui::Id {
    egui::Id::unique("filmcraft.recovery.offered")
}

/// Offer every recoverable session, the first chosen.
pub(crate) fn offer(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let offered: Vec<String> = app.session.recovery_candidates().iter().map(|candidate| candidate.id.clone()).collect();
    let documents = app.session.recovery_candidates().iter().map(|candidate| {
        let saved = u64::try_from(candidate.meta.saved_unix).unwrap_or(0);
        let age = Duration::from_secs(elapsed.saturating_sub(saved));
        let name = &candidate.meta.project_name;
        let view_only = candidate.meta.view_only;
        let mut note = match (view_only, candidate.meta.clean_exit) {
            (true, true) => tlf!("FilmCraft was closed with unsaved Timeline view settings for “{name}”.", name),
            (true, false) => tlf!("FilmCraft quit unexpectedly with unsaved Timeline view settings for “{name}”.", name),
            (false, true) => tlf!("FilmCraft was closed while “{name}” had unsaved changes.", name),
            (false, false) => tlf!("FilmCraft quit unexpectedly while “{name}” had unsaved changes.", name),
        }
        .to_string();
        // A view-only snapshot recovers onto the project file as it is now: say so when that file moved on.
        if view_only && recovery_check_result(|| recovery_content_changed(candidate)) {
            note.push(' ');
            note.push_str(tl!("The project file has changed since this recovery snapshot. Recovering will replace its current contents."));
        }
        let location = candidate.meta.project_path.as_deref().unwrap_or(tl!("The project had not been saved yet."));
        RecoveredDocument::new(&candidate.id, name, age).note(note).location(location)
    });
    let Some(dialog) = RecoveryDialog::sessions(documents.collect::<Vec<_>>()) else { return };
    ctx.data_mut(|data| data.insert_temp(offered_id(), offered));
    super::dialogs::host(ctx).with(|host| host.open(dialog));
}

/// Take the offer's answer for the chosen session; after a discard, offer the sessions left. Not Now leaves them all.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(result) = super::dialogs::host(ctx).with(|host| host.take_by_id::<RecoveryDialog>(dialog_id("recovery"))) else { return };
    let offered: Vec<String> = ctx.data_mut(|data| data.remove_temp(offered_id())).unwrap_or_default();
    let DialogResult::Ok(choice) = result else { return };
    // The session the user chose from the list as it was offered: another command may have recovered or discarded an
    // earlier one meanwhile, which moves the places in the live list.
    let Some(candidate) = offered.get(choice.document).cloned() else { return };
    if !app.session.recovery_candidates().iter().any(|live| live.id == candidate) {
        app.ui.status = tl!("That session was already recovered or discarded.").into();
        offer(app, ctx);
        return;
    }
    let (command, advance) = match choice.answer {
        RecoveryAnswer::Recover => ("file.recover", false),
        RecoveryAnswer::Discard => ("file.discardRecovery", true),
        _ => return,
    };
    if let Err(error) = app.session.execute(command, json!({"id": candidate})) {
        app.ui.status = error.to_string();
        return;
    }
    if advance {
        offer(app, ctx);
    }
}

/// Whether the project file differs from the one a view-only snapshot was taken over.
fn recovery_content_changed(candidate: &filmcraft_engine::autosave::RecoveryCandidate) -> bool {
    candidate.meta.project_path.as_deref().is_some_and(|path| !path.is_empty() && filmcraft_engine::autosave::view_recovery_project_changed(candidate))
}

/// A comparison that panics counts as changed, so Recover is never offered as safe on a failed check.
fn recovery_check_result(check: impl FnOnce() -> bool) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)) {
        Ok(changed) => changed,
        Err(_) => {
            log::error!("recovery project content comparison panicked; requiring confirmation");
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::recovery_check_result;

    #[test]
    fn recovery_content_check_panic_requires_confirmation_instead_of_sticking_pending() {
        assert!(recovery_check_result(|| panic!("injected comparison failure")));
        assert!(!recovery_check_result(|| false));
    }
}
