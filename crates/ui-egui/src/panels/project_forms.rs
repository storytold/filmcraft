//! Command-backed forms for the Project panel.

use craft::theme::TypeRole;
use craft::ui::contract::{Bind, Show as _};
use craft::ui::display::{Shade, Text};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::env::UnitKind;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::command_forms::{self, Accepted, FormOwner};

fn execute(app: &mut FilmcraftApp, command: &str, params: Value) -> Accepted {
    match app.session.execute(command, params) {
        Ok(_) => Accepted::Close,
        Err(error) => Accepted::Refused(error.to_string()),
    }
}

struct SavePreset;

impl FormOwner for SavePreset {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        execute(app, "project.viewPreset.saveAs", json!({"name": result.fields.text("name").unwrap_or_default()}))
    }
}

/// Open the form for a new view preset.
pub(crate) fn open_save_preset(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let presets = &app.session.prefs.project_panel.presets;
    let slot = (0..filmcraft_engine::project_panel::PRESET_SLOTS).find(|&i| presets.get(i).is_none_or(Option::is_none)).map_or(1, |i| i + 1);
    let mut fields = DialogFields::new();
    fields.set("name", tlf!("Project View Preset {n}", n = slot));
    // The dialog shows the host's values (the next free preset name), so the build binds them.
    let form = HostedParamDialog::new(ctx, "projectDialog", fields, |fields| {
        // Production's hint stands on its own line under the name, in the muted caption, with the buttons below it.
        ParamDialog::new("projectDialog", tl!("Save As New View Preset"), vec![Param::new("name", tl!("Name"), ParamKind::text(""))])
            .values(Bind::bound(fields))
            .below(|ui, _| {
                Text::new(tl!("Saves the view, columns, sort, thumbnail and font size.")).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
            })
    });
    if let Err(error) = command_forms::open(app, ctx, form, Box::new(SavePreset)) {
        app.ui.status = error;
    }
}

struct FreeformOptions;

impl FormOwner for FreeformOptions {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        execute(
            app,
            "project.freeform.options",
            json!({
                "grid": fields.number("grid"), "cardSize": fields.number("cardSize"),
                "snap": fields.bool("snap"), "showNames": fields.bool("showNames"),
                "showDurations": fields.bool("showDurations")
            }),
        )
    }
}

/// Open the Freeform View options form.
pub(crate) fn open_freeform_options(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let options = &app.session.prefs.project_panel.freeform;
    let mut fields = DialogFields::new();
    fields.set("grid", f64::from(options.grid));
    fields.set("cardSize", f64::from(options.card_size));
    fields.set("snap", options.snap);
    fields.set("showNames", options.show_names);
    fields.set("showDurations", options.show_durations);
    let form = HostedParamDialog::new(ctx, "projectDialog", fields, |fields| {
        let defaults = filmcraft_engine::project_panel::FreeformOptions::default();
        ParamDialog::new(
            "projectDialog",
            tl!("Freeform View Options"),
            vec![
                Param::number("grid", tl!("Grid spacing"), f64::from(defaults.grid), 1.0, 0).bounds(Some(4.0), Some(200.0)).unit(UnitKind::Points),
                Param::number("cardSize", tl!("Default clip size"), f64::from(defaults.card_size), 1.0, 0)
                    .bounds(Some(48.0), Some(480.0))
                    .unit(UnitKind::Points),
                Param::new("snap", tl!("Snap to grid"), ParamKind::bool(defaults.snap)),
                Param::new("showNames", tl!("Show clip names"), ParamKind::bool(defaults.show_names)),
                Param::new("showDurations", tl!("Show durations"), ParamKind::bool(defaults.show_durations)),
            ],
        )
        .values(Bind::bound(fields))
    });
    if let Err(error) = command_forms::open(app, ctx, form, Box::new(FreeformOptions)) {
        app.ui.status = error;
    }
}

struct SaveArrangement {
    bin: u64,
    width: Option<f32>,
}

impl FormOwner for SaveArrangement {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        if app.session.project.root.find_bin(filmcraft_project::BinId(self.bin)).is_none() {
            app.ui.status = format!("no bin {}", self.bin);
            return Accepted::Close;
        }
        let mut params = json!({"name": fields.text("name").unwrap_or_default(), "bin": self.bin});
        if let Some(width) = self.width {
            params["width"] = json!(width);
        }
        execute(app, "project.freeform.saveArrangement", params)
    }
}

/// Open the Save Arrangement form for `bin`, with its canvas width when the caller has one.
pub(crate) fn open_save_arrangement(app: &mut FilmcraftApp, ctx: &egui::Context, bin: u64, width: Option<f32>) {
    let form = HostedParamDialog::new(ctx, "saveArrangement", DialogFields::new(), |fields| {
        // OK follows the shown name, so the build binds the values it reads.
        let valid = fields.text("name").is_some_and(|name| !name.trim().is_empty());
        ParamDialog::new("saveArrangement", tl!("Save Arrangement"), vec![Param::new("name", tl!("Name"), ParamKind::text(""))])
            .ok_enabled(valid)
            .values(Bind::bound(fields))
    });
    if let Err(error) = command_forms::open(app, ctx, form, Box::new(SaveArrangement { bin, width })) {
        app.ui.status = error;
    }
}
