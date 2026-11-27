//! The information dialogs: properties, source settings and reports.

use craft::theme::variant::Tone;
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::display::{Shade, Text};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, HostedReport, Param, ParamDialog, ParamResult, ReportGroup, ReportNote};
use craft::ui::runtime::commands::{ClipItem, ClipboardHandle};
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
        ParamDialog::new(key, title, rows.clone()).read_only(true).ok_label(ok.into()).values(Bind::bound(fields))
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
                rows.push(Param::read_only_text(format!("file.{index}.{key}"), "", make(&value)).full_width());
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
        }
        if file["audio"].is_object() {
            let audio = &file["audio"];
            line(
                "audio",
                tlf!("{codec} · {rate} Hz · {n} channel(s)", codec = string(&audio["codec"]), rate = audio["sampleRate"], n = audio["channels"]),
                |value| tlf!("Audio: {value}", value),
            );
        }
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
            vec![Param::read_only_text("codec", "", tlf!("Codec: {codec}", codec = string(&info["codec"]))).full_width(), {
                let message = string(&info["message"]);
                Param::custom("message", "", move |ui, _, _| Text::new(message.clone()).shade(Shade::Muted).show(ui)).full_width()
            }],
        ),
        Err(error) => app.ui.status = error.to_string(),
    }
}

/// Open the report dialog.
pub(crate) fn open_report(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some((title, key, _)): Option<(&'static str, &'static str, &'static str)> = super::menu_dialogs::meta("help.systemCompatibilityReport") else { return };
    let report = super::menu_commands::system_report(app);
    let notes = report["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|check| {
            let tone = if check["ok"].as_bool().unwrap_or(false) { Tone::Good } else { Tone::Warn };
            ReportNote::new(tone, string(&check["name"])).detail(string(&check["detail"]))
        })
        .collect();
    let groups = [("decoders", tl!("Decoders")), ("containers", tl!("Containers")), ("exportFormats", tl!("Export formats"))]
        .into_iter()
        .map(|(key, label)| {
            let notes = report[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    let unavailable = item.get("available").and_then(Value::as_bool) == Some(false);
                    let name = item
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("{}{}", string(&item["format"]), if unavailable { tl!(" (unavailable)") } else { "" }));
                    ReportNote::new(if unavailable { Tone::Warn } else { Tone::Good }, name)
                })
                .collect();
            ReportGroup::new(label, notes)
        })
        .collect();
    let dialog = HostedReport::new(title, string(&report["app"]), vec![]).automation_key(key).notes(notes).groups(groups);
    super::dialogs::host(ctx).with(|host| {
        host.open(dialog);
    });
}

/// Every pass: offer any copied report text to the clipboard.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let copied = super::dialogs::host(ctx).with(|host| host.get_mut::<HostedReport>().and_then(HostedReport::take_copied));
    if let Some(text) = copied {
        if let Err(error) = ClipboardHandle::of(ctx).offer(&[ClipItem::Text(text.into())]) {
            app.ui.status = error.to_string();
        }
    }
}
