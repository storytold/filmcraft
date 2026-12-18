//! Caption export settings and the mapping from a chosen file name to its format.
//! The chosen format is remembered for the next export. A typed caption extension selects that
//! format; another extension gets the chosen format appended. The save panel confirms replacement
//! of its settled path, and an appended destination is checked separately before exporting.
//! Commands with a path bypass this dialog.
//!
//! An export whose file could not hold every caption as it is (characters a format has no code
//! for, text cut to the rows a format shows) lists what changed in a dialog until Close.
//!
//! Automation keys are `captionExport.format.<ext>`, `captionExport.everyFrame` (shown for MCC),
//! `captionExport.track.<n>`, `captionExport.ok` and `captionExport.cancel`; the warnings dialog is
//! `captionExport.warnings`, with `captionExport.warnings.close`.
use crate::FilmcraftApp;
use crate::panels::command_forms::{self, Accepted, FormOwner};
use craft::host::PickRequest;
use craft::ui::dialog::Prompt;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::sections::{DialogRole, FooterButton};
use filmcraft_captions::Format;
use serde_json::{Map, Value, json};

/// Opens caption export settings with the command's parameters.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context, params: &Value) -> Result<Value, String> {
    let given = params.get("format").and_then(Value::as_str).and_then(Format::from_name);
    let format = given.or_else(|| app.ui.caption_export_format.as_deref().and_then(Format::from_name)).unwrap_or(Format::Srt);
    let params = params.as_object().cloned().unwrap_or_default();
    let tracks: Vec<(u64, String)> =
        app.session.active_sequence().map_or_else(Vec::new, |q| q.caption_tracks.iter().map(|t| (t.id.0, t.name.clone())).collect());
    let requested = filmcraft_engine::captions::track_param(&app.session, &Value::Object(params.clone()));
    let chosen = requested.and_then(|id| tracks.iter().position(|t| t.0 == id.0)).unwrap_or(0);
    let available = craft::host::Host::try_of_ctx(ctx).is_some_and(|host| {
        let files = host.files();
        files.can_pick() || files.browser_saves()
    });
    let track_rows = tracks.clone();
    let every_frame = params.get("everyFrame").and_then(Value::as_bool).unwrap_or(false);
    let form = HostedParamDialog::new(ctx, "captionExport", DialogFields::new(), move |_| {
        let mut rows = vec![Param::new(
            "format",
            tl!("File Format"),
            ParamKind::choice(Format::ALL.into_iter().map(|f| (f.extension().into(), f.name().into())).collect(), Some(format.extension().into())),
        )];
        rows.push(
            Param::new("everyFrame", tl!("A Packet on Every Frame"), ParamKind::bool(every_frame))
                .visible_when("format", Format::Mcc.extension())
                .tooltip(tl!("For SDI and frame-wrapped MXF: a packet on every frame of a 29.97 fps sequence, not only on the frames with captions")),
        );
        if track_rows.len() > 1 {
            let options = track_rows.iter().enumerate().map(|(i, (_, name))| ((i + 1).to_string(), format!("C{} · {name}", i + 1).into())).collect();
            rows.push(Param::new("track", tl!("Caption Track"), ParamKind::choice(options, Some((chosen + 1).to_string()))));
        }
        // Production accented OK after Cancel.
        ParamDialog::new("captionExport", tl!("Caption Export Settings"), rows).accent_ok(true)
    });
    command_forms::open(app, ctx, form, Box::new(Owner { params, tracks, chosen, available }))
}

struct Owner {
    params: Map<String, Value>,
    tracks: Vec<(u64, String)>,
    chosen: usize,
    available: bool,
}

impl FormOwner for Owner {
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let chosen = fields.text("format").and_then(Format::from_name).unwrap_or(Format::Srt);
        let ext = chosen.extension();
        app.ui.caption_export_format = Some(ext.to_string());
        if !self.available {
            app.ui.status = "no save dialog available: run the command with a `path`".into();
            return Accepted::Close;
        }
        let name = app.session.state.active_sequence.and_then(|s| app.session.project.item(s)).map(|i| i.name.clone()).unwrap_or_default();
        let stem = if name.trim().is_empty() { "Captions".to_string() } else { name.replace([' ', '/', '\\', ':'], "_") };
        let mut request = PickRequest::save("captions").file_name(format!("{stem}.{ext}")).suggested_extension(ext).filter(chosen.name(), &[ext]);
        for format in Format::ALL {
            if format != chosen {
                request = request.filter(format.name(), &[format.extension()]);
            }
        }
        let mut p = self.params.clone();
        p.remove("everyFrame");
        if fields.bool("everyFrame") == Some(true) {
            p.insert("everyFrame".into(), json!(true));
        }
        if !self.tracks.is_empty() {
            let index = fields.text("track").and_then(|s| s.parse::<usize>().ok()).and_then(|n| n.checked_sub(1)).unwrap_or(self.chosen);
            if let Some((id, _)) = self.tracks.get(index).or_else(|| self.tracks.first()) {
                p.insert("track".into(), json!(id));
            }
        }
        // The browser's save panel takes bytes, not a path: the captions are written where the web host downloads them.
        if let Some(path) = crate::native_dialogs::browser_export_path(ctx, &format!("{stem}.{ext}")) {
            export(app, &path, chosen, p);
            return Accepted::Close;
        }
        app.pick_ui(request, move |app, picked| {
            let Some(answered) = picked.first_path().map(|p| p.to_string_lossy().into_owned()) else { return };
            export(app, &answered, chosen, p);
        });
        Accepted::Close
    }
}

/// Exports the captions with `params` to the save panel's `answered` name, in the format its extension names or else
/// `chosen` (appended, after checking that nothing is there).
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
    app.ui.caption_export_format = Some(format.extension().to_string());
    if format != Format::Mcc {
        params.remove("everyFrame"); // asked for MCC, and the typed name chose another format
    }
    params.insert("format".into(), json!(format.extension()));
    params.insert("path".into(), json!(path));
    app.ui.caption_export_warnings = None;
    match app.session.execute("captions.export", Value::Object(params)) {
        Ok(v) => {
            let path = v["path"].as_str().unwrap_or_default();
            app.ui.status = if format == chosen {
                tlf!("Exported {path}", path)
            } else {
                tlf!("Exported {path} as {format}, from its file extension", path, format = format.name())
            };
            let warnings: Vec<String> = v["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
            if !warnings.is_empty() {
                app.ui.caption_export_warnings = Some(ExportWarnings { path: path.to_string(), warnings });
            }
        }
        Err(e) => app.ui.status = e.to_string(),
    }
}

/// What a caption export wrote differently from the captions: the file and the export's warnings.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExportWarnings {
    pub path: String,
    pub warnings: Vec<String>,
}

/// The dialog listing what the last caption export could not write as it is, one warning a line,
/// until Close or Escape.
pub fn show_warnings(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let Some(shown) = app.ui.caption_export_warnings.as_ref() else { return };
    let name = std::path::Path::new(&shown.path).file_name().map_or_else(|| shown.path.clone(), |n| n.to_string_lossy().into_owned());
    let mut still_open = true;
    let prompt = Prompt::new(tl!("Not every caption fits this format"), tlf!("{name} was exported with these changes:", name))
        .lines(shown.warnings.iter().map(|w| w.clone().into()))
        .automation_key("captionExport.warnings")
        .opened(craft::ui::contract::Bind::bound(&mut still_open))
        .answers([FooterButton::new(tl!("Close"), DialogRole::Cancel).key("close")]);
    let answer = craft::ui::runtime::env::with_env(ui, crate::panels::dialogs::small_window, |ui| prompt.show(ui));
    if answer.picked.is_some() || answer.closed.is_some() || !still_open {
        app.ui.caption_export_warnings = None;
    }
}

/// Where to write, and in which format, from the save dialog's answer and the chosen format. The
/// GTK file chooser behind the Linux portal returns a name exactly as typed, having asked before
/// replacing that name only, and Windows can keep an extension the user typed, so:
/// - a caption format's extension, in any case (`subs.srt`, `SUBS.VTT`), is the user's choice: that
///   file, in that format;
/// - any other name gets the chosen format's extension: `subs` and `subs.` give `subs.vtt`, and
///   `subs.final` gives `subs.final.vtt`.
fn destination(path: &str, chosen: Format) -> (String, Format) {
    let typed = std::path::Path::new(path).extension().and_then(|e| e.to_str());
    match typed.and_then(|e| Format::ALL.into_iter().find(|f| f.extension().eq_ignore_ascii_case(e))) {
        Some(format) => (path.to_string(), format),
        None => (format!("{}.{}", path.trim_end_matches('.'), chosen.extension()), chosen),
    }
}

#[cfg(test)]
mod tests {
    use super::destination;
    use filmcraft_captions::Format;

    #[test]
    fn a_saved_name_gives_the_file_and_its_format() {
        for (typed, saved, format) in [
            ("subs", "subs.vtt", Format::WebVtt),
            ("subs.", "subs.vtt", Format::WebVtt),
            ("subs.vtt", "subs.vtt", Format::WebVtt),
            ("SUBS.VTT", "SUBS.VTT", Format::WebVtt),
            ("subs.srt", "subs.srt", Format::Srt),
            ("Subs.SCC", "Subs.SCC", Format::Scc),
            ("subs.final", "subs.final.vtt", Format::WebVtt),
            ("/path/to/local/subs", "/path/to/local/subs.vtt", Format::WebVtt),
            ("/path/to/local/Main Edit.ttml", "/path/to/local/Main Edit.ttml", Format::Ttml),
        ] {
            assert_eq!(destination(typed, Format::WebVtt), (saved.to_string(), format), "{typed}");
        }
    }
}
