//! File ▸ Import ▸ Captions…: the file picked is imported with `captions.import`, and an import
//! that skipped or changed part of the file (stray text, a cue that ends before it starts, a bad
//! time) lists the import's warnings in a dialog until Close. An error goes to the status line.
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

/// The dialog listing what the last caption import skipped or changed, one warning a line, until
/// Close or Escape.
pub fn show_warnings(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let Some(shown) = app.ui.caption_import_warnings.as_ref() else { return };
    let name = std::path::Path::new(&shown.path).file_name().map_or_else(|| shown.path.clone(), |n| n.to_string_lossy().into_owned());
    let mut still_open = true;
    let prompt = Prompt::new(tl!("Part of the file was not imported as it is"), tlf!("{name} was imported with these changes:", name))
        .lines(shown.warnings.iter().map(|w| w.clone().into()))
        .automation_key("captionImport.warnings")
        .opened(craft::ui::contract::Bind::bound(&mut still_open))
        .answers([FooterButton::new(tl!("Close"), DialogRole::Cancel).key("close")]);
    let answer = craft::ui::runtime::env::with_env(ui, crate::panels::dialogs::small_window, |ui| prompt.show(ui));
    if answer.picked.is_some() || answer.closed.is_some() || !still_open {
        app.ui.caption_import_warnings = None;
    }
}
