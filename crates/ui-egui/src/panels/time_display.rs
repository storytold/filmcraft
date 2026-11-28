//! The active sequence's time display format (Sequence Settings ▸ Display Format: Timecode,
//! Feet + Frames 35mm / 16mm, Frames) for the panels that show a time, and the menu on the
//! Timeline's and monitors' current-time fields that changes it without opening the dialog:
//! right-click for the list, Ctrl/Cmd-click for the next format.
//!
//! Automation ids: `<field>.display.<id>` in the menu of `<field>` (`timeline.timecode`,
//! `program.timecode`, `source.timecode`), e.g. `timeline.timecode.display.frames`. The menu runs
//! `sequence.settings {"videoDisplay": "<id>"}`, so it is one undo step, as in the dialog.

use filmcraft_time::TimeDisplay;
use serde_json::json;

use crate::FilmcraftApp;
use crate::i18n::t;

/// The display format of the active sequence (Timecode without one). The monitors, the Timeline
/// and the other panels all show time in it.
pub fn current(app: &FilmcraftApp) -> TimeDisplay {
    app.session.active_sequence().map(|q| q.settings.display).unwrap_or_default()
}

/// The format after `now` in the menu's order, wrapping around.
fn next(now: TimeDisplay) -> TimeDisplay {
    let at = TimeDisplay::VIDEO.iter().position(|d| *d == now).map_or(0, |n| n + 1);
    TimeDisplay::VIDEO.get(at % TimeDisplay::VIDEO.len()).copied().unwrap_or_default()
}

/// The display format menu of a current-time field drawn this frame by
/// [`timecode_field`](crate::widgets::timecode_field) with id `field`: right-click lists the
/// formats, Ctrl/Cmd-click steps to the next one. `auto_id` is the field's automation id. Does
/// nothing without an active sequence, whose setting this is.
pub fn readout_menu(app: &mut FilmcraftApp, ui: &egui::Ui, field: egui::Id, auto_id: &str) {
    if app.session.active_sequence().is_none() {
        return;
    }
    // (not there while the field is being typed into)
    let Some(resp) = ui.ctx().read_response(field) else { return };
    let now = current(app);
    let mut pick = None;
    if resp.clicked() && crate::panels::project_views::click_modifiers(ui).command {
        pick = Some(next(now));
    }
    let mut elems: Vec<(String, egui::Rect, &str)> = Vec::new();
    egui::Popup::context_menu(&resp).show(|ui| {
        ui.set_min_width(180.0);
        for d in TimeDisplay::VIDEO {
            let label = t(d.label());
            let r = ui.selectable_label(d == now, label);
            elems.push((format!("{auto_id}.display.{}", d.id()), r.rect, label));
            if r.clicked() {
                pick = Some(d);
                ui.close();
            }
        }
    });
    for (id, rect, label) in elems {
        app.auto.add(&id, rect, label);
    }
    if let Some(d) = pick.filter(|d| *d != now)
        && let Err(e) = app.session.execute("sequence.settings", json!({"videoDisplay": d.id()}))
    {
        app.ui.status = e.to_string();
    }
}
