//! The one held-OK loop of every hosted form dialog.

use craft::ui::contract::LeastWidth;
use craft::ui::dialog::{Dialog, DialogResult, PromptChoice, StackDialog, StandardPrompt};
use craft::ui::patterns::form_dialogs::{HostedParamDialog, ParamResult};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::widgets::color_picker::{self, ColorEditorEvent, HostedColorEditor};

/// The content width of production's Edit, Clip and File menu dialogs (Paste Attributes, Make Subclip, Clip Speed /
/// Duration): 360 points across, less the dialog's padding on both sides.
pub(crate) const CLIP_DIALOG: LeastWidth = LeastWidth::Points(344);

/// The content width of production's other menu dialogs (Find, Project Settings, Properties, Automate To Sequence):
/// 420 points across, less the dialog's padding.
pub(crate) const MENU_DIALOG: LeastWidth = LeastWidth::Points(404);

/// A form dialog at least `width` wide, as production's window of that dialog stood: `ParamDialog::shaped`'s shape.
pub(crate) fn width<'a>(width: LeastWidth) -> impl FnOnce(Dialog<'a>) -> Dialog<'a> {
    move |dialog| dialog.least_width(width)
}

/// What a form's owner answers to the form's OK.
pub(crate) enum Accepted {
    /// Close the form.
    Close,
    /// Keep the form open with a note.
    KeepOpen(String),
    /// Enable OK again and show the message until a value changes; the form stays open.
    Refused(String),
    /// Ask a confirmation before closing.
    Confirm(Box<StandardPrompt>),
    /// Keep OK held: the owner answers it from `each_pass`.
    Later,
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
///
/// `each_pass`, `edited` and `action` run inside the dialog host's lock, so they reach the app through `app` and never
/// through `dialogs::host`. `accept`, `confirmed` and `closed` run outside it.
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
    /// Once per pass, before the edits are taken, for an owner that feeds per-pass data to its rows: `Close` closes
    /// the form.
    fn each_pass(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, form: &mut HostedParamDialog) -> ActionDone {
        let _ = (app, ctx, form);
        ActionDone::Stay
    }
    /// The OK was pressed with `result`; an owner whose command succeeds calls `result.remember(ctx)`.
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted;
    /// The confirmation prompt was answered with `choice`.
    fn confirmed(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult, choice: PromptChoice) -> Accepted {
        let _ = (app, ctx, result, choice);
        Accepted::Close
    }
    /// The form closed, with `ok` when it was accepted.
    fn closed(&mut self, app: &mut FilmcraftApp, ok: bool) {
        let _ = (app, ok);
    }
}

/// The open forms and the colour requests they serve (`app.forms`).
#[derive(Default)]
pub(crate) struct OpenForms {
    forms: Vec<OpenForm>,
    serial: u64,
    colors: Vec<(egui::Id, egui::Id, String)>,
}

struct OpenForm {
    id: egui::Id,
    key: String,
    owner: Box<dyn FormOwner>,
    confirmation: Option<(egui::Id, ParamResult)>,
}

/// Open `form` on the window's host, owned by `owner`; answers `{"dialog": key}`. A command opens one instance of its
/// form: one already open under the same key closes, unaccepted, and the new one (with the new invocation's target and
/// values) takes its place, as production's one draft per dialog was replaced.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context, form: HostedParamDialog, owner: Box<dyn FormOwner>) -> Result<Value, String> {
    let key = form.key().unwrap_or_default().to_owned();
    let dialogs = super::dialogs::host(ctx);
    let (open, kept): (Vec<OpenForm>, Vec<OpenForm>) = std::mem::take(&mut app.forms.forms).into_iter().partition(|entry| !key.is_empty() && entry.key == key);
    app.forms.forms = kept;
    for mut entry in open {
        dialogs.with(|host| host.close_by_id(entry.id));
        entry.owner.closed(app, false);
    }
    app.forms.serial = app.forms.serial.wrapping_add(1);
    let form = form.instance((key.clone(), app.forms.serial)).held_ok();
    let id = dialogs.with(|host| host.open(form));
    app.forms.forms.push(OpenForm { id, key: key.clone(), owner, confirmation: None });
    Ok(json!({"dialog": key}))
}

/// Every frame: route the open forms' edits, actions, OKs and closes to their owners.
pub(crate) fn pump(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let mut forms = std::mem::take(&mut app.forms);
    app.forms.serial = forms.serial;
    let dialogs = super::dialogs::host(ctx);
    forms.forms.retain_mut(|entry| {
        let mut action_close = false;
        let mut path = None;
        let mut accepted = None;
        let mut filed = None;
        dialogs.with(|host| {
            if let Some(form) = host.get_mut_by_id::<HostedParamDialog>(entry.id) {
                if entry.owner.each_pass(app, ctx, form) == ActionDone::Close {
                    action_close = true;
                } else {
                    let edited = form.take_edited();
                    if !edited.is_empty() {
                        entry.owner.edited(app, form, &edited);
                    }
                    while let Some(action) = form.take_action() {
                        if entry.owner.action(app, form, &action) == ActionDone::Close {
                            action_close = true;
                            break;
                        }
                    }
                }
                if !action_close {
                    path = form.pick_path().map(|request| {
                        let current = form.fields().text(&request.key).map(str::to_owned);
                        (request, current)
                    });
                }
                if !action_close
                    && entry.confirmation.is_none()
                    && let Some(result) = form.take_ok()
                {
                    filed = Some(result);
                }
            }
        });
        if action_close {
            dialogs.with(|host| host.close_by_id(entry.id));
            entry.owner.closed(app, false);
            return false;
        }
        if let Some(result) = filed {
            accepted = Some((entry.owner.accept(app, ctx, &result), result));
        }
        if let Some((request, current)) = path {
            use craft::host::{Host, PickRequest, Picked};
            use craft::ui::runtime::requests::PathKind;
            let can_pick = Host::try_of_ctx(ctx).is_some_and(|host| host.files().can_pick() || host.files().browser_saves());
            if !can_pick {
                app.ui.status = tl!("No file dialog is available here; type the path instead.").to_string();
            } else {
                let purpose = entry.key.as_str();
                let mut pick = match request.kind {
                    PathKind::Folder => PickRequest::folder(purpose),
                    PathKind::OpenFile { extensions, .. } => {
                        let refs: Vec<_> = extensions.iter().map(String::as_str).collect();
                        PickRequest::open(purpose).filter(tl!("Files"), &refs)
                    }
                    PathKind::SaveFile => PickRequest::save(purpose),
                    _ => PickRequest::open(purpose),
                };
                if let Some(name) = request.file_name {
                    pick = pick.file_name(name);
                }
                for filter in request.filters {
                    let refs: Vec<_> = filter.extensions.iter().map(String::as_str).collect();
                    pick = pick.filter(filter.name, &refs);
                }
                if let Some(text) = current.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
                    let expanded = std::path::PathBuf::from(filmcraft_engine::export_tools::expand_home(text));
                    let start = if expanded.is_dir() { Some(expanded) } else { expanded.parent().map(std::path::Path::to_path_buf) };
                    if let Some(start) = start.filter(|start| !start.as_os_str().is_empty()) {
                        pick = pick.directory(start);
                    }
                }
                let handle = dialogs.clone();
                let id = entry.id;
                app.pick_ui(pick, move |_, picked| {
                    let path = match picked {
                        Picked::Paths(paths) => paths.into_iter().next(),
                        Picked::Saved { path, .. } => Some(path),
                        _ => None,
                    };
                    if let Some(path) = path {
                        handle.with(|host| {
                            if let Some(form) = host.get_mut_by_id::<HostedParamDialog>(id) {
                                form.answer_path(request.key, path);
                            }
                        });
                    }
                });
            }
        }
        if let Some((prompt, _)) = &entry.confirmation
            && let Some(answer) = dialogs.with(|host| host.take_by_id::<StandardPrompt>(*prompt))
            && let Some((_, result)) = entry.confirmation.take()
        {
            let choice = match answer {
                DialogResult::Ok(answer) => answer.choice,
                _ => PromptChoice::Cancel,
            };
            accepted = Some((entry.owner.confirmed(app, ctx, &result, choice), result));
        }
        if let Some((answer, result)) = accepted {
            match answer {
                Accepted::Confirm(prompt) => {
                    let id = dialogs.with(|host| host.open_child((*prompt).instance(entry.id), entry.id));
                    entry.confirmation = Some((id, result));
                }
                other => dialogs.with(|host| {
                    if let Some(form) = host.get_mut_by_id::<HostedParamDialog>(entry.id) {
                        match other {
                            Accepted::Close => form.answer_ok(Ok(())),
                            Accepted::KeepOpen(note) => {
                                form.withdraw_ok();
                                form.set_notes(vec![note.into()]);
                            }
                            Accepted::Refused(message) => form.answer_ok(Err(message.into())),
                            Accepted::Confirm(_) | Accepted::Later => {}
                        }
                    }
                }),
            }
        }
        if let Some(result) = dialogs.with(|host| host.take_by_id::<HostedParamDialog>(entry.id)) {
            entry.owner.closed(app, matches!(result, DialogResult::Ok(_)));
            false
        } else {
            true
        }
    });
    forms.serial = app.forms.serial;
    forms.forms.append(&mut app.forms.forms);
    forms.colors.append(&mut app.forms.colors);
    app.forms = forms;
}

/// The row editor of a form's colour row; `color_picker::poll_hosted` drives the system panel it opens.
pub(crate) struct ColorEditor {
    id: egui::Id,
    value: craft::color_ui::ui::PickedColor,
    title: craft::ui::runtime::env::Label,
    open: bool,
    /// The editor's layout under the app's colour panel source.
    layout: craft::color_ui::ui::ColorPickerLayout,
    /// The event of the last pass, until `poll` hands it over.
    event: Option<ColorEditorEvent>,
}

impl HostedColorEditor for ColorEditor {
    fn poll(&mut self, app: &mut FilmcraftApp, _: &mut egui::Ui) -> Option<ColorEditorEvent> {
        if let Some(event) = self.event.take() {
            return Some(event);
        }
        if let Some(color) = color_picker::take_panel_color(app) {
            self.value = color;
        }
        None
    }
}

impl StackDialog for ColorEditor {
    type Result = craft::theme::Srgba;

    fn id(&self) -> egui::Id {
        self.id
    }

    fn key(&self) -> Option<&str> {
        Some("formColor")
    }

    fn instance(&self) -> Option<egui::Id> {
        Some(self.id)
    }

    fn confirm(&mut self, _: &egui::Context) -> Option<Self::Result> {
        Some(self.value.color)
    }

    fn json_fields(&self) -> Option<Value> {
        Some(json!({"color": self.value.color.to_hex()}))
    }

    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        if field != "color" {
            return Err(craft::ui::dialog::FieldRefusal::NoFields.message(field));
        }
        let color = value.as_str().and_then(craft::theme::Srgba::from_hex).ok_or_else(|| craft::ui::dialog::FieldRefusal::Rejects(&value).message(field))?;
        self.value = craft::color_ui::ui::PickedColor::rgb(color);
        Ok(())
    }

    fn show(&mut self, ui: &mut egui::Ui, _: &craft::ui::dialog::DialogStack) -> Option<DialogResult<Self::Result>> {
        use craft::ui::contract::{Bind, ShowContainer as _};
        use craft::ui::dialog::Dialog;
        use craft::ui::sections::{DialogRole, FooterButton};
        let shown = Dialog::new(self.title.clone())
            .opened(Bind::bound(&mut self.open))
            .buttons([FooterButton::new(tl!("Cancel"), DialogRole::Cancel), FooterButton::new(tl!("OK"), DialogRole::Accept)])
            .show(ui, |ui, _| {
                let output = color_picker::show(ui, "formColor", &mut self.value, None, self.layout);
                if let Some(event) = ColorEditorEvent::of(&output, self.value) {
                    self.event = Some(event);
                }
            });
        shown.output.result(|| self.value.color)
    }
}

/// Drain colour requests and return each child's answer to its requesting form.
pub(crate) fn colors(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let dialogs = super::dialogs::host(ctx);
    app.forms.colors.retain(|(child, parent, key)| {
        let result = dialogs.with(|host| host.take_by_id::<ColorEditor>(*child));
        match result {
            None => true,
            Some(DialogResult::Ok(color)) => {
                dialogs.with(|host| host.answer_color(*parent, key, color));
                false
            }
            Some(_) => false,
        }
    });
    while let Some((parent, request)) = dialogs.with(|host| host.take_color_request()) {
        app.forms.serial = app.forms.serial.wrapping_add(1);
        let id = egui::Id::unique(("formColor", app.forms.serial));
        let color = request.color.unwrap_or(craft::theme::Srgba::BLACK);
        let editor = ColorEditor {
            id,
            value: craft::color_ui::ui::PickedColor::rgb(color),
            title: request.title.unwrap_or_else(|| tl!("Color Picker").into()),
            open: true,
            layout: app.color_panel.layout(),
            event: None,
        };
        let child = dialogs.with(|host| host.open_child(editor, parent));
        app.forms.colors.push((child, parent, request.key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::ui::contract::Bind;
    use craft::ui::patterns::form_dialogs::{DialogFields, Param, ParamDialog};
    use craft::ui::testing::Fixture;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Record {
        accepts: usize,
        confirms: Vec<PromptChoice>,
        closed: Vec<bool>,
    }

    struct Owner {
        record: Arc<Mutex<Record>>,
        answer: u8,
    }
    impl FormOwner for Owner {
        fn accept(&mut self, _: &mut FilmcraftApp, _: &egui::Context, _: &ParamResult) -> Accepted {
            self.record.lock().unwrap().accepts += 1;
            match self.answer {
                0 => Accepted::KeepOpen("waiting".into()),
                1 => Accepted::Refused("invalid".into()),
                2 => Accepted::Confirm(Box::new(StandardPrompt::custom("Continue?").button(PromptChoice::Proceed, "Continue"))),
                _ => Accepted::Close,
            }
        }
        fn confirmed(&mut self, _: &mut FilmcraftApp, _: &egui::Context, _: &ParamResult, choice: PromptChoice) -> Accepted {
            self.record.lock().unwrap().confirms.push(choice);
            Accepted::Close
        }
        fn closed(&mut self, _: &mut FilmcraftApp, ok: bool) {
            self.record.lock().unwrap().closed.push(ok);
        }
    }

    fn form(ctx: &egui::Context) -> HostedParamDialog {
        keyed_form(ctx, "trialForm")
    }

    fn keyed_form(ctx: &egui::Context, key: &'static str) -> HostedParamDialog {
        HostedParamDialog::new(ctx, key, DialogFields::new(), move |fields| {
            ParamDialog::new(key, "Trial", vec![Param::number("value", "Value", 0.0, 1.0, 0)]).values(Bind::bound(fields))
        })
    }

    fn drive(ctx: &egui::Context, method: &str, params: Value) -> Result<Value, String> {
        super::super::dialogs::host(ctx).with(|host| craft::automation::dialogs::dialog_method(host, ctx, method, &params).expect("dialog method"))
    }

    fn fixture() -> (Fixture, Rc<RefCell<Option<FilmcraftApp>>>) {
        let app = Rc::new(RefCell::new(None::<FilmcraftApp>));
        let held = Rc::clone(&app);
        let mut fixture = Fixture::new(move |ui: &mut egui::Ui| {
            if ui.ctx().current_pass_index() == 0 {
                ui.ctx().request_discard("the trial repeats the pass");
            }
            if let Some(app) = held.borrow_mut().as_mut() {
                pump(app, ui.ctx());
                colors(app, ui.ctx());
            }
            super::super::dialogs::host(ui.ctx()).with(|host| host.run(ui));
        });
        fixture.host(Arc::new(craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft-form-trial", name: "Form trial", version: "0" }).build()));
        *app.borrow_mut() = Some(FilmcraftApp::new(filmcraft_engine::Session::default(), fixture.ctx()));
        (fixture, app)
    }

    #[test]
    fn a_forms_answer_decides_what_stays_open_and_runs_once() {
        for answer in 0..4 {
            let (mut fixture, app) = fixture();
            let record = Arc::new(Mutex::new(Record::default()));
            open(app.borrow_mut().as_mut().unwrap(), fixture.ctx(), form(fixture.ctx()), Box::new(Owner { record: record.clone(), answer })).unwrap();
            fixture.idle(2);
            drive(fixture.ctx(), "ui.dialog.set", json!({"dialog":"top", "field":"value", "value":2})).unwrap();
            drive(fixture.ctx(), "ui.dialog.confirm", json!({"dialog":"top"})).unwrap();
            fixture.idle(2);
            assert_eq!(record.lock().unwrap().accepts, 1);
            if answer == 2 {
                drive(fixture.ctx(), "ui.dialog.cancel", json!({"dialog":"top"})).unwrap();
                fixture.idle(2);
                assert_eq!(record.lock().unwrap().confirms, vec![PromptChoice::Cancel]);
            }
            if answer < 2 {
                assert!(super::super::dialogs::host(fixture.ctx()).with(|host| !host.is_empty()));
                let listed = super::super::dialogs::host(fixture.ctx()).with(|host| craft::automation::dialogs::inspect(host));
                assert_eq!(listed[0]["fields"]["value"], json!(2.0));
                let note = if answer == 0 { "waiting" } else { "invalid" };
                assert!(fixture.by_label(note).is_some(), "the owner's message shows under the rows");
                // OK is enabled again, so a second confirm reaches the owner again.
                drive(fixture.ctx(), "ui.dialog.confirm", json!({"dialog":"top"})).unwrap();
                fixture.idle(2);
                assert_eq!(record.lock().unwrap().accepts, 2);
                drive(fixture.ctx(), "ui.dialog.cancel", json!({"dialog":"top"})).unwrap();
                fixture.idle(2);
            }
            assert_eq!(record.lock().unwrap().closed, vec![answer >= 2]);
        }
    }

    #[test]
    fn two_open_forms_take_only_their_own_results() {
        let (mut fixture, app) = fixture();
        let first = Arc::new(Mutex::new(Record::default()));
        let second = Arc::new(Mutex::new(Record::default()));
        // Two forms of two commands: one command keeps one instance of its form.
        for (record, key) in [(&first, "firstForm"), (&second, "secondForm")] {
            open(app.borrow_mut().as_mut().unwrap(), fixture.ctx(), keyed_form(fixture.ctx(), key), Box::new(Owner { record: record.clone(), answer: 3 }))
                .unwrap();
        }
        fixture.idle(2);
        drive(fixture.ctx(), "ui.dialog.confirm", json!({"dialog":"top"})).unwrap();
        fixture.idle(3);
        assert_eq!(first.lock().unwrap().accepts, 0);
        assert_eq!(second.lock().unwrap().accepts, 1);
        assert!(first.lock().unwrap().closed.is_empty());
        assert_eq!(second.lock().unwrap().closed, vec![true]);
        assert!(super::super::dialogs::host(fixture.ctx()).with(|host| !host.is_empty()));
        drive(fixture.ctx(), "ui.dialog.confirm", json!({"dialog":"top"})).unwrap();
        fixture.idle(3);
        assert_eq!(first.lock().unwrap().accepts, 1);
        assert_eq!(first.lock().unwrap().closed, vec![true]);
        assert_eq!(second.lock().unwrap().accepts, 1);
    }

    #[test]
    fn a_colour_row_opens_the_app_editor_as_a_child_and_its_answer_reaches_the_row() {
        let (mut fixture, app) = fixture();
        let record = Arc::new(Mutex::new(Record::default()));
        let color_form = HostedParamDialog::new(fixture.ctx(), "trialColor", DialogFields::new(), |fields| {
            ParamDialog::new(
                "trialColor",
                "Trial",
                vec![Param::new("tint", "Tint", craft::ui::patterns::form_dialogs::ParamKind::color(Some([0.0, 0.0, 1.0])))],
            )
            .values(Bind::bound(fields))
        });
        open(app.borrow_mut().as_mut().unwrap(), fixture.ctx(), color_form, Box::new(Owner { record, answer: 3 })).unwrap();
        fixture.idle(3);
        let initial = super::super::dialogs::host(fixture.ctx()).with(|host| craft::automation::dialogs::inspect(host));
        let target = fixture.by_label("Tint").expect("colour swatch");
        fixture.click(&target).idle(3);
        let opened = super::super::dialogs::host(fixture.ctx()).with(|host| craft::automation::dialogs::inspect(host));
        assert_eq!(opened.as_array().unwrap().len(), 2);
        assert_eq!(opened[1]["parent"], opened[0]["id"]);
        drive(fixture.ctx(), "ui.dialog.set", json!({"dialog":"top", "field":"color", "value":"#ff0000"})).unwrap();
        drive(fixture.ctx(), "ui.dialog.cancel", json!({"dialog":"top"})).unwrap();
        fixture.idle(3);
        let cancelled = super::super::dialogs::host(fixture.ctx()).with(|host| craft::automation::dialogs::inspect(host));
        assert_eq!(initial[0]["fields"]["tint"], cancelled[0]["fields"]["tint"]);
        assert_eq!(cancelled.as_array().unwrap().len(), 1, "the cancelled editor is closed");
        let target = fixture.by_label("Tint").expect("colour swatch");
        fixture.click(&target).idle(3);
        drive(fixture.ctx(), "ui.dialog.set", json!({"dialog":"top", "field":"color", "value":"#ff0000"})).unwrap();
        drive(fixture.ctx(), "ui.dialog.confirm", json!({"dialog":"top"})).unwrap();
        fixture.idle(3);
        let accepted = super::super::dialogs::host(fixture.ctx()).with(|host| craft::automation::dialogs::inspect(host));
        assert_ne!(initial[0]["fields"]["tint"], accepted[0]["fields"]["tint"]);
    }
}
