//! Remix properties for the selected clip.

use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::env::UnitKind;
use craft::ui::value_drag::SliderScale;
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, FormOwner};
use crate::FilmcraftApp;

struct Owner {
    clip: u64,
}

impl FormOwner for Owner {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let p = json!({
            "clip": self.clip,
            "seconds": fields.number("duration").unwrap_or(1.0),
            "segments": fields.number("segments").unwrap_or(50.0),
            "variations": fields.number("variations").unwrap_or(50.0),
        });
        match app.session.execute("clip.remix.properties", p) {
            Ok(v) => app.ui.status = tlf!("Remixed to {seconds} s", seconds = format!("{:.2}", v["seconds"].as_f64().unwrap_or(0.0))),
            Err(e) => app.ui.status = e.to_string(),
        }
        Accepted::Close
    }
}

/// Open the properties of the selected remixed clip.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let v = app.session.execute("clip.remix.properties", json!({})).map_err(|e| e.to_string())?;
    let duration = v["targetSeconds"].as_f64().unwrap_or_else(|| v["seconds"].as_f64().unwrap_or(0.0));
    let segments = v["segments"].as_f64().unwrap_or(50.0);
    let variations = v["variations"].as_f64().unwrap_or(50.0);
    let note = tlf!("Current duration {seconds} s", seconds = format!("{:.2}", v["seconds"].as_f64().unwrap_or(0.0)));
    let form = HostedParamDialog::new(ctx, "remixProperties", DialogFields::new(), move |fields| {
        let range = |key, label, default| Param::new(key, label, ParamKind::range(0.0, 100.0, default, SliderScale::Linear)).step(1.0).short_slider();
        // Production wrote the direction after the value, on the slider's line.
        let direction = |key: &str| Param::read_only_text(format!("{key}.direction"), "", tl!("Fewer · More")).beside();
        ParamDialog::new(
            "remixProperties",
            tl!("Remix Properties"),
            vec![
                Param::number("duration", tl!("Target Duration"), duration, 0.1, 2).bounds(Some(1.0), Some(36_000.0)).unit(UnitKind::Seconds),
                range("segments", tl!("Segments"), segments),
                direction("segments"),
                range("variations", tl!("Variations"), variations),
                direction("variations"),
                // Production's note stands on its own line under the rows, above the buttons.
                Param::read_only_text("info", "", note.clone()).full_width(),
            ],
        )
        .values(Bind::bound(fields))
        // Production accented OK after Cancel.
        .accent_ok(true)
        // Enter in the duration field applies the typed duration; only OK remixes (production's dialog has no
        // default button).
        .enter_confirms(false)
    });
    command_forms::open(app, ctx, form, Box::new(Owner { clip: v["clip"].as_u64().unwrap_or(0) }))
}
