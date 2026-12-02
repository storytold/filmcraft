//! The Show/Hide Tracks dialog of the Audio Track Mixer.

use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::sections::{DialogRole, FooterButton};
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// A snapshot of the mixer tracks and their live visibility choices.
pub(crate) struct ShowHideTracksDialog {
    rows: Vec<(u64, String, String)>,
    hidden: Vec<u64>,
}

impl StackDialog for ShowHideTracksDialog {
    type Result = Vec<u64>;

    fn id(&self) -> DialogId {
        dialog_id("mixer.showHide")
    }

    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<Self::Result>> {
        let shown = Dialog::new(tl!("Show/Hide Tracks"))
            .automation_key("mixer.showHide")
            .buttons([
                FooterButton::new(tl!("Show All"), DialogRole::Other).key("all").stays_open(true),
                FooterButton::new(tl!("OK"), DialogRole::Accept).key("ok"),
            ])
            .show(ui, |ui, _| {
                for (id, label, name) in &self.rows {
                    let mut visible = !self.hidden.contains(id);
                    Checkbox::new(Bind::bound(&mut visible)).label(format!("{label}  {name}")).automation_key(format!("mixer.showHide.{label}")).show(ui);
                    if visible {
                        self.hidden.retain(|hidden| hidden != id);
                    } else if !self.hidden.contains(id) {
                        self.hidden.push(*id);
                    }
                }
            });
        if shown.output.picked == Some(0) {
            self.hidden.clear();
        }
        shown.output.result(|| self.hidden.clone())
    }
}

/// Shows the mixer and opens its track visibility dialog.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Value {
    app.show_panel(crate::dock::PanelKind::AudioTrackMixer);
    let host = super::super::dialogs::host(ctx);
    let id = dialog_id("mixer.showHide");
    if host.with(|h| h.get_by_id::<ShowHideTracksDialog>(id).is_none()) {
        let rows = app
            .session
            .active_sequence()
            .map(|seq| {
                seq.audio_tracks
                    .iter()
                    .chain(&seq.submix_tracks)
                    .map(|track| (track.id.0, filmcraft_engine::mixer::strip_label(seq, track.id), track.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        host.with(|h| h.open(ShowHideTracksDialog { rows, hidden: app.ui.mixer_hidden.clone() }));
    }
    json!({"dialog": "showHideTracks"})
}

/// Applies the dialog's live visibility choices and its final answer.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let host = super::super::dialogs::host(ctx);
    let id = dialog_id("mixer.showHide");
    let live = host.with(|h| h.get_by_id::<ShowHideTracksDialog>(id).map(|dialog| dialog.hidden.clone()));
    if let Some(hidden) = live {
        if app.ui.mixer_hidden != hidden {
            app.ui.mixer_hidden = hidden;
        }
    } else if let Some(DialogResult::Ok(hidden)) = host.with(|h| h.take_by_id::<ShowHideTracksDialog>(id)) {
        app.ui.mixer_hidden = hidden;
    }
}
