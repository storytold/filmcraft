//! File ? Export ? Transcript?, the Text panel ? Transcript tab's Export Transcript? toolbar
//! button, and its context menu open transcript export settings. The format list offers plain text,
//! Word, and Hangul documents. The timecodes and speaker checkboxes add each paragraph's sequence
//! time and speaker name. A filename ending in a supported transcript extension selects that
//! format; otherwise the chosen format's extension is appended. The last selection is remembered.
//! Commands with a `path` export directly, for agents that do not use the dialog.
//!
//! Automation ids: `transcriptExport`, `transcriptExport.format`, `transcriptExport.timecodes`,
//! `transcriptExport.speakers`, `transcriptExport.cancel`, and `transcriptExport.ok`.

use crate::FilmcraftApp;
use crate::panels::command_forms::{self, Accepted, FormOwner};
use craft::host::{Host, PickRequest};
use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use filmcraft_engine::transcript_export::Format;
use serde_json::{Map, Value, json};

fn format_label(format: Format) -> &'static str {
    match format {
        Format::Txt => tl!("Plain Text (.txt)"),
        Format::Docx => tl!("Word Document (.docx)"),
        Format::Hwpx => tl!("Hangul Document (.hwpx)"),
    }
}

/// Open the hosted, automation-visible format form for `transcript.export`.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context, params: &Value) -> Result<Value, String> {
    let last = &app.ui.transcript_export;
    let format = params
        .get("format")
        .and_then(Value::as_str)
        .and_then(Format::from_name)
        .or_else(|| last.format.as_deref().and_then(Format::from_name))
        .unwrap_or(Format::Docx);
    let timecodes = params.get("timecodes").and_then(Value::as_bool).unwrap_or(last.timecodes);
    let speakers = params.get("speakers").and_then(Value::as_bool).unwrap_or(last.speakers);
    let mut params = params.as_object().cloned().unwrap_or_default();
    for key in ["format", "timecodes", "speakers"] {
        params.remove(key);
    }
    let available = Host::try_of_ctx(ctx).is_some_and(|host| host.files().can_pick() || host.files().browser_saves());
    let form = HostedParamDialog::new(ctx, "transcriptExport", DialogFields::new(), move |fields| {
        let formats = Format::ALL.into_iter().map(|f| (f.extension().to_string(), format_label(f).into())).collect();
        let rows = vec![
            Param::new("format", tl!("File Format"), ParamKind::choice(formats, Some(format.extension().into()))),
            Param::new("timecodes", tl!("Include timecodes"), ParamKind::bool(timecodes)),
            Param::new("speakers", tl!("Include speaker names"), ParamKind::bool(speakers)),
        ];
        ParamDialog::new("transcriptExport", tl!("Transcript Export Settings"), rows).values(Bind::bound(fields)).accent_ok(true)
    });
    command_forms::open(app, ctx, form, Box::new(Owner { params, available }))
}

struct Owner {
    params: Map<String, Value>,
    available: bool,
}

impl FormOwner for Owner {
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let chosen = fields.text("format").and_then(Format::from_name).unwrap_or(Format::Docx);
        let timecodes = fields.bool("timecodes").unwrap_or(false);
        let speakers = fields.bool("speakers").unwrap_or(true);
        app.ui.transcript_export = crate::state::TranscriptExportChoice { format: Some(chosen.extension().to_string()), timecodes, speakers };
        if !self.available {
            app.ui.status = tl!("No save dialog is available; run the command with a `path`.").to_string();
            return Accepted::Close;
        }
        let name = app.session.state.active_sequence.and_then(|s| app.session.project.item(s)).map(|i| i.name.clone()).unwrap_or_default();
        let stem = if name.trim().is_empty() { "Transcript".to_string() } else { name.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_") };
        let mut request = PickRequest::save("transcriptExport")
            .file_name(format!("{stem}.{}", chosen.extension()))
            .suggested_extension(chosen.extension())
            .filter(format_label(chosen), &[chosen.extension()]);
        for format in Format::ALL {
            if format != chosen {
                request = request.filter(format_label(format), &[format.extension()]);
            }
        }
        let mut params = self.params.clone();
        params.insert("timecodes".into(), json!(timecodes));
        params.insert("speakers".into(), json!(speakers));
        if let Some(path) = crate::native_dialogs::browser_export_path(ctx, &format!("{stem}.{}", chosen.extension())) {
            export(app, &path, chosen, params);
            return Accepted::Close;
        }
        app.pick_ui(request, move |app, picked| {
            if let Some(path) = picked.first_path().map(|p| p.to_string_lossy().into_owned()) {
                export(app, &path, chosen, params);
            }
        });
        Accepted::Close
    }
}

fn export(app: &mut FilmcraftApp, answered: &str, chosen: Format, mut params: Map<String, Value>) {
    let (path, format) = destination(answered, chosen);
    if path != answered {
        match app.session.services.file_size(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => {
                let name = std::path::Path::new(&path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
                app.ui.status = tlf!("{name} already exists, so nothing was exported. To replace it, choose it in the save dialog.", name);
                return;
            }
            Err(e) => {
                app.ui.status = format!("Cannot check export destination: {e}");
                return;
            }
        }
    }
    app.ui.transcript_export.format = Some(format.extension().to_string());
    params.insert("format".into(), json!(format.extension()));
    params.insert("path".into(), json!(path));
    match app.session.execute("transcript.export", Value::Object(params)) {
        Ok(v) => app.ui.status = tlf!("Exported {path}", path = v["path"].as_str().unwrap_or_default()),
        Err(e) => app.ui.status = e.to_string(),
    }
}

fn destination(path: &str, chosen: Format) -> (String, Format) {
    let typed = std::path::Path::new(path).extension().and_then(|e| e.to_str());
    match typed.and_then(Format::from_name) {
        Some(format) => (path.to_string(), format),
        None => (format!("{}.{}", path.trim_end_matches('.'), chosen.extension()), chosen),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_extension_picks_the_format_and_any_other_name_gets_the_chosen_one() {
        let cases = [
            ("a/script.txt", Format::Docx, "a/script.txt", Format::Txt),
            ("a/SCRIPT.HWPX", Format::Txt, "a/SCRIPT.HWPX", Format::Hwpx),
            ("a/script", Format::Docx, "a/script.docx", Format::Docx),
            ("a/script.", Format::Hwpx, "a/script.hwpx", Format::Hwpx),
            ("a/script.final", Format::Txt, "a/script.final.txt", Format::Txt),
        ];
        for (typed, chosen, path, format) in cases {
            assert_eq!(destination(typed, chosen), (path.to_string(), format), "{typed}");
        }
    }
}
