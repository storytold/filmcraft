use super::{FilmcraftApp, apply_preset, json, preset_key, settings_json};
use craft::behavior::{IconId, Selection, SelectionChange};
use craft::host::PickRequest;
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, LeastWidth, MemoKey, MemoProps, Props as _, Show as _, ShowContainer as _};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::patterns::presets::{
    PresetBrowser, PresetEvent, PresetFns, PresetListStyle, PresetMark, PresetRow, PresetRowMenu, PresetSource, PresetState, PresetView,
};
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::text::TextField;
use serde_json::Value;

/// The preset rows the Preset Manager shows before its list scrolls, and the rows it stays as tall as: production's
/// 340-point list held twelve rows, group heads among them, 28 points apart.
const MANAGER_PRESET_ROWS: u16 = 12;

#[derive(Clone)]
struct Preset {
    name: String,
    description: String,
    category: String,
    format: String,
    builtin: bool,
    favorite: bool,
}

impl MemoProps for Preset {
    fn key(&self, key: &mut MemoKey) {
        self.name.key(key);
        self.description.key(key);
        self.category.key(key);
        self.format.key(key);
        self.builtin.key(key);
        self.favorite.key(key);
    }
}

fn snapshot(app: &FilmcraftApp) -> Vec<Preset> {
    app.session
        .export_presets
        .all()
        .into_iter()
        .map(|p| Preset {
            favorite: app.session.export_presets.is_favorite(&p.name),
            name: p.name,
            description: p.description,
            category: p.category,
            format: p.settings.format.label().to_owned(),
            builtin: p.builtin,
        })
        .collect()
}

enum Request {
    Favorite(String, bool),
    Save(String),
    Delete(String),
    Import,
    Export(String),
}

/// A button at the start of the Preset Manager's footer.
#[derive(Clone, Copy)]
enum Tool {
    Import,
    Export,
    Delete,
}

/// The preset browser and its pending commands.
pub struct PresetManagerDialog {
    state: PresetState<String>,
    favorites_only: bool,
    selected: Option<String>,
    save_name: String,
    presets: Vec<Preset>,
    requests: Vec<Request>,
}

impl PresetManagerDialog {
    fn new(selected: String, presets: Vec<Preset>) -> Self {
        Self { state: PresetState::new(), favorites_only: false, selected: Some(selected), save_name: String::new(), presets, requests: Vec::new() }
    }
}

impl StackDialog for PresetManagerDialog {
    type Result = String;

    fn id(&self) -> DialogId {
        dialog_id("presetManager")
    }
    fn key(&self) -> Option<&str> {
        Some("presetManager")
    }
    fn confirm(&mut self, _: &egui::Context) -> Option<String> {
        self.selected.as_ref().filter(|name| self.presets.iter().any(|p| preset_key(&p.name) == preset_key(name))).cloned()
    }
    fn json_fields(&self) -> Option<Value> {
        Some(json!({"query": self.state.filter, "favoritesOnly": self.favorites_only, "selected": self.selected, "saveName": self.save_name}))
    }
    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        match field {
            "query" => self.state.filter = value.as_str().ok_or_else(|| format!("`{field}` requires a string"))?.to_owned(),
            "favoritesOnly" => self.favorites_only = value.as_bool().ok_or_else(|| format!("`{field}` requires a boolean"))?,
            "selected" => {
                self.selected =
                    if value.is_null() { None } else { Some(value.as_str().ok_or_else(|| format!("`{field}` requires a string or null"))?.to_owned()) }
            }
            "saveName" => self.save_name = value.as_str().ok_or_else(|| format!("`{field}` requires a string"))?.to_owned(),
            _ => return Err(format!("unknown field `{field}`")),
        }
        Ok(())
    }
    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<String>> {
        let selected = self.selected.as_ref().and_then(|name| self.presets.iter().find(|p| preset_key(&p.name) == preset_key(name)));
        let selected_valid = selected.is_some();
        let can_delete = selected.is_some_and(|p| !p.builtin);
        let source = PresetSource::new(
            (self.presets.clone(), self.favorites_only),
            PresetFns::new(|(presets, favorites_only): &(Vec<Preset>, bool), _| {
                let mut rows = Vec::new();
                let mut category = String::new();
                for p in presets.iter().filter(|p| !*favorites_only || p.favorite) {
                    if category != p.category {
                        category.clone_from(&p.category);
                        rows.push(PresetRow::group(format!("group:{category}"), crate::i18n::t(&category), 0));
                    }
                    let mut row = PresetRow::item(p.name.clone(), crate::i18n::t(&p.name), 1)
                        .caption(p.format.clone())
                        .tooltip(crate::i18n::t(&p.description))
                        .keywords([
                            p.name.clone(),
                            p.description.clone(),
                            crate::i18n::t(&p.description).to_owned(),
                            p.category.clone(),
                            crate::i18n::t(&p.category).to_owned(),
                        ])
                        .mark(p.favorite)
                        .automation_key(format!("presetManager.item.{}", p.name));
                    if !p.builtin {
                        row = row.tag(tl!("User"));
                    }
                    rows.push(row);
                }
                rows
            }),
        );
        let selection = self.selected.clone().map(Selection::single).unwrap_or_default();
        let mut activate = None;
        let buttons = [
            FooterButton::new(tl!("Cancel"), DialogRole::Cancel).key("cancel"),
            FooterButton::new(tl!("OK"), DialogRole::Accept).key("ok").enabled(selected_valid),
        ];
        // Import…, Export… and Delete stand at the footer's start, apart from Cancel and OK at its end, as production's.
        let tool = std::cell::Cell::new(None::<Tool>);
        let tools = |ui: &mut egui::Ui, _: &mut craft::ui::dialog::FooterCx<'_, '_, '_>| {
            Row::new().show(ui, |ui, _| {
                for (which, label, key, enabled) in [
                    (Tool::Import, tl!("Import…"), "presetManager.import", true),
                    (Tool::Export, tl!("Export…"), "presetManager.export", selected_valid),
                    (Tool::Delete, tl!("Delete"), "presetManager.delete", can_delete),
                ] {
                    if Button::new(label).enabled(enabled).automation_key(key).show(ui).clicks > 0 {
                        tool.set(Some(which));
                    }
                }
            });
        };
        // A pick list: production's window kept its width whatever the search and Favorites only left in the list.
        let shown = Dialog::new(tl!("Preset Manager"))
            .automation_key("presetManager")
            .resizable(true)
            .least_width(LeastWidth::ListDialog)
            .buttons(buttons)
            .footer(tools)
            .show(ui, |ui, _| {
                let out = PresetBrowser::new(tl!("Presets"), Bind::bound(&mut self.state), &source)
                    .selection(Bind::given(selection.clone()))
                    .view_lock(PresetView::List)
                    .list_style(PresetListStyle::Names)
                    .toolbar(true)
                    .search_key("presetManager.search")
                    .row_menu(PresetRowMenu::Off)
                    .max_rows(MANAGER_PRESET_ROWS)
                    // Production's list kept its 340 points whatever the search and Favorites only left in it.
                    .min_rows(MANAGER_PRESET_ROWS)
                    .tools(|ui| {
                        Checkbox::new(Bind::bound(&mut self.favorites_only))
                            .label(tl!("Favorites only"))
                            .automation_key("presetManager.favoritesOnly")
                            .show(ui);
                    })
                    .mark(
                        // A favourite's star is filled in the attention tone, production's gold, so a favourite reads as marked.
                        PresetMark::new(IconId::new("star_filled"), IconId::new("star"), tl!("Show in the Preset menu"))
                            .tooltip(tl!("Show in the Preset menu"))
                            .on_tone(craft::theme::variant::Tone::Warn),
                    )
                    .show(ui);
                for event in out.events {
                    match event {
                        PresetEvent::Selection(change) => match change {
                            SelectionChange::Set(keys) => self.selected = keys.last().cloned(),
                            SelectionChange::Toggle(key) => self.selected = Some(key),
                            SelectionChange::Clear => self.selected = None,
                            _ => {}
                        },
                        PresetEvent::Select { key, .. } => self.selected = Some(key),
                        PresetEvent::Activate { key, .. } => {
                            self.selected = Some(key.clone());
                            activate = Some(key);
                        }
                        PresetEvent::Mark { target, on, .. } => self.requests.push(Request::Favorite(target, on)),
                        _ => {}
                    }
                }
                if let Some(p) = self.selected.as_ref().and_then(|name| self.presets.iter().find(|p| preset_key(&p.name) == preset_key(name))) {
                    Text::new(crate::i18n::t(&p.description).to_owned()).shade(Shade::Muted).show(ui);
                }
                Row::new().show(ui, |ui, _| {
                    Text::new(tl!("Save current settings as:")).show(ui);
                    TextField::new(tl!("Preset name"), Bind::bound(&mut self.save_name))
                        .placeholder(tl!("Preset name"))
                        .automation_key("presetManager.saveName")
                        .show(ui);
                    if Button::new(tl!("Save")).enabled(!self.save_name.trim().is_empty()).automation_key("presetManager.save").show(ui).clicks > 0 {
                        let name = self.save_name.trim().to_owned();
                        self.selected = Some(name.clone());
                        self.requests.push(Request::Save(name));
                    }
                });
            });
        match tool.get() {
            Some(Tool::Import) => self.requests.push(Request::Import),
            Some(Tool::Export) => {
                if let Some(name) = self.selected.clone() {
                    self.requests.push(Request::Export(name));
                }
            }
            Some(Tool::Delete) => {
                if let Some(name) = self.selected.clone() {
                    self.requests.push(Request::Delete(name));
                }
            }
            None => {}
        }
        if let Some(name) = activate {
            return Some(DialogResult::Ok(name));
        }
        shown.output.result(|| self.selected.clone().unwrap_or_default())
    }
}

/// Opens the preset manager for the current export settings.
pub fn open(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let dialog = PresetManagerDialog::new(app.ui.export.preset.clone(), snapshot(app));
    app.ui.export.manager_dialog = Some(crate::panels::dialogs::host(ctx).with(|h| h.open(dialog)));
}

/// Applies the requests and answer produced by this pass of the dialog.
pub fn poll(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(id) = app.ui.export.manager_dialog else { return };
    let host = crate::panels::dialogs::host(ctx);
    let requests = host.with(|h| h.get_mut_by_id::<PresetManagerDialog>(id).map(|dialog| std::mem::take(&mut dialog.requests)).unwrap_or_default());
    for request in requests {
        let command = match request {
            Request::Favorite(name, on) => Some(("export.presets.favorite", json!({"name": name, "favorite": on}))),
            Request::Save(name) => Some(("export.presets.save", json!({"name": name, "settings": settings_json(&app.ui.export.settings)}))),
            Request::Delete(name) => Some(("export.presets.delete", json!({"name": name}))),
            Request::Import => {
                app.pick_ui(PickRequest::open("export-presets").title(tl!("Export presets")).filter("JSON", &["json"]), |app, picked| {
                    if let Some(path) = picked.first_path() {
                        if let Err(e) = app.session.execute("export.presets.import", json!({"path": path})) {
                            app.ui.status = e.to_string();
                        }
                    } else {
                        app.ui.status = tl!("Import: no file chosen (agents: export.presets.import {path})").into();
                    }
                });
                None
            }
            Request::Export(name) => {
                let file = format!("{name}.json");
                app.pick_ui(PickRequest::save("export-presets").title(tl!("Export presets")).filter("JSON", &["json"]).file_name(file), move |app, picked| {
                    if let Some(path) = picked.first_path() {
                        if let Err(e) = app.session.execute("export.presets.export", json!({"path": path, "names": [name]})) {
                            app.ui.status = e.to_string();
                        }
                    } else {
                        app.ui.status = tl!("Export: no file chosen (agents: export.presets.export {path, names})").into();
                    }
                });
                None
            }
        };
        if let Some((command, params)) = command
            && let Err(e) = app.session.execute(command, params)
        {
            app.ui.status = e.to_string();
        }
    }
    // The library after this pass's commands, so the dialog's next show lists a save, a delete or a favourite.
    let presets = snapshot(app);
    host.with(|h| {
        if let Some(dialog) = h.get_mut_by_id::<PresetManagerDialog>(id) {
            dialog.presets = presets;
        }
    });
    if let Some(result) = host.with(|h| h.take_by_id::<PresetManagerDialog>(id)) {
        app.ui.export.manager_dialog = None;
        if let DialogResult::Ok(name) = result {
            apply_preset(app, &name);
        }
    }
}
