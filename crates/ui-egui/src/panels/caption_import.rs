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
    /// The caption files File ▸ Import…, a drop or an OS open brought in while the dialog is up (each
    /// path and its warnings, clean files too, so that names stay distinct); empty for File ▸ Import ▸
    /// Captions….
    #[serde(skip)]
    pub files: Vec<(String, Vec<String>)>,
}

/// Import the caption file at `path`; its warnings, if any, open the dialog.
pub fn import(app: &mut FilmcraftApp, path: &str) -> Result<Value, String> {
    app.ui.caption_import_warnings = None;
    let v = app.session.execute("captions.import", json!({"path": path})).map_err(|e| e.to_string())?;
    let warnings: Vec<String> = v["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    if !warnings.is_empty() {
        app.ui.caption_import_warnings = Some(ImportWarnings { path: path.to_string(), warnings, files: Vec::new() });
    }
    Ok(v)
}

/// Caption files that `file.import` or `mediaBrowser.import` read (their `documents`): the warnings
/// of those that have any open the dialog, each line naming its file when there are several.
/// `documents` also holds other reports (presets, timelines); only caption reports, the ones with a
/// `captions` count, are read here. A dialog that is still open keeps its warnings, and these join
/// them; a clean file joins too, without a warning, so that a name it shares is told apart. Clean
/// files alone open nothing.
pub fn show_documents(app: &mut FilmcraftApp, result: &Value) {
    let batch: Vec<(String, Vec<String>)> = result["documents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d.get("captions").is_some())
        .map(|d| {
            let warnings = d["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
            (d["path"].as_str().unwrap_or_default().to_string(), warnings)
        })
        .collect();
    match app.caption_import_drain.as_mut() {
        Some(drain) => drain.extend(batch),
        None => show_files(app, batch),
    }
}

/// Runs `imports` (several imports in one pass, such as the files the OS asked to open) and lists
/// the caption files they all read once they are done, as one [`show_documents`] would.
pub(crate) fn collect_documents(app: &mut FilmcraftApp, imports: impl FnOnce(&mut FilmcraftApp)) {
    let outer = app.caption_import_drain.replace(Vec::new());
    imports(app);
    let batch = app.caption_import_drain.take().unwrap_or_default();
    match outer {
        Some(mut drain) => {
            drain.extend(batch);
            app.caption_import_drain = Some(drain);
        }
        None => show_files(app, batch),
    }
}

fn show_files(app: &mut FilmcraftApp, batch: Vec<(String, Vec<String>)>) {
    let clean = batch.iter().all(|(_, warnings)| warnings.is_empty());
    if batch.is_empty() || clean && app.ui.caption_import_warnings.is_none() {
        return;
    }
    let mut files = match app.ui.caption_import_warnings.take() {
        Some(shown) if shown.files.is_empty() => vec![(shown.path, shown.warnings)],
        Some(shown) => shown.files,
        None => Vec::new(),
    };
    files.extend(batch);
    app.ui.caption_import_warnings = Some(listed(files));
}

/// The dialog's list for `files`: one file's warnings as File ▸ Import ▸ Captions… lists them, or,
/// for several files or a name another file shares, each warning after its file's name and no `path`.
fn listed(files: Vec<(String, Vec<String>)>) -> ImportWarnings {
    let names = distinct_names(files.iter().map(|(path, _)| path.as_str()));
    let warned: Vec<usize> = (0..files.len()).filter(|&i| !files[i].1.is_empty()).collect();
    let (path, warnings) = match warned.as_slice() {
        [i] if names[*i] == file_name(&files[*i].0) => (files[*i].0.clone(), files[*i].1.clone()),
        _ => {
            let lines = warned.iter().flat_map(|&i| {
                let name = &names[i];
                files[i].1.iter().map(move |w| format!("{name}: {w}"))
            });
            (String::new(), lines.collect())
        }
    };
    ImportWarnings { path, warnings, files }
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned())
}

/// Each path's file name, with as many of its folders as it takes to tell it from the others
/// (`a/en.srt` and `b/en.srt` for two `en.srt`).
fn distinct_names<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<String> {
    let parts: Vec<Vec<std::path::Component>> = paths.map(|p| std::path::Path::new(p).components().collect()).collect();
    let name = |parts: &[std::path::Component], n: usize| parts[parts.len().saturating_sub(n)..].iter().collect::<std::path::PathBuf>().display().to_string();
    let mut keep = vec![1; parts.len()];
    loop {
        let names: Vec<String> = parts.iter().zip(&keep).map(|(p, &n)| name(p, n)).collect();
        let mut longer = false;
        for (i, k) in keep.iter_mut().enumerate() {
            if *k < parts[i].len() && names.iter().enumerate().any(|(j, other)| j != i && *other == names[i]) {
                *k += 1;
                longer = true;
            }
        }
        if !longer {
            return names;
        }
    }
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
