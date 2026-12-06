//! The recovery offer: every session a run left unsaved, in one list, at startup and from File ▸ Recover Unsaved
//! Changes. Not Now (and Escape) closes it and keeps every session for later.

use crate::FilmcraftApp;
use craft::ui::dialog::{DialogResult, RecoveredDocument, RecoveryAnswer, RecoveryDialog, dialog_id};
use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Offer every recoverable session, the first chosen.
pub(crate) fn offer(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let documents = app.session.recovery_candidates().iter().map(|candidate| {
        let saved = u64::try_from(candidate.meta.saved_unix).unwrap_or(0);
        let age = Duration::from_secs(elapsed.saturating_sub(saved));
        let name = &candidate.meta.project_name;
        let note = if candidate.meta.clean_exit {
            tlf!("FilmCraft was closed while “{name}” had unsaved changes.", name)
        } else {
            tlf!("FilmCraft quit unexpectedly while “{name}” had unsaved changes.", name)
        };
        let location = candidate.meta.project_path.as_deref().unwrap_or(tl!("The project had not been saved yet."));
        RecoveredDocument::new(&candidate.id, name, age).note(note).location(location)
    });
    let Some(dialog) = RecoveryDialog::sessions(documents.collect::<Vec<_>>()) else { return };
    super::dialogs::host(ctx).with(|host| host.open(dialog));
}

/// Take the offer's answer for the chosen session; after a discard, offer the sessions left. Not Now leaves them all.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(result) = super::dialogs::host(ctx).with(|host| host.take_by_id::<RecoveryDialog>(dialog_id("recovery"))) else { return };
    let DialogResult::Ok(choice) = result else { return };
    let Some(candidate) = app.session.recovery_candidates().get(choice.document).map(|candidate| candidate.id.clone()) else { return };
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
