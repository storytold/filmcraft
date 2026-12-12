//! The information dialogs: properties, source settings and reports.

use craft::behavior::IconId;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Icon, Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamResult};
use craft::ui::primitives::IconSpec;
use serde_json::{Value, json};

use super::command_forms::{self, Accepted, FormOwner};
use crate::FilmcraftApp;

struct ReadOnly;

impl FormOwner for ReadOnly {
    fn accept(&mut self, _: &mut FilmcraftApp, _: &egui::Context, _: &ParamResult) -> Accepted {
        Accepted::Close
    }
}

fn open_read_only(app: &mut FilmcraftApp, ctx: &egui::Context, command: &str, rows: Vec<Param>) {
    let Some((title, key, ok)): Option<(&'static str, &'static str, &'static str)> = super::menu_dialogs::meta(command) else { return };
    let form = HostedParamDialog::new(ctx, key, DialogFields::new(), move |fields| {
        ParamDialog::new(key, title, rows.clone())
            .read_only(true)
            .ok_label(ok.into())
            .values(Bind::bound(fields))
            .shaped(command_forms::width(command_forms::MENU_DIALOG))
    });
    if let Err(error) = command_forms::open(app, ctx, form, Box::new(ReadOnly)) {
        app.ui.status = error;
    }
}

fn string(value: &Value) -> String {
    value.as_str().map(str::to_owned).unwrap_or_else(|| if value.is_null() { String::new() } else { value.to_string() })
}

/// Open the Properties dialog for `info`.
pub(crate) fn open_properties(app: &mut FilmcraftApp, ctx: &egui::Context, info: &Value) {
    let mut rows = Vec::new();
    for (index, file) in info.as_array().into_iter().flatten().enumerate() {
        rows.push(Param::section(string(&file["name"])));
        let mut line = |key: &str, value: String, make: fn(&str) -> String| {
            if !value.is_empty() && value != "null" {
                rows.push(Param::content_line(format!("file.{index}.{key}"), make(&value)).full_width());
            }
        };
        line("path", string(&file["path"]), |value| tlf!("File Path: {value}", value));
        line("type", format!("{} ({})", string(&file["type"]), string(&file["container"])), |value| tlf!("Type: {value}", value));
        line("size", file["fileSize"].as_u64().map(|b| format!("{:.2} MB", b as f64 / 1e6)).unwrap_or_default(), |value| tlf!("File Size: {value}", value));
        line("duration", string(&file["duration"]["timecode"]), |value| tlf!("Total Duration: {value}", value));
        line("rate", file["dataRateKbps"].as_f64().map(|k| format!("{k} kbit/s")).unwrap_or_default(), |value| tlf!("Average Data Rate: {value}", value));
        if file["video"].is_object() {
            let video = &file["video"];
            line(
                "video",
                format!(
                    "{} · {} x {} ({}) · {} fps · {}",
                    string(&video["codec"]),
                    video["width"],
                    video["height"],
                    string(&video["pixelAspectRatio"]),
                    string(&video["frameRateLabel"]),
                    string(&video["pixelFormat"])
                ),
                |value| tlf!("Video: {value}", value),
            );
            line("colour", string(&video["color"]), |value| tlf!("Colour: {value}", value));
            // Built from the configuration, so the base layer's name is translated as in the Info panel.
            let dolby_vision = serde_json::from_value::<filmcraft_engine::dolby_vision::DolbyVisionSummary>(video["dolbyVision"].clone())
                .map(|dv| dv.label(|base| crate::i18n::t(base).to_owned()))
                .unwrap_or_default();
            line("dolbyVision", dolby_vision, |value| tlf!("Dolby Vision: {value}", value));
        }
        if file["audio"].is_object() {
            let audio = &file["audio"];
            line(
                "audio",
                tlf!("{codec} · {rate} Hz · {n} channel(s)", codec = string(&audio["codec"]), rate = audio["sampleRate"], n = audio["channels"]),
                |value| tlf!("Audio: {value}", value),
            );
        }
        // Production ruled off each file's lines, so the last rule stands over the Close button.
        rows.push(Param::separator(format!("file.{index}.end")));
    }
    open_read_only(app, ctx, "file.mediaProperties", rows);
}

/// Open the Source Settings dialog.
pub(crate) fn open_source_settings(app: &mut FilmcraftApp, ctx: &egui::Context) {
    match app.session.execute("clip.sourceSettings", json!({})) {
        Ok(info) => open_read_only(
            app,
            ctx,
            "clip.sourceSettings",
            vec![Param::content_line("codec", tlf!("Codec: {codec}", codec = string(&info["codec"]))).full_width(), {
                let message = string(&info["message"]);
                Param::custom("message", "", move |ui, _, _| Text::new(message.clone()).shade(Shade::Muted).show(ui)).full_width()
            }],
        ),
        Err(error) => app.ui.status = error.to_string(),
    }
}

/// Open the report dialog: production's plain report, the app's name, a line per check with its mark, then each list
/// written out as one wrapped line, closed by its one Close button.
pub(crate) fn open_report(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let report = super::menu_commands::system_report(app);
    let name = string(&report["app"]);
    // The app's name is the report's first plain line, in the body weight as the lines under it (production's).
    let mut rows = vec![Param::content_line("app", name).full_width()];
    for (index, check) in report["checks"].as_array().into_iter().flatten().enumerate() {
        let ok = check["ok"].as_bool().unwrap_or(false);
        let line = format!("{}: {}", string(&check["name"]), string(&check["detail"]));
        rows.push(
            Param::custom(format!("check.{index}"), "", move |ui, _, _| {
                // The mark says the outcome in words too, so the glyph is not the only signal.
                let (glyph, said) = if ok { ("check", tl!("Passed")) } else { ("warning", tl!("Warning")) };
                Row::new()
                    .show(ui, |ui, _| {
                        Icon::new(IconSpec::svg(IconId::new(glyph))).label(said).show(ui);
                        Text::new(line.clone()).show(ui);
                    })
                    .output
            })
            .full_width(),
        );
    }
    rows.push(Param::separator("lists"));
    for (key, label) in [("decoders", tl!("Decoders")), ("containers", tl!("Containers")), ("exportFormats", tl!("Export formats"))] {
        let items: Vec<String> = report[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| {
                item.as_str().map(str::to_owned).unwrap_or_else(|| {
                    let unavailable = item.get("available").and_then(Value::as_bool) == Some(false);
                    format!("{}{}", string(&item["format"]), if unavailable { tl!(" (unavailable)") } else { "" })
                })
            })
            .collect();
        rows.push(Param::content_line(key, format!("{label}: {}", items.join(", "))).full_width());
    }
    open_read_only(app, ctx, "help.systemCompatibilityReport", rows);
}
