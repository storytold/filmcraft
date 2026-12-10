//! File ▸ Export ▸ Transcript…, the Text panel ▸ Transcript tab's Export transcript… button and its
//! context menu: the transcript export dialog. The File Format menu lists what `transcript.export`
//! writes (plain text for Notepad, Word, Hangul); two checkboxes put each paragraph's sequence time
//! and speaker in front of it. OK asks for the file name with only that format's filter and
//! extension and runs `transcript.export`. As in the caption export dialog, a name typed with another
//! of these extensions is written in that format, any other name gets the chosen format's extension,
//! and a name changed that way that already exists is left alone (the save dialog only asked about
//! the name as typed). The choices made last are offered the next time. With a `path` the command
//! runs directly (agents).
//!
//! Automation ids: `transcriptExport.format`, `transcriptExport.format.option.<ext>` (`txt`, `docx`,
//! `hwpx`), `transcriptExport.timecodes`, `transcriptExport.speakers`, `transcriptExport.ok`,
//! `transcriptExport.cancel`.

use filmcraft_engine::transcript_export::Format;
use serde_json::{Map, Value, json};

use crate::FilmcraftApp;
use craft::host::PickRequest;

#[derive(Clone, Debug)]
struct Draft {
    format: Format,
    timecodes: bool,
    speakers: bool,
    /// The command's other parameters, passed on unchanged.
    params: Map<String, Value>,
}

fn draft_id() -> egui::Id {
    egui::Id::unique("transcript-export-draft")
}

fn format_label(f: Format) -> &'static str {
    match f {
        Format::Txt => tl!("Plain Text (.txt)"),
        Format::Docx => tl!("Word Document (.docx)"),
        Format::Hwpx => tl!("Hangul Document (.hwpx)"),
    }
}

/// Open the dialog with `transcript.export`'s parameters (no `path`). A `format`, `timecodes` or
/// `speakers` among them is preselected; otherwise what was chosen last.
pub fn open(app: &FilmcraftApp, ctx: &egui::Context, params: &Value) -> Result<Value, String> {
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
    for k in ["format", "timecodes", "speakers"] {
        params.remove(k);
    }
    ctx.data_mut(|m| m.insert_persisted(draft_id(), Some(Draft { format, timecodes, speakers, params })));
    Ok(json!({"dialog": "transcriptExport"}))
}

pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(Some(mut d)) = ctx.data_mut(|m| m.get_persisted::<Option<Draft>>(draft_id())) else { return };
    let mut close = false;
    let mut apply = false;
    let mut elems: Vec<(String, egui::Rect, String)> = Vec::new();
    let shown = tl!("Transcript Export Settings");
    egui::Window::new(shown)
        .id(egui::Id::unique("Transcript Export Settings"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_min_width(340.0);
            egui::Grid::new("transcript-export-grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label(tl!("File Format"));
                let r = egui::ComboBox::from_id_salt("transcript-export-format").selected_text(format_label(d.format)).width(240.0).show_ui(ui, |ui| {
                    for f in Format::ALL {
                        let o = ui.selectable_value(&mut d.format, f, format_label(f));
                        elems.push((format!("transcriptExport.format.option.{}", f.extension()), o.rect, f.name().into()));
                    }
                });
                elems.push(("transcriptExport.format".into(), r.response.rect, d.format.name().into()));
                ui.end_row();
            });
            ui.add_space(6.0);
            let c = ui.checkbox(&mut d.timecodes, tl!("Include timecodes"));
            elems.push(("transcriptExport.timecodes".into(), c.rect, "Include timecodes".into()));
            let c = ui.checkbox(&mut d.speakers, tl!("Include speaker names"));
            elems.push(("transcriptExport.speakers".into(), c.rect, "Include speaker names".into()));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let c = ui.button(tl!("Cancel"));
                elems.push(("transcriptExport.cancel".into(), c.rect, "Cancel".into()));
                if c.clicked() {
                    close = true;
                }
                let o = ui.button(tl!("OK"));
                elems.push(("transcriptExport.ok".into(), o.rect, "OK".into()));
                if o.clicked() {
                    apply = true;
                }
            });
        });
    for (id, r, l) in elems {
        app.auto.add(&id, r, &l);
    }
    if apply {
        close = true;
        let ext = d.format.extension();
        app.ui.transcript_export = crate::state::TranscriptExportChoice { format: Some(ext.to_string()), timecodes: d.timecodes, speakers: d.speakers };
        let name = app.session.state.active_sequence.and_then(|s| app.session.project.item(s)).map(|i| i.name.clone()).unwrap_or_default();
        let stem = if name.trim().is_empty() { "Transcript".to_string() } else { name.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_") };
        let request = PickRequest::save("transcriptExport").file_name(format!("{stem}.{ext}")).suggested_extension(ext).filter(format_label(d.format), &[ext]);
        if craft::host::Host::try_of_ctx(ctx).is_some_and(|host| host.files().can_pick() || host.files().browser_saves()) {
            let chosen = d.format;
            let mut p = d.params.clone();
            p.insert("timecodes".into(), json!(d.timecodes));
            p.insert("speakers".into(), json!(d.speakers));
            app.pick_ui(request, move |app, picked| {
                let Some(answered) = picked.first_path().map(|p| p.to_string_lossy().into_owned()) else { return };
                let (path, format) = destination(&answered, chosen);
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
                p.insert("format".into(), json!(format.extension()));
                p.insert("path".into(), json!(path));
                match app.session.execute("transcript.export", Value::Object(p)) {
                    Ok(v) => {
                        let path = v["path"].as_str().unwrap_or_default();
                        app.ui.status = tlf!("Exported {path}", path);
                    }
                    Err(e) => app.ui.status = e.to_string(),
                }
            });
        } else {
            app.ui.status = "no save dialog available: run the command with a `path`".into();
        }
    }
    ctx.data_mut(|m| m.insert_persisted(draft_id(), if close { None } else { Some(d) }));
}

/// Where to write, and in which format: a name with one of the transcript formats' extensions (in
/// any case) is that format; any other name gets the chosen format's extension (`script` and
/// `script.` give `script.docx`, `script.final` gives `script.final.docx`).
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
