//! The framework Keyboard Shortcuts dialog over the app's shortcut model, on the main window's dialog host.
//!
//! The dialog edits its own copy of the keymap and the sets. While it is open each edit is put in force at once
//! (menus and the command list show the new keys); OK keeps and saves the edits, Cancel puts the keymap from before
//! back.

use craft::host::{PickRequest, Picked};
use craft::menu::shortcuts::{Format, HostedShortcuts, Layout, Options, Outcome};
use craft::ui::dialog::DialogResult;
use serde_json::Value;

use crate::FilmcraftApp;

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

/// Opens the dialog (Edit ▸ Keyboard Shortcuts…) over copies of the session's keymap and sets.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let (keymap, profiles, builtins) = app.session.shortcuts.editing_copy();
    let dialog = HostedShortcuts::new(keymap).sets(profiles, builtins).options(options()).automation_key("shortcuts");
    super::dialogs::host(ctx).with(|host| {
        host.open(dialog);
    });
    Ok(Value::Null)
}

/// Every pass: puts the dialog's edits in force, runs its file steps, and keeps or drops its keymap when it closed.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let host = super::dialogs::host(ctx);
    match host.with(|host| host.take::<HostedShortcuts>()) {
        Some(DialogResult::Ok(answer)) => return app.session.shortcuts.accept(answer.keymap, answer.profiles),
        Some(_) => return app.session.shortcuts.end_preview(),
        None => {}
    }
    let Some((outcomes, keymap)) = host.with(|host| {
        let dialog = host.get_mut::<HostedShortcuts>()?;
        let outcomes = dialog.take_outcomes();
        let changed = outcomes.iter().any(|outcome| matches!(outcome, Outcome::Changed));
        Some((outcomes, changed.then(|| dialog.keymap().clone())))
    }) else {
        return;
    };
    // PLAN: shell-w13's twin and copy rules (`follow_twins`, #773, #1333) apply to each command of
    // `ShortcutsOutput::edited` once the framework carries it (lead ruling, shell-w14 #3); until then a dialog
    // edit does not follow twins.
    if let Some(keymap) = keymap {
        app.session.shortcuts.preview(&keymap);
    }
    if !outcomes.is_empty() {
        eprintln!(
            "DIAG keyboard_shortcuts_dialog_assigns_live_and_cancel_restores: {} outcomes, addEdit {:?} addEditAllTracks {:?}",
            outcomes.len(),
            app.session.shortcuts.primary("sequence.addEdit"),
            app.session.shortcuts.primary("sequence.addEditAllTracks")
        );
    }
    for outcome in outcomes {
        match outcome {
            Outcome::Import { .. } => {
                let mut request = PickRequest::open("shortcuts").title(tl!("Keyboard shortcuts"));
                for format in &options().import_formats {
                    request = request.filter(format.label, format.extensions);
                }
                let ctx = ctx.clone();
                app.pick_ui(request, move |app: &mut FilmcraftApp, picked: Picked| import(app, &ctx, picked));
            }
            Outcome::Export { name, json, .. } => {
                let request = PickRequest::save("shortcuts")
                    .title(tl!("FilmCraft shortcuts"))
                    .file_name(format!("{name}.json"))
                    .suggested_extension("json")
                    .filter("JSON", &["json"]);
                let ctx = ctx.clone();
                app.pick_ui(request, move |_: &mut FilmcraftApp, picked: Picked| {
                    if let Picked::Saved { path, .. } = picked
                        && let Err(e) = std::fs::write(path, &json)
                    {
                        show_error(&ctx, e.to_string());
                    }
                });
            }
            // No export format beyond JSON and no summary are offered, and imports go through the dialog's own
            // reader, so the answers `Remembered` carries have no reader.
            _ => {}
        }
    }
}

/// Shows `text` in the open dialog.
fn show_error(ctx: &egui::Context, text: String) {
    super::dialogs::host(ctx).with(|host| {
        if let Some(dialog) = host.get_mut::<HostedShortcuts>() {
            dialog.show_error(text);
        }
    });
}

/// Imports the picked file as a shortcut set into the open dialog; a cancelled or unavailable pick changes nothing. A
/// file that is no shortcut set (a Premiere `.kys`, #2489) shows its message in the dialog and changes nothing.
fn import(app: &mut FilmcraftApp, ctx: &egui::Context, picked: Picked) {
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
    match text.and_then(|text| app.session.shortcuts.set_text(&text)) {
        // a text the dialog refuses shows its message there itself
        Ok(text) => super::dialogs::host(ctx).with(|host| {
            if let Some(dialog) = host.get_mut::<HostedShortcuts>() {
                let _ = dialog.import_text(ctx, &text);
            }
        }),
        Err(e) => show_error(ctx, e),
    }
}
