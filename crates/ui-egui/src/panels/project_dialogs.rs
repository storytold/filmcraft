//! Hosted Project panel column and preset dialogs.

use std::borrow::Cow;

use craft::behavior::{DisplayOrder, ItemSource};
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, CollectionEvent, Props as _, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::dialog::{DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::display::{Divider, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{List, ListRow, RowEvent};
use craft::ui::patterns::form_dialogs::{ActionEnabled, FormDialog, HostedListManager, ListManagerAction, ListManagerEntry};
use craft::ui::table::{FieldKey, MetadataGroup, MetadataRow, MetadataTable};
use craft::ui::text::TextField;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::{chooser, dialogs, project_forms};

struct Rows<'a>(&'a [String]);
impl DisplayOrder<usize> for Rows<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn key(&self, at: usize) -> usize {
        at
    }
    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(&self.0[at]))
    }
}
impl ItemSource<usize> for Rows<'_> {}

/// Show ordering rows and apply the part pressed in this pass.
fn order_rows(ui: &mut egui::Ui, columns: &mut [String]) {
    let rows = Rows(columns);
    // the dialog's body does not scroll (`collection_body`): the list owns its scroll, as the field table does
    let out = List::<usize>::new(tl!("Column order")).show_items(ui, &rows, &mut |_, cx| {
        let name = &rows.0[cx.at];
        chooser::order_parts(
            ListRow::new(crate::i18n::t(name).to_owned()),
            cx.at,
            rows.0.len(),
            format!("projectDialog.up.{name}"),
            format!("projectDialog.down.{name}"),
        )
    });
    for event in out.events {
        if let CollectionEvent::Item(at, RowEvent::Trailing { part, .. }) = event {
            chooser::apply_move(columns, at, part);
        }
    }
}

/// Production's Metadata Display window: 478 points across, less the dialog's padding on both sides.
const METADATA_DISPLAY: craft::ui::contract::LeastWidth = craft::ui::contract::LeastWidth::Points(462);

/// The rows the Metadata Display field list shows before it scrolls.
const FIELD_ROWS: u16 = 12;

struct MetadataDisplayDialog {
    all: Vec<String>,
    columns: Vec<String>,
    filter: String,
}

impl StackDialog for MetadataDisplayDialog {
    type Result = Vec<String>;
    fn id(&self) -> DialogId {
        dialog_id("projectDialog")
    }
    fn key(&self) -> Option<&str> {
        Some("projectDialog")
    }
    fn confirm(&mut self, _: &egui::Context) -> Option<Self::Result> {
        Some(self.columns.clone())
    }
    fn json_fields(&self) -> Option<Value> {
        Some(json!({"columns": self.columns, "filter": self.filter}))
    }
    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        match field {
            "filter" => self.filter = serde_json::from_value(value).map_err(|e| e.to_string())?,
            "columns" => self.columns = serde_json::from_value(value).map_err(|e| e.to_string())?,
            _ => return Err(format!("unknown field {field}")),
        }
        Ok(())
    }
    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<Self::Result>> {
        let out = FormDialog::new(tl!("Metadata Display"), Bind::bound(&mut self.columns))
            .automation_key("projectDialog")
            .collection_body(true)
            .shaped(super::command_forms::width(METADATA_DISPLAY))
            .show(ui, |ui, _, columns| {
                // Production's layout: a captioned search row over two headed columns split by a rule.
                Row::new().show(ui, |ui, _| {
                    Text::new(tl!("Show:")).show(ui);
                    TextField::search(tl!("Show: Search fields"), Bind::bound(&mut self.filter))
                        .placeholder(tl!("Search fields"))
                        .automation_key("projectDialog.filter")
                        .show(ui);
                });
                // The two columns share the dialog's width, as production's did.
                Row::new().fill_width().show(ui, |ui, _| {
                    Stack::new().fill_width().show(ui, |ui, _| {
                        Text::new(tl!("Project Metadata")).show(ui);
                        let filter = self.filter.to_ascii_lowercase();
                        let shown: Vec<&String> = self.all.iter().filter(|name| name.to_ascii_lowercase().contains(&filter)).collect();
                        let groups = vec![MetadataGroup::new(
                            "",
                            shown
                                .iter()
                                .map(|name| {
                                    let row = MetadataRow::new(crate::i18n::t(name), "").key(name.to_string());
                                    if name.as_str() == "Name" { row.locked() } else { row }
                                })
                                .collect(),
                        )];
                        // Production's field list shows twelve rows and scrolls the rest, so the dialog fits the window.
                        let mut table = MetadataTable::new(tl!("Project Metadata"), &groups).choose(Bind::bound(&mut *columns)).max_rows(FIELD_ROWS);
                        for (at, name) in shown.iter().enumerate() {
                            table = table.field_key(FieldKey::Field(0, at), format!("projectDialog.field.{name}"));
                        }
                        table.show(ui);
                        if Button::new(tl!("Add Property…")).automation_key("projectDialog.addProperty").show(ui).clicks > 0 {
                            let name = self.filter.trim();
                            if !name.is_empty() {
                                // the column's id: a known field's own key, else the custom field exactly as typed (#2535)
                                let column = filmcraft_engine::project_panel::metadata_column(name);
                                if !columns.contains(&column) {
                                    columns.push(column);
                                }
                            }
                        }
                    });
                    Divider::vertical().show(ui);
                    Stack::new().fill_width().show(ui, |ui, _| {
                        Text::new(tl!("Column order")).show(ui);
                        order_rows(ui, columns);
                    });
                });
                true
            });
        match (out.accepted, out.closed) {
            (Some(columns), _) => Some(DialogResult::Ok(columns)),
            (None, Some(_)) => Some(DialogResult::Cancel),
            _ => None,
        }
    }
}

/// Open the metadata column chooser.
pub(crate) fn open_metadata_display(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let dialog = MetadataDisplayDialog {
        all: filmcraft_engine::project_panel::all_columns(&app.session.project),
        columns: app.session.prefs.project_panel.view.columns.iter().map(|c| c.name.clone()).collect(),
        filter: String::new(),
    };
    dialogs::host(ctx).with(|host| {
        host.open(dialog);
    });
}

/// Open the form for saving a view preset.
pub(crate) fn open_save_preset(app: &mut FilmcraftApp, ctx: &egui::Context) {
    project_forms::open_save_preset(app, ctx);
}

/// Entry kinds: a slot holding a preset and an empty slot.
const FILLED: u32 = 0;
const EMPTY: u32 = 1;

/// One row per slot, labelled `{n}. {name}`; the entry's id is the 1-based slot, and the row is keyed
/// `projectDialog.preset.<slot>`, production's key.
fn preset_entries(app: &FilmcraftApp) -> Vec<ListManagerEntry> {
    (0..filmcraft_engine::project_panel::PRESET_SLOTS)
        .map(|i| {
            let preset = app.session.prefs.project_panel.presets.get(i).and_then(Option::as_ref);
            let label = match preset {
                Some(p) => format!("{}. {}", i + 1, p.name),
                None => tlf!("{n}. (empty)", n = i + 1),
            };
            let entry =
                ListManagerEntry::new((i + 1).to_string(), label).edit_name(preset.map_or("", |p| p.name.as_str())).key_tail(format!("preset.{}", i + 1));
            entry.kind(if preset.is_some() { FILLED } else { EMPTY })
        })
        .collect()
}

/// Open the saved view preset manager.
pub(crate) fn open_manage_presets(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let on_filled = ActionEnabled::on_entry_of_kind(FILLED);
    let actions = vec![
        ListManagerAction::new("rename", tl!("Rename"), on_filled).keeps_open(),
        ListManagerAction::new("restore", tl!("Restore"), on_filled).keeps_open(),
        ListManagerAction::new("delete", tl!("Delete"), on_filled).keeps_open(),
        ListManagerAction::new("overwrite", tl!("Overwrite with Current View"), ActionEnabled::on_entry()).keeps_open(),
    ];
    let first = app.session.prefs.project_panel.presets.iter().position(Option::is_some).unwrap_or(0);
    let mut dialog = HostedListManager::new("projectDialog", tl!("Manage Saved View Presets"), tl!("Name"), actions)
        .automation_key("projectDialog")
        .independent_selection()
        .entries(preset_entries(app))
        .cancel_label(tl!("Done"));
    dialog.select((first + 1).to_string());
    dialogs::host(ctx).with(|host| {
        host.open(dialog);
    });
}

/// Apply answers from the metadata chooser and preset manager.
pub(crate) fn pump(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let host = dialogs::host(ctx);
    let columns = host.with(|host| host.take::<MetadataDisplayDialog>().and_then(DialogResult::ok));
    if let Some(columns) = columns
        && let Err(error) = app.session.execute("project.columns.set", json!({"columns": columns}))
    {
        app.ui.status = error.to_string();
    }
    let choice = host.with(|host| host.get_mut_by_id::<HostedListManager>(dialog_id("projectDialog")).and_then(HostedListManager::take_choice));
    if let Some(choice) = choice
        && let Some(slot) = choice.entry.as_deref().and_then(|id| id.parse::<usize>().ok())
    {
        let command = match choice.action.as_str() {
            "rename" => "project.viewPreset.rename",
            "restore" => "project.viewPreset.restore",
            "delete" => "project.viewPreset.delete",
            "overwrite" => "project.viewPreset.saveAs",
            _ => return,
        };
        let name = if choice.action == "overwrite" && choice.name.trim().is_empty() { Value::Null } else { json!(choice.name) };
        if let Err(error) = app.session.execute(command, json!({"slot": slot, "name": name})) {
            app.ui.status = error.to_string();
        }
        let entries = preset_entries(app);
        host.with(|host| {
            if let Some(dialog) = host.get_mut_by_id::<HostedListManager>(dialog_id("projectDialog")) {
                dialog.set_entries(entries);
            }
        });
    }
}
