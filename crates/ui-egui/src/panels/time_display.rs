//! The active sequence's time display format (Sequence Settings ▸ Display Format: Timecode,
//! Feet + Frames 35mm / 16mm, Frames) for the panels that show a time, and the menu on the
//! Timeline's and monitors' current times that changes it without opening the dialog.
//!
//! Automation ids: `<field>.display.<id>` in the menu of `<field>` (`timeline.timecode`,
//! `program.timecode`, `source.timecode`), e.g. `timeline.timecode.display.frames`. The menu runs
//! `sequence.settings {"videoDisplay": "<id>"}`, so it is one undo step, as in the dialog.

use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::menu::{Menu, MenuItem};
use filmcraft_time::TimeDisplay;
use serde_json::json;

use crate::FilmcraftApp;
use crate::i18n::t;

/// The display format of the active sequence (Timecode without one). The monitors, the Timeline
/// and the other panels all show time in it.
pub fn current(app: &FilmcraftApp) -> TimeDisplay {
    app.session.active_sequence().map(|q| q.settings.display).unwrap_or_default()
}

/// The context menu of the current-time field `field`, whose automation id is `key`: the display
/// formats. Nothing without an active sequence, whose setting this is.
pub fn menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, field: &egui::Response, key: &str) {
    if app.session.active_sequence().is_some() {
        Menu::context(tl!("Display Format"), field).show(ui, |ui, _| rows(app, ui, key));
    }
}

/// The rows of that menu: the video display formats, the sequence's own one marked.
fn rows(app: &mut FilmcraftApp, ui: &mut egui::Ui, key: &str) {
    let now = current(app);
    for format in TimeDisplay::VIDEO {
        let row = MenuItem::new(t(format.label())).radio_mark(format == now).automation_key(format!("{key}.display.{}", format.id()));
        // the format it is in already is no edit
        if row.show(ui).ran
            && format != now
            && let Err(e) = app.session.execute("sequence.settings", json!({"videoDisplay": format.id()}))
        {
            app.ui.status = e.to_string();
        }
    }
}
