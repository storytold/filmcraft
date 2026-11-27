//! Hosts the four-frame preview of a slip gesture in the Program monitor.

use std::sync::Arc;

use craft::timeline::ui::{SlipFrame, SlipMonitor};
use craft::ui::contract::{Props as _, Show as _};
use egui::Rect;
use filmcraft_project::ClipId;
use filmcraft_time::{Tick, TimeDisplay, format_time};
use serde_json::Value;

use crate::FilmcraftApp;
use crate::panels::trim_monitor::picture;

/// Each picture has a separate frame-server view so newer requests replace stale ones.
const VIEWS: [u32; 4] = [3, 4, 5, 6];
const TEXTURES: [&str; 4] = ["slip-previous", "slip-in", "slip-out", "slip-next"];

/// What slipping `clip` by `delta` shows, if the preview can be worked out.
pub fn preview(app: &FilmcraftApp, clip: ClipId, delta: Tick) -> Option<Arc<Value>> {
    filmcraft_engine::slip::preview(&app.session, clip, delta).ok().map(Arc::new)
}

fn current(app: &FilmcraftApp) -> Option<Arc<Value>> {
    app.tl.preview.slip().cloned()
}

/// True while a Slip drag replaces the Program monitor with the Slip Monitor.
pub fn active(app: &FilmcraftApp) -> bool {
    current(app).is_some()
}

/// The slip offset as a signed sequence timecode (`+00:00:05:20`).
pub fn offset_timecode(app: &FilmcraftApp, info: &Value) -> String {
    let n = info["offsetFrames"].as_i64().unwrap_or(0);
    let (rate, df) = app.session.active_sequence().map(|q| (q.settings.frame_rate, q.settings.drop_frame)).unwrap_or_default();
    let tc = format_time(rate.tick_of(n.saturating_abs()), rate, df, TimeDisplay::Timecode, 48000);
    format!("{}{tc}", if n < 0 { "-" } else { "+" })
}

/// Show the Slip Monitor in the Program monitor's rectangle.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let Some(info) = current(app) else { return };
    let sides = [&info["previous"], &info["in"], &info["out"], &info["next"]];
    let frames = std::array::from_fn::<_, 4, _>(|i| {
        let side = sides[i];
        let name = side["name"].as_str().unwrap_or("");
        let mut result = SlipFrame::new(None, side["sourceTimecode"].as_str().unwrap_or("--:--:--:--").to_owned(), name.to_owned());
        if side.is_null() {
            result = result.placeholder(tl!("(gap)"));
        } else if !side["video"].as_bool().unwrap_or(false) {
            result = result.placeholder(format!("♪  {name}"));
        }
        result
    });
    let [previous, new_in, new_out, next] = frames;
    let offset = (offset_timecode(app, &info).into(), info["offsetFrames"].as_i64().unwrap_or(0));
    let ctx = ui.ctx().clone();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("slip-monitor"));
    SlipMonitor::new(tl!("Slip Monitor"), previous, new_in, new_out, next)
        .offset(offset)
        .at_limit(info["atLimit"].as_bool().unwrap_or(false))
        .automation_key("slipMonitor")
        .frame_provider(|index, size| sides.get(index).and_then(|side| picture(app, &ctx, size, side, TEXTURES[index], VIEWS[index])))
        .show(&mut child);
}
