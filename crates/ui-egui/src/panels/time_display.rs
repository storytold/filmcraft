//! The active sequence's time display format (Sequence Settings ▸ Display Format: Timecode,
//! Feet + Frames 35mm / 16mm, Frames) for the panels that show a time, and the menu on the
//! Timeline's and monitors' current times that changes it without opening the dialog.
//!
//! Automation ids: `<field>.display.<id>` in the menu of `<field>` (`timeline.timecode`,
//! `program.timecode`, `source.timecode`), e.g. `timeline.timecode.display.frames`. The menu runs
//! `sequence.settings {"videoDisplay": "<id>"}`, so it is one undo step, as in the dialog.
//! The Timeline's menu also has `timeline.timecode.display.samples`: its ruler and current time
//! count in audio samples, a view option (`ui.set {"timeline": {"audioSamples": true}}`) that
//! leaves the sequence setting, the other panels and the undo history alone.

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
    if app.session.active_sequence().is_none() {
        return;
    }
    let open = Menu::context(tl!("Display Format"), field).show(ui, |ui, _| rows(app, ui, key)).inner.is_some();
    leave_untyped(ui, field, open);
}

/// Passes after the menu closed in which the framework may still hand its focus on.
const FOCUS_SETTLES: u8 = 3;

/// The closing menu gives the focus to its field, which then takes typing, so Space would no longer
/// play: a field that was not being typed in when its menu opened lets go of it again.
fn leave_untyped(ui: &egui::Ui, field: &egui::Response, open: bool) {
    let ctx = ui.ctx();
    let typing = ctx.memory(|m| m.focused()).filter(|id| ctx.read_response(*id).is_some_and(|at| field.rect.contains_rect(at.rect)));
    let id = field.id.with("display format menu");
    // whether the field was being typed in before the menu opened, and the passes left to watch
    let (before, left) = ctx.data(|d| d.get_temp(id)).unwrap_or((false, 0));
    let state = match (open, left) {
        (true, _) => (before, FOCUS_SETTLES),
        (false, 0) => (typing.is_some(), 0),
        (false, left) => {
            if let Some(typing) = typing.filter(|_| !before) {
                ctx.memory_mut(|m| m.surrender_focus(typing));
            }
            ctx.request_repaint();
            (before, left - 1)
        }
    };
    ctx.data_mut(|d| d.insert_temp(id, state));
}

/// The rows of that menu: the video display formats, the sequence's own one marked. The Timeline's menu adds Audio
/// Samples, its own view option (`app.ui.timeline.audio_samples`), which a video format turns off again.
fn rows(app: &mut FilmcraftApp, ui: &mut egui::Ui, key: &str) {
    let timeline = key == "timeline.timecode";
    let samples = timeline && app.ui.timeline.audio_samples;
    let now = current(app);
    for format in TimeDisplay::VIDEO {
        let row = MenuItem::new(t(format.label())).radio_mark(!samples && format == now).automation_key(format!("{key}.display.{}", format.id()));
        if !row.show(ui).ran {
            continue;
        }
        if timeline {
            app.ui.timeline.audio_samples = false;
        }
        // the format it is in already is no edit
        if format != now
            && let Err(e) = app.session.execute("sequence.settings", json!({"videoDisplay": format.id()}))
        {
            app.ui.status = e.to_string();
        }
    }
    if timeline {
        let format = TimeDisplay::AudioSamples;
        let row = MenuItem::new(t(format.label())).radio_mark(samples).automation_key(format!("{key}.display.{}", format.id()));
        if row.show(ui).ran {
            app.ui.timeline.audio_samples = true;
        }
    }
}
