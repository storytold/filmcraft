//! The startup recovery offer.

use crate::FilmcraftApp;
use craft::ui::dialog::{DialogResult, RecoveredDocument, RecoveryAnswer, RecoveryDialog, dialog_id};
use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Offer the first recovered project, with the number of candidates still waiting.
pub(crate) fn offer(app: &mut FilmcraftApp, ctx: &egui::Context, remaining: usize) {
    let Some(candidate) = app.session.recovery_candidates().first() else { return };
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let saved = u64::try_from(candidate.meta.saved_unix).unwrap_or(0);
    let age = Duration::from_secs(elapsed.saturating_sub(saved));
    let name = &candidate.meta.project_name;
    let note = if candidate.meta.clean_exit {
        tlf!("FilmCraft was closed while “{name}” had unsaved changes.", name)
    } else {
        tlf!("FilmCraft quit unexpectedly while “{name}” had unsaved changes.", name)
    };
    let location = candidate.meta.project_path.as_deref().unwrap_or(tl!("The project had not been saved yet."));
    let document = RecoveredDocument::new(&candidate.id, &candidate.meta.project_name, age).note(note).location(location);
    super::dialogs::host(ctx).with(|host| host.open(RecoveryDialog::new(document).remaining(remaining)));
}

/// Take the offer's answer and advance after a discard. The offer is always the first candidate, which only this
/// answer changes.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(result) = super::dialogs::host(ctx).with(|host| host.take_by_id::<RecoveryDialog>(dialog_id("recovery"))) else { return };
    let DialogResult::Ok(choice) = result else { return };
    let Some(candidate) = app.session.recovery_candidates().first().map(|candidate| candidate.id.clone()) else { return };
    let (command, params, advance) = match choice.answer {
        RecoveryAnswer::Recover => ("file.recover", json!({"id": candidate}), false),
        RecoveryAnswer::Discard if choice.apply_to_all => ("file.discardRecovery", json!({"all": true}), false),
        RecoveryAnswer::Discard => ("file.discardRecovery", json!({"id": candidate}), true),
        _ => return,
    };
    if let Err(error) = app.session.execute(command, params) {
        app.ui.status = error.to_string();
        return;
    }
    if advance {
        offer(app, ctx, app.session.recovery_candidates().len());
    }
}
