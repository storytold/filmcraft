//! The Show/Hide Tracks popover of the Audio Track Mixer: it hangs from the mixer's menu button, and each tick shows or
//! hides a strip at once.

use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::layout_components::Row;
use craft::ui::popover::Popover;
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// Shows the mixer and opens its track visibility popover.
pub(crate) fn open(app: &mut FilmcraftApp) -> Value {
    app.show_panel(crate::dock::PanelKind::AudioTrackMixer);
    app.ui.mixer_show_hide_open = true;
    // `dialog` as the command replied before it became a popover, for clients that read it
    json!({"dialog": "showHideTracks", "popover": "showHideTracks"})
}

/// The popover, hanging from `opener` (the mixer's menu button) while it is open.
pub(crate) fn popover(app: &mut FilmcraftApp, ui: &mut egui::Ui, opener: &egui::Response) {
    if !app.ui.mixer_show_hide_open {
        return;
    }
    let rows: Vec<(u64, String, String)> = app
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
    let ui_state = &mut app.ui;
    let mut done = false;
    let _ = Popover::new(tl!("Show/Hide Tracks"), Bind::bound(&mut ui_state.mixer_show_hide_open)).automation_key("mixer.showHide").opened_by(opener).show(
        ui,
        |ui, _| {
            for (id, label, name) in &rows {
                let mut visible = !ui_state.mixer_hidden.contains(id);
                Checkbox::new(Bind::bound(&mut visible)).label(format!("{label}  {name}")).automation_key(format!("mixer.showHide.{label}")).show(ui);
                if visible {
                    ui_state.mixer_hidden.retain(|hidden| hidden != id);
                } else if !ui_state.mixer_hidden.contains(id) {
                    ui_state.mixer_hidden.push(*id);
                }
            }
            Row::new().show(ui, |ui, _| {
                if Button::new(tl!("Show All")).automation_key("mixer.showHide.all").show(ui).clicked() {
                    ui_state.mixer_hidden.clear();
                }
                done = Button::new(tl!("OK")).automation_key("mixer.showHide.ok").show(ui).clicked();
            });
        },
    );
    if done {
        ui_state.mixer_show_hide_open = false;
    }
}
