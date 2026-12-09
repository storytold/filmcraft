//! File ▸ Import ▸ Captions…: the file picked is imported with `captions.import`, and an import
//! that skipped or changed part of the file (stray text, a cue that ends before it starts, a bad
//! time) lists the import's warnings in a dialog until Close. An error goes to the status line.
//! Caption files brought in by File ▸ Import… or a drop open the same dialog ([`show_documents`]).
//!
//! The warnings dialog's automation key is `captionImport.warnings`, with
//! `captionImport.warnings.close`.
use crate::FilmcraftApp;
use craft::ui::dialog::Prompt;
use craft::ui::sections::{DialogRole, FooterButton};
use serde_json::{Value, json};

/// What a caption import skipped or changed: the file and the import's warnings.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImportWarnings {
    pub path: String,
    pub warnings: Vec<String>,
}

/// Import the caption file at `path`; its warnings, if any, open the dialog.
pub fn import(app: &mut FilmcraftApp, path: &str) -> Result<Value, String> {
    app.ui.caption_import_warnings = None;
    let v = app.session.execute("captions.import", json!({"path": path})).map_err(|e| e.to_string())?;
    let warnings: Vec<String> = v["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    if !warnings.is_empty() {
        app.ui.caption_import_warnings = Some(ImportWarnings { path: path.to_string(), warnings });
    }
    Ok(v)
}

/// Caption files that `file.import` or `mediaBrowser.import` read (their `documents`): the warnings
/// of those that have any open the dialog, each line naming its file when there are several.
/// `documents` also holds other reports (presets, timelines); only caption reports, the ones with a
/// `captions` count, are read here.
pub fn show_documents(app: &mut FilmcraftApp, result: &Value) {
    let files: Vec<(String, Vec<String>)> = result["documents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d.get("captions").is_some())
        .filter_map(|d| {
            let warnings: Vec<String> = d["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
            (!warnings.is_empty()).then(|| (d["path"].as_str().unwrap_or_default().to_string(), warnings))
        })
        .collect();
    if files.is_empty() {
        return;
    }
    let shown = if let [(path, warnings)] = files.as_slice() {
        ImportWarnings { path: path.clone(), warnings: warnings.clone() }
    } else {
        // several files: one list, each warning after its file's name, and no `path`
        let warnings = files.iter().flat_map(|(path, warnings)| warnings.iter().map(move |w| format!("{}: {w}", file_name(path)))).collect();
        ImportWarnings { path: String::new(), warnings }
    };
    app.ui.caption_import_warnings = Some(shown);
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned())
}

/// The dialog listing what the last caption import skipped or changed, one warning a line, until
/// Close or Escape.
pub fn show_warnings(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let Some(shown) = app.ui.caption_import_warnings.as_ref() else { return };
    let message = if shown.path.is_empty() {
        tl!("The caption files were imported with these changes:").to_string()
    } else {
        let name = file_name(&shown.path);
        tlf!("{name} was imported with these changes:", name)
    };
    let mut still_open = true;
    let prompt = Prompt::new(tl!("Part of the file was not imported as it is"), message)
        .lines(shown.warnings.iter().map(|w| w.clone().into()))
        .automation_key("captionImport.warnings")
        .opened(craft::ui::contract::Bind::bound(&mut still_open))
        .answers([FooterButton::new(tl!("Close"), DialogRole::Cancel).key("close")]);
    let answer = craft::ui::runtime::env::with_env(ui, crate::panels::dialogs::small_window, |ui| prompt.show(ui));
    if answer.picked.is_some() || answer.closed.is_some() || !still_open {
        app.ui.caption_import_warnings = None;
    }
}
