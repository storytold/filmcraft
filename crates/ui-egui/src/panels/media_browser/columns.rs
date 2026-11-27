//! The Media Browser's hosted column chooser.

use std::borrow::Cow;

use craft::behavior::{ColumnKey, ColumnWidth, DisplayOrder, ItemSource};
use craft::ui::contract::{Bind, CollectionEvent, ColumnSpec, Props as _, SelectMode, ShowCollection as _, ToggleColumn};
use craft::ui::dialog::{DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::list::{ListRow, RowEvent, ToggleCell, ToggleState};
use craft::ui::patterns::form_dialogs::FormDialog;
use craft::ui::table::Table;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::{chooser, dialogs};

const SHOW: ColumnKey = ColumnKey::new("show");
const NAME: ColumnKey = ColumnKey::new("name");

struct EditColumnsDialog {
    columns: Vec<String>,
}

/// One row per column the browser can show; the check says whether it is chosen.
struct Choices<'a> {
    chosen: &'a [String],
}

impl Choices<'_> {
    fn position(&self, at: usize) -> Option<usize> {
        let name = filmcraft_engine::media_browser::ALL_COLUMNS[at];
        self.chosen.iter().position(|c| c == name)
    }
}

impl DisplayOrder<usize> for Choices<'_> {
    fn len(&self) -> usize {
        filmcraft_engine::media_browser::ALL_COLUMNS.len()
    }
    fn key(&self, at: usize) -> usize {
        at
    }
    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(filmcraft_engine::media_browser::ALL_COLUMNS[at]))
    }
}

impl ItemSource<usize> for Choices<'_> {
    fn toggled(&self, at: usize, column: &ColumnKey) -> bool {
        *column == SHOW && self.position(at).is_some()
    }
    fn toggle_enabled(&self, at: usize, _: &ColumnKey) -> bool {
        filmcraft_engine::media_browser::ALL_COLUMNS[at] != "Name"
    }
}

impl StackDialog for EditColumnsDialog {
    type Result = Vec<String>;
    fn id(&self) -> DialogId {
        dialog_id("mediaBrowser.columns")
    }
    fn key(&self) -> Option<&str> {
        Some("mediaBrowser.columns")
    }
    fn confirm(&mut self, _: &egui::Context) -> Option<Self::Result> {
        Some(self.columns.clone())
    }
    fn json_fields(&self) -> Option<Value> {
        Some(json!({"columns": self.columns}))
    }
    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        if field != "columns" {
            return Err(format!("unknown field {field}"));
        }
        self.columns = serde_json::from_value(value).map_err(|e| e.to_string())?;
        Ok(())
    }
    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<Self::Result>> {
        let out = FormDialog::new(tl!("Edit Columns"), Bind::bound(&mut self.columns)).automation_key("mediaBrowser.columns").show(ui, |ui, _, columns| {
            let source = Choices { chosen: columns };
            let specs = vec![ColumnSpec::toggle(SHOW, tl!("Show"), ToggleColumn::sweepable()), ColumnSpec::new(NAME, tl!("Column"), ColumnWidth::fill(1.0))];
            let table = Table::<usize>::new(tl!("Columns"), specs).select(SelectMode::Single).header(false).show_items(ui, &source, &mut |_, cx| {
                let name = filmcraft_engine::media_browser::ALL_COLUMNS[cx.at];
                let row = ListRow::new(crate::i18n::t(name)).cells(cx.cells()).toggle(ToggleCell::check(
                    SHOW,
                    ToggleState::of(source.toggled(cx.at, &SHOW)),
                    crate::i18n::t(name),
                ));
                let row = row.lead_key(format!("mediaBrowser.columns.{name}"));
                match source.position(cx.at) {
                    // Name stays first and has no ordering buttons.
                    Some(at) if at > 0 => chooser::order_parts(
                        row,
                        at,
                        source.chosen.len(),
                        format!("mediaBrowser.columns.up.{name}"),
                        format!("mediaBrowser.columns.down.{name}"),
                    ),
                    _ => row,
                }
            });
            let mut edited = columns.clone();
            for event in table.events {
                match event {
                    CollectionEvent::Toggle(edit) => {
                        let Some(toggle) = edit.value() else { continue };
                        let name = filmcraft_engine::media_browser::ALL_COLUMNS[toggle.key];
                        let at = edited.iter().position(|c| c == name);
                        match (at, toggle.on) {
                            (None, true) => edited.push(name.to_owned()),
                            (Some(at), false) => {
                                edited.remove(at);
                            }
                            _ => {}
                        }
                    }
                    CollectionEvent::Item(row, RowEvent::Trailing { part, .. }) => {
                        let name = filmcraft_engine::media_browser::ALL_COLUMNS[row];
                        if let Some(at) = edited.iter().position(|c| c == name) {
                            chooser::apply_move(&mut edited, at, part);
                        }
                    }
                    _ => {}
                }
            }
            *columns = edited;
            true
        });
        match (out.accepted, out.closed) {
            (Some(columns), _) => Some(DialogResult::Ok(columns)),
            (None, Some(_)) => Some(DialogResult::Cancel),
            _ => None,
        }
    }
}

/// Open the Media Browser column chooser.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let dialog = EditColumnsDialog { columns: app.session.prefs.media_browser.columns.clone() };
    dialogs::host(ctx).with(|host| {
        host.open(dialog);
    });
}

/// Apply an accepted column selection.
pub(crate) fn pump(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let columns = dialogs::host(ctx).with(|host| host.take::<EditColumnsDialog>().and_then(DialogResult::ok));
    if let Some(columns) = columns {
        if let Err(error) = app.session.execute("mediaBrowser.settings", json!({"columns": columns})) {
            app.ui.status = error.to_string();
        }
    }
}
