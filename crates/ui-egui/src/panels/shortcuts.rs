//! The framework Keyboard Shortcuts dialog over the app's shortcut model, on the main window's dialog host.
//!
//! The dialog edits its own copy of the keymap and the sets. While it is open each edit is put in force at once
//! (menus and the command list show the new keys); OK keeps and saves the edits, Cancel puts the keymap from before
//! back.

use craft::host::{PickRequest, Picked};
use craft::keymap::{Platform, Trigger};
use craft::menu::shortcuts::{CapNames, ConflictMode, DialogFit, DialogState, FixedRow, Format, HostedShortcuts, KeyboardPlace, Layout, Options, Outcome};
use craft::ui::dialog::{DialogResult, StackDialog};
use craft::ui::notices::{NoticeCenter, NoticeEnd, PostedNotice};
use filmcraft_engine::shortcuts::DroppedKey;
use serde_json::Value;

use crate::FilmcraftApp;
use crate::i18n::{I18N, lang};

/// How the dialog looks: nearly the whole window, the drawn keyboard over the table, a taken shortcut moving at once, Show listing Application and each panel as production's
/// Commands list did, and the shortcut files FilmCraft reads.
fn options() -> Options {
    Options::default().with(|o| {
        o.layout = Layout::Table;
        o.scope_areas = true;
        o.keyboard = true;
        // Production drew its keyboard across the top of the dialog, over the commands.
        o.keyboard_place = KeyboardPlace::Above;
        // Production's dialog took nearly the whole window, so its keys were large enough to name their commands.
        o.fit = DialogFit::Window;
        // Production's keycaps wrapped a long command name over the key, and a reassignment offered one Undo.
        o.cap_names = CapNames::Wrapped;
        o.single_undo = true;
        // Production gave a recorded shortcut to its command at once and said which command lost it.
        o.conflicts = ConflictMode::Steal;
        // Production's preset row offered no summary.
        o.summary = false;
        o.import_formats = vec![Format::new("filmcraft", "FilmCraft shortcuts", &["json"]), Format::new("premiere", "Premiere Pro shortcuts", &["kys"])];
        // An edit in the dialog follows the twin and copy rules of `shortcuts.set` and `shortcuts.clear`.
        o.after_edit = Some(Box::new(filmcraft_engine::shortcuts::follow_twins_after_edit));
    })
}

/// Opens the dialog (Edit ▸ Keyboard Shortcuts…) over copies of the session's keymap and sets.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let (keymap, profiles, builtins) = app.session.shortcuts.editing_copy();
    let mut options = options();
    options.fixed = super::shortcuts_gestures::rows(app, keymap.platform());
    app.shortcuts_rows_for = super::shortcuts_gestures::settings(app);
    let dialog = HostedShortcuts::new(keymap).sets(profiles, builtins).options(options).automation_key("shortcuts");
    super::dialogs::host(ctx).with(|host| {
        host.open(dialog);
    });
    Ok(Value::Null)
}

/// Every pass: puts the dialog's edits in force, runs its file steps, and keeps or drops its keymap when it closed.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    tell_dropped(app, ctx);
    let host = super::dialogs::host(ctx);
    match host.with(|host| host.take::<HostedShortcuts>()) {
        Some(DialogResult::Ok(answer)) => return app.session.shortcuts.accept(answer.keymap, answer.profiles),
        Some(_) => return app.session.shortcuts.end_preview(),
        None => {}
    }
    let settings = super::shortcuts_gestures::settings(app);
    let stale = settings != app.shortcuts_rows_for;
    let Some((outcomes, keymap)) = host.with(|host| {
        let dialog = host.get_mut::<HostedShortcuts>()?;
        // A setting can change behind the open dialog, over the control channel.
        if stale {
            relist(dialog, ctx, super::shortcuts_gestures::rows(app, dialog.keymap().platform()));
        }
        let outcomes = dialog.take_outcomes();
        let changed = outcomes.iter().any(|outcome| matches!(outcome, Outcome::Changed));
        Some((outcomes, changed.then(|| dialog.keymap().clone())))
    }) else {
        return;
    };
    app.shortcuts_rows_for = settings;
    if let Some(keymap) = keymap {
        app.session.shortcuts.preview(&keymap);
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

/// Gives the open dialog new Fixed Keys rows. It keeps the rows it built until its own view changes, so its view
/// starts over, on Fixed Keys; the keys and sets edited so far stay.
fn relist(dialog: &mut HostedShortcuts, ctx: &egui::Context, rows: Vec<FixedRow>) {
    let blank = HostedShortcuts::new(dialog.keymap().clone());
    let mut options = options();
    options.fixed = rows;
    *dialog = std::mem::replace(dialog, blank).options(options).state(DialogState::new());
    if let Err(e) = dialog.set_json_field(ctx, "area", Value::from("fixed")) {
        dialog.show_error(e);
    }
}

/// Most keys a message names.
const NAMED_KEYS: usize = 5;

/// What to say about the keys taken out of shortcut sets: a line for each, the first [`NAMED_KEYS`] of them.
fn dropped_lines(app: &FilmcraftApp, dropped: &[DroppedKey]) -> Vec<String> {
    let label = |id: &str| app.session.shortcuts.command(id).map_or_else(|| id.to_owned(), |c| I18N.t(lang(), &c.label).to_owned());
    let line = |key: &DroppedKey| {
        let keys = Trigger::parse(&key.keys).map_or_else(|_| key.keys.clone(), |t| t.display(Platform::current()));
        tlf!("{set}: {keys} now runs {runs}, not {command}.", set = key.set, keys, runs = label(&key.runs), command = label(&key.command))
    };
    let mut lines: Vec<String> = dropped.iter().take(NAMED_KEYS).map(line).collect();
    let more = dropped.len().saturating_sub(NAMED_KEYS);
    if more > 0 {
        lines.push(tlf!("And {count} more.", count = more));
    }
    lines
}

/// Says in a notice which keys the saved or imported sets lost, once the window has room for its card. A measuring run
/// posts nothing, so the next real pass posts it. The keys stay pending while the card is up: [`ends`] marks the ones
/// the card names told once the user is done with it (keys added meanwhile get a card of their own), and a card the
/// window's limit dropped is posted again.
fn tell_dropped(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if app.shortcuts_notice.is_some() || app.session.shortcuts.dropped().is_empty() || !crate::notices::has_room(ctx) {
        return;
    }
    let pending = app.session.shortcuts.dropped();
    let count = pending.len();
    let lines = dropped_lines(app, pending);
    let card = PostedNotice::new(tl!("Keyboard shortcuts changed").to_owned()).sticky().message(lines.join("\n")).automation_key("shortcuts.notice");
    app.shortcuts_notice = NoticeCenter::new().post(ctx, &card, &[]).map(|id| (id, count));
}

/// Acts on the ends the one `NoticeCenter` reported this pass, for the card of [`tell_dropped`] only: a card the
/// window's limit dropped is posted again once there is room, with the keys still pending; a close, an expiry, an
/// action or Don't Show Again tells them. Runs in the frame, right after the window showed its cards.
pub(crate) fn ends(app: &mut FilmcraftApp, ends: &[NoticeEnd]) {
    let Some((id, told)) = app.shortcuts_notice else { return };
    for end in ends {
        match end {
            NoticeEnd::Dropped(ended) if *ended == id => {
                app.shortcuts_notice = None;
                return;
            }
            NoticeEnd::Closed(ended) | NoticeEnd::Expired(ended) | NoticeEnd::Action(ended) | NoticeEnd::Silenced { id: ended, .. } if *ended == id => {
                app.shortcuts_notice = None;
                // only the keys the card named; ones added while it was up get a card of their own
                app.session.shortcuts.take_dropped_first(told);
                return;
            }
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
        Ok((text, dropped)) => {
            super::dialogs::host(ctx).with(|host| {
                if let Some(dialog) = host.get_mut::<HostedShortcuts>()
                    && let Ok(name) = dialog.import_text(ctx, &text)
                    && !dropped.is_empty()
                {
                    // the dialog stores the set under the name it returns, which differs from the file's when that one is taken
                    let stored: Vec<DroppedKey> = dropped.into_iter().map(|key| DroppedKey { set: name.clone(), ..key }).collect();
                    dialog.show_error(dropped_lines(app, &stored).join("\n"));
                }
            })
        }
        Err(e) => show_error(ctx, e),
    }
}
