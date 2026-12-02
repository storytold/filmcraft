//! Playing a selected candle and timing its rows against the Source monitor.

use super::{FilmcraftApp, ItemId, PanelKind, Value, document, json, recovery, take_by_id};
use crate::menus::invoke_command;

/// A Play or Record pass: the take it plays, its source and the Source run it started.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Screening {
    take: u64,
    source: ItemId,
    run: u64,
    pub(super) recording: bool,
}

impl Screening {
    pub(super) fn take(self) -> u64 {
        self.take
    }

    /// Whether this pass records marks into `take`.
    pub(super) fn records(self, take: u64) -> bool {
        self.recording && self.take == take
    }
}

/// The pass still running: Source plays the run it started, on its source, and its take still plays that source.
pub(crate) fn active_screening(app: &FilmcraftApp) -> Option<Screening> {
    let pass = app.ui.script.screening?;
    let playback = &app.source_playback;
    if !playback.clock.playing || playback.run_id != pass.run || app.session.state.source_item != Some(pass.source) {
        return None;
    }
    // The pass owns the transport until it stops, even after another candle is selected.
    let doc = document(app)?;
    let take = take_by_id(&doc, Some(pass.take))?;
    (take.source == Some(pass.source)).then_some(pass)
}

/// `script.playTake` and `script.recordMarks`: start the selected take's pass, switch a running one between playing and
/// recording, or stop it; a pass on another candle hands over to the selected one.
pub(crate) fn toggle_screening(app: &mut FilmcraftApp, ctx: &egui::Context, recording: bool) -> Result<Value, String> {
    let selected = app.ui.script.selected_take;
    if active_screening(app).is_some_and(|pass| selected != Some(pass.take)) {
        // Play or Record on a different candle hands the pass over to that take.
        invoke_command(app, ctx, "source.playback.stop", json!({}))?;
        app.ui.script.screening = None;
    }
    if let Some(pass) = active_screening(app) {
        if pass.recording == recording {
            invoke_command(app, ctx, "source.playback.stop", json!({}))?;
            app.ui.script.screening = None;
        } else {
            app.ui.script.screening = Some(Screening { recording, ..pass });
        }
    } else {
        let doc = document(app).ok_or(tl!("Select a candle first."))?;
        let take = take_by_id(&doc, app.ui.script.selected_take).ok_or(tl!("Select a candle first."))?;
        let source = take.source.filter(|_| !recovery::needs_rebind(app, take)).ok_or(tl!("Reconnect the candle’s source first."))?;
        let take = take.id.0;
        open_take_source(app, source)?;
        app.show_panel(PanelKind::Source);
        // Keep the candle reachable even if Source shares its tab group.
        app.show_panel(PanelKind::Script);
        invoke_command(app, ctx, "source.playback.play", json!({}))?;
        let run = app.source_playback.run_id;
        app.ui.script.screening = Some(Screening { take, source, run, recording });
    }
    Ok(json!({"playing":app.ui.script.screening.is_some(), "recording":app.ui.script.screening.is_some_and(|pass| pass.recording)}))
}

/// Opens `source` in Source without focusing it, keeping the current source frame when the candle is already cued.
pub(super) fn open_take_source(app: &mut FilmcraftApp, source: ItemId) -> Result<(), String> {
    if app.session.state.source_item != Some(source) {
        app.session.execute("source.open", json!({"item":source.0, "focus":false})).map_err(|error| error.to_string())?;
    }
    Ok(())
}
