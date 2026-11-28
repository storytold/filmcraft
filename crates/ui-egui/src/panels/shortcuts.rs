//! The framework Keyboard Shortcuts dialog over the app's shortcut model.

use craft::host::{PickRequest, Picked};
use craft::menu::shortcuts::{DialogState, Format, Layout, Options, Outcome, ShortcutsDialog};
use serde_json::Value;

use crate::{Dialog, FilmcraftApp};

/// How the dialog looks: the table with the drawn keyboard, and the shortcut files FilmCraft reads.
// PLAN: the sheet lists `areas` from `PANELS`, but `Area::rows` is a plain `fn` pointer that cannot carry a panel
// name, and the dialog already lists one area per panel scope of the catalog.
fn options() -> Options {
    Options::default().with(|o| {
        o.layout = Layout::Table;
        o.keyboard = true;
        o.import_formats = vec![Format::new("filmcraft", "FilmCraft shortcuts", &["json"]), Format::new("premiere", "Premiere Pro shortcuts", &["kys"])];
    })
}

/// Opens the dialog (Edit ▸ Keyboard Shortcuts…) on a fresh state.
pub(crate) fn open(app: &mut FilmcraftApp) -> Result<Value, String> {
    app.shortcuts_dialog = DialogState::new();
    app.dialog = Some(Dialog::Shortcuts);
    Ok(Value::Null)
}

/// Draws the dialog while it is open and applies what it reports; true while it stays open.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) -> bool {
    let options = options();
    let (keymap, profiles, builtins) = app.session.shortcuts.edit();
    let output = ShortcutsDialog::new(keymap).sets(profiles, builtins).options(&options).automation_key("shortcuts").show(ui, &mut app.shortcuts_dialog);
    match output.outcome {
        // PLAN: shell-w13's twin and copy rules (`follow_twins`, #773, #1333) apply to each command of
        // `ShortcutsOutput::edited` once the framework carries it (lead ruling, shell-w14 #3); until then a dialog
        // edit does not follow twins.
        Some(Outcome::Changed | Outcome::Ok) => app.session.shortcuts.notify_changed(),
        Some(Outcome::Import { .. }) => {
            let mut request = PickRequest::open("shortcuts").title(tl!("Keyboard shortcuts"));
            for format in &options.import_formats {
                request = request.filter(format.label, format.extensions);
            }
            app.pick_ui(request, import);
        }
        Some(Outcome::Export { name, json, .. }) => {
            let request = PickRequest::save("shortcuts")
                .title(tl!("FilmCraft shortcuts"))
                .file_name(format!("{name}.json"))
                .suggested_extension("json")
                .filter("JSON", &["json"]);
            app.pick_ui(request, move |app: &mut FilmcraftApp, picked: Picked| {
                if let Picked::Saved { path, .. } = picked
                    && let Err(e) = std::fs::write(path, &json)
                {
                    app.shortcuts_dialog.show_error(e.to_string());
                }
            });
        }
        // Cancel: the dialog restored its keymap and reports `Changed` itself when that undid edits. No export format
        // beyond JSON and no summary are offered, and imports go through the engine's text reader, so the answers
        // `Remembered` carries have no reader.
        _ => {}
    }
    app.shortcuts_dialog.is_open()
}

/// Imports the picked file as a shortcut set; a cancelled or unavailable pick changes nothing. A file that is no
/// shortcut set (a Premiere `.kys`, whose message the engine words, #2489) shows its message in the dialog and changes
/// nothing.
fn import(app: &mut FilmcraftApp, picked: Picked) {
    let text = match picked {
        Picked::Paths(paths) => match paths.first() {
            Some(path) => std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).map_err(|e| e.to_string()),
            None => return,
        },
        Picked::Contents(files) => match files.first() {
            Some((_, bytes)) => Ok(String::from_utf8_lossy(bytes).into_owned()),
            None => return,
        },
        _ => return,
    };
    if let Err(e) = text.and_then(|text| app.session.shortcuts.import_text(&text)) {
        app.shortcuts_dialog.show_error(e);
    }
}
