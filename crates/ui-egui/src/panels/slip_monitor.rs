//! Hosts the four-frame preview of a slip gesture in the Program monitor.

use std::sync::Arc;

use craft::timeline::ui::{SlipFrame, SlipMonitor};
use craft::ui::contract::{Props as _, Show as _};
use egui::Rect;
use filmcraft_project::ClipId;
use filmcraft_time::{Tick, format_time};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::trim_monitor::picture;

/// Each picture has a separate frame-server view so newer requests replace stale ones.
const VIEWS: [u32; 4] = [3, 4, 5, 6];
const TEXTURES: [&str; 4] = ["slip-previous", "slip-in", "slip-out", "slip-next"];

/// What slipping `clip` by `delta` shows, if the preview can be worked out.
pub fn preview(app: &FilmcraftApp, clip: ClipId, delta: Tick) -> Option<Arc<Value>> {
    let mut shown = filmcraft_engine::slip::preview(&app.session, clip, delta).ok()?;
    // The timeline clamps a slip drag at the media's ends (the project item's duration) before it reaches the engine, so
    // the engine's `atLimit` (the request was held back) never fires. The slip is at its limit when the dragged clip's
    // source range reaches an end of its media, as the engine bounds it: a subclip that restricts trims ends at its
    // In and Out points, media with no length (a still) has no end.
    if delta != Tick::ZERO && shown["atLimit"] != json!(true) {
        let seq = app.session.active_sequence();
        let frame = seq.map_or(Tick(1), |q| q.settings.frame_rate.frame_duration());
        let item = seq.and_then(|q| q.find_item(clip)).map(|(_, it)| it.item);
        let range = shown["clips"].as_array().and_then(|all| all.iter().find(|c| c["clip"].as_u64() == Some(clip.0)));
        if let (Some(item), Some(range)) = (item, range) {
            let start = filmcraft_engine::media_start(&app.session.project, item);
            let end = filmcraft_engine::media_duration(&app.session.project, &app.session.media, item);
            let source_in = Tick(range["sourceIn"].as_i64().unwrap_or(0));
            let source_out = Tick(range["sourceOut"].as_i64().unwrap_or(0));
            let held = if delta > Tick::ZERO { end.is_some_and(|end| end.saturating_sub(source_out) < frame) } else { source_in.saturating_sub(start) < frame };
            if held {
                shown["atLimit"] = json!(true);
            }
        }
    }
    Some(Arc::new(shown))
}

fn current(app: &FilmcraftApp) -> Option<Arc<Value>> {
    // a slip of a sequence that is no longer active shows nothing
    app.tl.preview.slip().filter(|_| app.tl.preview.is_of(app.session.state.active_sequence)).cloned()
}

/// True while a Slip drag replaces the Program monitor with the Slip Monitor.
pub fn active(app: &FilmcraftApp) -> bool {
    current(app).is_some()
}

/// The slip offset as a signed sequence time in its display format (`+00:00:05:20`, `+140` in Frames).
pub fn offset_timecode(app: &FilmcraftApp, info: &Value) -> String {
    let n = info["offsetFrames"].as_i64().unwrap_or(0);
    let (rate, df, display) = app.session.active_sequence().map(|q| (q.settings.frame_rate, q.settings.drop_frame, q.settings.display)).unwrap_or_default();
    let tc = format_time(rate.tick_of(n.saturating_abs()), rate, df, display, 48000);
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
