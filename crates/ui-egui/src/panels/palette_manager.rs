//! Project palette management.

use std::{borrow::Cow, cell::Cell, sync::Arc};

use craft::behavior::{DisplayOrder, ItemSource, Selection};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, CollectionEvent, FieldLayout, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, Sizing};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::display::{Shade, Text};
use craft::ui::form::Field;
use craft::ui::list::{List, ListRow, RowEvent, ThumbSize};
use craft::ui::primitives::WellFill;
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::style::UiTokens;
use craft::ui::text::TextField;
use filmcraft_project::HexColor;
use serde_json::json;

use crate::{
    FilmcraftApp,
    widgets::color_picker::{self, ColorEditorEvent, HostedColorEditor},
};

#[derive(Clone)]
struct Entry {
    color: HexColor,
    name: String,
    edit_name: String,
}

struct Rows<'a>(&'a [Entry]);
impl DisplayOrder<usize> for Rows<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn key(&self, at: usize) -> usize {
        at
    }
    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        self.0.get(at).map(|e| Cow::Borrowed(e.name.as_str()))
    }
}
impl ItemSource<usize> for Rows<'_> {}

enum Action {
    Save { old: Option<HexColor>, color: HexColor, name: String },
    Remove(HexColor),
}

/// The project-owned list and editor for saved swatches.
pub(crate) struct PaletteManagerDialog {
    project: Arc<()>,
    entries: Vec<Entry>,
    selection: Selection<usize>,
    editing: bool,
    old: Option<HexColor>,
    name: String,
    /// The value the editor and the app-held system panel share.
    color: craft::color_ui::ui::PickedColor,
    /// The picker layout of the app's colour panel source, pushed by the hosted-panel driver's `poll`.
    layout: craft::color_ui::ui::ColorPickerLayout,
    /// What the last pass reported, for the hosted-panel driver.
    event: Option<ColorEditorEvent>,
    edited: bool,
    action: Option<Action>,
    error: Option<String>,
    /// The editor asked the system panel to open: it does once, as production opened its panel with the editor.
    panel_asked: bool,
    /// Why the system panel could not open: the editor shows its inline picker with this line instead.
    panel_error: Option<String>,
}

impl PaletteManagerDialog {
    fn edit(&mut self, entry: Option<Entry>) {
        self.editing = true;
        self.old = entry.as_ref().map(|e| e.color);
        self.name = entry.as_ref().map(|e| e.edit_name.clone()).unwrap_or_default();
        self.color = color_picker::ColorDraft::new(entry.map_or([128, 128, 128], |e| e.color.0)).color;
        self.event = None;
        self.edited = false;
        self.error = None;
        self.panel_asked = false;
        self.panel_error = None;
    }

    /// Back to the list: the app-held panel closes.
    fn leave_editor(&mut self) {
        self.editing = false;
        self.error = None;
        self.event = Some(ColorEditorEvent::Done);
    }
}

impl HostedColorEditor for PaletteManagerDialog {
    fn poll(&mut self, app: &mut FilmcraftApp, _: &mut egui::Ui) -> Option<ColorEditorEvent> {
        self.layout = match self.panel_error {
            Some(_) => craft::color_ui::ui::ColorPickerLayout::Compact,
            None => app.color_panel.layout(),
        };
        if let Some(event) = self.event.take() {
            return Some(event);
        }
        // The system panel opens with the editor, as production's did; Choose Color brings it back.
        if self.editing && !self.panel_asked && self.layout == craft::color_ui::ui::ColorPickerLayout::SystemPanel {
            self.panel_asked = true;
            return Some(ColorEditorEvent::Choose(self.color));
        }
        if let Some(color) = color_picker::take_panel_color(app)
            && color != self.color
        {
            self.color = color;
            self.edited = true;
            self.error = None;
        }
        None
    }

    fn panel_failed(&mut self, error: &str) {
        if self.editing {
            self.panel_error = Some(error.to_owned());
        }
    }
}

impl StackDialog for PaletteManagerDialog {
    type Result = ();
    fn id(&self) -> DialogId {
        dialog_id("palette")
    }

    fn key(&self) -> Option<&str> {
        Some("palette")
    }

    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<()>> {
        let was_editing = self.editing;
        let buttons = if was_editing {
            // Production's editor read Save, then Cancel, with Save ready from the open.
            vec![
                FooterButton::new(tl!("Save"), DialogRole::Accept).key("save").enabled(self.action.is_none()).stays_open(true).start_place(0),
                FooterButton::new(tl!("Cancel"), DialogRole::Other).key("cancelEdit").stays_open(true).start_place(1),
            ]
        } else {
            vec![FooterButton::new("+", DialogRole::Other).key("add").stays_open(true), FooterButton::new(tl!("Done"), DialogRole::Accept).key("close")]
        };
        let reason = self.error.clone().map(craft::ui::runtime::env::Label::from);
        let title = match (was_editing, self.old) {
            (false, _) => tl!("Project Colors"),
            (true, Some(_)) => tl!("Edit Custom Color"),
            (true, None) => tl!("Add Custom Color"),
        };
        let mut edit = None;
        let mut remove = None;
        // The row a press on its Edit or Remove button picked this pass.
        let (edit_at, remove_at) = (Cell::new(None), Cell::new(None));
        // Half-typed hex digits hold Save off, as production's Save waited for a colour.
        let parsed = Cell::new(true);
        let mut dialog = Dialog::new(title).automation_key("palette").buttons(buttons).refusal(move || reason.clone());
        if was_editing {
            // Production's editor focused nothing at the open.
            dialog = dialog.initial_focus(craft::ui::runtime::focus::Initial::Keep).settle_buttons(|_, buttons| {
                if let Some(save) = buttons.first_mut()
                    && !parsed.get()
                {
                    save.set_enabled(false);
                }
            });
        }
        // Production's was a plain modal: its bold heading at the start, no title bar.
        let shown = craft::ui::runtime::env::with_env(ui, super::custom_colors::plain_modal, |ui| {
            dialog.show(ui, |ui, _| {
                if self.editing {
                    // The name's caption stands over its field, as production's.
                    let name = self.name.clone();
                    Field::new(tl!("Name")).layout(FieldLayout::Above).show(ui, |ui, _| {
                        TextField::new(tl!("Name"), Bind::bound(&mut self.name)).automation_key("palette.name").sizing(Sizing::FillWidth).show(ui);
                    });
                    // a new name alone is an edit to save, as a new colour is
                    if self.name != name {
                        self.edited = true;
                        self.error = None;
                    }
                    if let Some(error) = &self.panel_error {
                        Text::new(tlf!("System color picker unavailable: {error}", error)).tone(Tone::Bad).automation_key("palette.panelError").show(ui);
                    }
                    let picker = color_picker::show(ui, "paletteColor", &mut self.color, None, self.layout);
                    if !picker.events.is_empty() {
                        self.edited = true;
                        self.error = None;
                    }
                    if let Some(event) = ColorEditorEvent::of(&picker, self.color) {
                        self.event = Some(event);
                    }
                    parsed.set(craft::ui::runtime::focus::open_scope(ui.ctx()).is_none_or(|scope| craft::ui::contract::drafts_parse(ui.ctx(), scope)));
                } else {
                    let rows = Rows(&self.entries);
                    let events = List::new(tl!("Project Colors"))
                        .select(SelectMode::Single)
                        .selection(Bind::bound(&mut self.selection))
                        .empty(tl!("No saved colors"))
                        .show_items(ui, &rows, &mut |at, _| {
                            let entry = &self.entries[*at];
                            let [r, g, b] = entry.color.0;
                            #[expect(clippy::disallowed_methods, reason = "the colour is data: a colour saved in the project")]
                            let swatch = egui::Color32::from_rgb(r, g, b);
                            let hex = entry.color.hex();
                            let (row, edit_at, remove_at) = (*at, &edit_at, &remove_at);
                            ListRow::new(entry.name.clone())
                                .automation_key(format!("palette.row.{hex}"))
                                .thumb(ThumbSize::Small, move |cx, rect| {
                                    let radius = UiTokens::corner(cx.style_cx().tokens.shape.radius.sm);
                                    cx.with_draw(|draw| draw.swatch_well(rect, radius, WellFill::Color(swatch.into())));
                                })
                                .thumb_key(format!("palette.swatch.{hex}"))
                                // Edit and Remove are buttons right after the name, Edit first, as production's; the trailing
                                // slots fill from their end.
                                .trailing_after_label(true)
                                .trailing_field(Button::new(tl!("Remove")).automation_key(format!("palette.remove.{hex}")), move |out| {
                                    if out.clicks > 0 {
                                        remove_at.set(Some(row));
                                    }
                                })
                                .trailing_field(Button::new(tl!("Edit")).automation_key(format!("palette.edit.{hex}")), move |out| {
                                    if out.clicks > 0 {
                                        edit_at.set(Some(row));
                                    }
                                })
                        })
                        .events;
                    for event in events {
                        if let CollectionEvent::Item(at, RowEvent::ThumbClicked { .. }) = event {
                            edit = self.entries.get(at).cloned();
                        }
                    }
                    if let Some(at) = edit_at.get() {
                        edit = self.entries.get(at).cloned();
                    }
                    if let Some(at) = remove_at.get() {
                        remove = self.entries.get(at).map(|e| e.color);
                    }
                    Text::new(tl!("Editing or removing a swatch leaves assigned colors unchanged.")).shade(Shade::Muted).show(ui);
                }
            })
        });
        if let Some(entry) = edit {
            self.edit(Some(entry));
        }
        if let Some(color) = remove {
            self.action = Some(Action::Remove(color));
        }
        match (was_editing, shown.output.picked) {
            (true, Some(0)) if self.action.is_none() && parsed.get() => {
                self.action = Some(Action::Save { old: self.old, color: color_picker::ColorDraft { color: self.color }.value(), name: self.name.clone() });
            }
            (true, Some(1)) => self.leave_editor(),
            (false, Some(0)) => self.edit(None),
            _ => {}
        }
        shown.output.result(|| ())
    }
}

/// Opens the palette for the current project.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let dialog = PaletteManagerDialog {
        project: app.session.project_instance.clone(),
        entries: Vec::new(),
        selection: Selection::default(),
        editing: false,
        old: None,
        name: String::new(),
        color: color_picker::ColorDraft::new([128, 128, 128]).color,
        layout: app.color_panel.layout(),
        event: None,
        edited: false,
        action: None,
        error: None,
        panel_asked: false,
        panel_error: None,
    };
    super::dialogs::host(ctx).with(|host| host.open(dialog));
}

/// Updates the list and runs each pending engine command once.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let host = super::dialogs::host(ctx);
    // `None` while the palette is closed: no rows to build
    let Some(stale) = host.with(|h| h.get::<PaletteManagerDialog>().map(|d| (!Arc::ptr_eq(&d.project, &app.session.project_instance)).then(|| d.id()))) else {
        return;
    };
    if let Some(id) = stale {
        host.with(|h| h.cancel_by_id(ctx, id));
        return;
    }
    let entries = app
        .session
        .project
        .custom_colors
        .iter()
        .copied()
        .take(64)
        .map(|color| Entry {
            color,
            name: super::custom_colors::name(app, color),
            edit_name: app.session.project.custom_color_names.get(&color).cloned().unwrap_or_default(),
        })
        .collect();
    let action = host.with(|h| {
        h.get_mut::<PaletteManagerDialog>().and_then(|d| {
            d.entries = entries;
            d.action.take()
        })
    });
    let Some(action) = action else { return };
    let (command, params, saved) = match action {
        Action::Save { old: Some(old), color, name } => ("colors.updateCustom", json!({"color": old, "replacement": color, "name": name}), true),
        Action::Save { old: None, color, name } => ("colors.addCustom", json!({"color": color, "name": name}), true),
        Action::Remove(color) => ("colors.removeCustom", json!({"color": color}), false),
    };
    let result = app.session.execute(command, params);
    host.with(|h| {
        if let Some(d) = h.get_mut::<PaletteManagerDialog>() {
            match result {
                Ok(_) => {
                    if saved {
                        d.leave_editor();
                    }
                    d.error = None;
                }
                Err(e) => d.error = Some(e.to_string()),
            }
        }
    });
}
