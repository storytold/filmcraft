//! The one held-OK loop of every hosted form dialog.

#![allow(dead_code)] // P3(dialogs-w3): dg.A3, no reader yet

use craft_ui::dialog::{PromptChoice, StandardPrompt};
use craft_ui::patterns::form_dialogs::{DialogFields, HostedParamDialog};
use serde_json::Value;

use crate::FilmcraftApp;

/// What a form's owner answers to the form's OK.
pub(crate) enum Accepted {
    /// Close the form.
    Close,
    /// Keep the form open with a note.
    KeepOpen(String),
    /// Refuse the OK with a message.
    Refused(String),
    /// Ask a confirmation before closing.
    Confirm(StandardPrompt),
}

/// What a form's owner answers to an action button.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ActionDone {
    /// Keep the form open.
    #[default]
    Stay,
    /// Close the form.
    Close,
}

/// What an area does with the form it opened.
pub(crate) trait FormOwner: Send + 'static {
    /// The fields `keys` changed.
    fn edited(&mut self, app: &mut FilmcraftApp, form: &mut HostedParamDialog, keys: &[String]) {
        let _ = (app, form, keys);
    }
    /// The action `id` was clicked: `Close` closes the form, `Stay` keeps it.
    fn action(&mut self, app: &mut FilmcraftApp, form: &mut HostedParamDialog, id: &str) -> ActionDone {
        let _ = (app, form, id);
        ActionDone::Stay
    }
    /// Once per pass, before the edits are taken, for an owner that feeds per-pass data to its rows.
    fn each_pass(&mut self, app: &mut FilmcraftApp, form: &mut HostedParamDialog) {
        let _ = (app, form);
    }
    /// The OK was pressed with `fields`.
    fn accept(&mut self, app: &mut FilmcraftApp, fields: &DialogFields) -> Accepted;
    /// The confirmation prompt was answered with `choice`.
    fn confirmed(&mut self, app: &mut FilmcraftApp, fields: &DialogFields, choice: PromptChoice) -> Accepted {
        let _ = (app, fields, choice);
        Accepted::Close
    }
    /// The form closed, with `ok` when it was accepted.
    fn closed(&mut self, app: &mut FilmcraftApp, ok: bool) {
        let _ = (app, ok);
    }
}

/// The open forms and the colour requests they serve (`app.forms`).
#[derive(Default)]
pub(crate) struct OpenForms {}

/// Open `form` on the window's host, owned by `owner`; answers `{"dialog": key}`.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context, form: HostedParamDialog, owner: Box<dyn FormOwner>) -> Result<Value, String> {
    let _ = (app, ctx, form, owner);
    todo!("dg.A3")
}

/// Every frame: route the open forms' edits, actions, OKs and closes to their owners.
pub(crate) fn pump(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let _ = (app, ctx);
    todo!("dg.A3")
}
