//! Playing a selected candle and timing its rows against the visible Source monitor.

use super::{FilmcraftApp, ItemId, PanelKind, Value, document, execute, json, practice, recovery, take_by_id};
use crate::menus::invoke_command;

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

    pub(super) fn records(self, take: u64) -> bool {
        self.recording && self.take == take
    }
}

pub(crate) fn active_screening(app: &FilmcraftApp) -> Option<Screening> {
    let pass = app.ui.script.screening?;
    let monitor = practice::visible_source(app);
    let playback = &monitor.source_playback;
    if !playback.clock.playing || playback.run_id != pass.run || monitor.session.state.source_item != Some(pass.source) {
        return None;
    }
    // The pass owns the transport until it stops, even after another candle is selected.
    let take = take_by_id(document(app)?, Some(pass.take))?;
    (take.source == Some(pass.source)).then_some(pass)
}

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
        let take = document(app).and_then(|doc| take_by_id(doc, app.ui.script.selected_take)).ok_or(tl!("Select a candle first."))?;
        let source = take.source.filter(|_| !recovery::needs_rebind(app, take)).ok_or(tl!("Reconnect the candle’s source first."))?;
        let take = take.id.0;
        open_take_source(app, source)?;
        app.show_panel(PanelKind::Source);
        // Keep the candle reachable even if Source shares its tab group.
        app.show_panel(PanelKind::Script);
        // Help plays Source in a private session, so its transport cannot stop the live Program.
        if practice::example_visible(app) && app.transport_running() {
            app.stop();
        }
        invoke_command(app, ctx, "source.playback.play", json!({}))?;
        let run = practice::visible_source(app).source_playback.run_id;
        app.ui.script.screening = Some(Screening { take, source, run, recording });
    }
    Ok(json!({"playing":app.ui.script.screening.is_some(), "recording":app.ui.script.screening.is_some_and(|pass| pass.recording)}))
}

/// Preserve the current source frame when the candle is already cued.
pub(super) fn open_take_source(app: &mut FilmcraftApp, source: ItemId) -> Result<(), String> {
    if practice::examples(app, source).is_some() {
        return practice::open_example(app, source, None, false);
    }
    practice::close_example(app);
    if app.session.state.source_item != Some(source) {
        execute(app, "source.open", json!({"item":source.0, "focus":false}))?;
    }
    Ok(())
}
