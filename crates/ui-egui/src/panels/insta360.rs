//! The 360 row under a monitor's picture: a selected 360 clip's view at a glance — the 360
//! badge, the Flat/360 toggle, the view's presets as chips and the keyframe controls, the
//! Reframe panel's own controls in a compact strip. The panel stays their home; the row is the
//! quick access under the picture, and every control writes the engine's `clip.360*` commands
//! through the same helpers ([`super::reframe`]), so the two never hold a second state.

use craft::ui::buttons::Button;
use craft::ui::choice::Segmented;
use craft::ui::contract::{Bind, Entry, Pad, PadEdges, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Badge;
use craft::ui::layout_components::Stack;
use filmcraft_engine::insta360::PRESET_TABLE;
use serde_json::json;

use crate::FilmcraftApp;
use crate::panels::reframe;

/// The row, drawn under a monitor's picture while a 360 clip is selected; nothing for any other
/// selection. It stands in from the panel's sides as the time strip's content does, and wraps
/// its chips onto as many lines as the panel's room asks for.
pub(crate) fn row(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let Some(clip) = reframe::target_360(app) else {
        return;
    };
    let Ok(info) = app.session.execute("clip.360Info", json!({"clip": clip.0})) else {
        return;
    };
    let view = reframe::View::of(&info);
    Stack::new().fill_width().pad(Pad::Regular).pad_edges(PadEdges::Inline).show(ui, |ui, _| {
        ui.horizontal_wrapped(|ui| {
            Badge::new(tl!("360°")).tooltip(tl!("Insta360 360° recording")).show(ui);
            // The Flat/360 toggle, as the Reframe panel's Viewfinder.
            let out = Segmented::new(
                tl!("Viewfinder"),
                Bind::given(view.flat),
                &[Entry::new(true, tl!("Flat")).key("flat"), Entry::new(false, tl!("360")).key("360")],
            )
            .automation_key("monitor.360.viewfinder")
            .show(ui);
            if let Some(flat) = out.value()
                && *flat != view.flat
            {
                let mode = if *flat { "flat" } else { "equirect" };
                reframe::command(app, "clip.360View", json!({"clip": clip.0, "mode": mode}));
            }
            // The view's presets as chips, as the Reframe panel's.
            let mut chosen: Option<&'static str> = None;
            for preset in PRESET_TABLE {
                if Button::new(crate::i18n::tr_ctx("360 preset", preset.name))
                    .tooltip(tlf!("Set the view to the {name} preset", name = preset.name))
                    .automation_key(format!("monitor.360.preset.{}", preset.name))
                    .show(ui)
                    .clicked()
                {
                    chosen = Some(preset.name);
                }
            }
            if let Some(name) = chosen {
                reframe::command(app, "clip.360Preset", json!({"clip": clip.0, "preset": name}));
            }
            // The keyframe controls, the Reframe panel's own.
            reframe::keyframe_controls(app, ui, clip, &view, "monitor.360.keyframes");
        });
    });
}
