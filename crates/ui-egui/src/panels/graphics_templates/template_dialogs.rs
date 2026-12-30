//! Hosted forms for exporting templates and replacing project fonts.

use craft::behavior::{ColumnKey, ColumnWidth, DisplayOrder, ItemSource};
use craft::ui::contract::{Bind, CollectionEvent, ColumnSpec, Props as _, Show as _, ShowCollection as _, ToggleColumn};
use craft::ui::display::Text;
use craft::ui::list::{ListRow, ToggleCell, ToggleState};
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::table::Table;
use craft::ui::text::TextField;
use filmcraft_project::graphic::{self, layer_display_name, layer_indices};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::command_forms::{self, Accepted, FormOwner};

#[derive(Clone)]
struct ExportControl {
    layer: usize,
    param: &'static str,
    name: String,
    group: String,
    on: bool,
}

const ENABLED: ColumnKey = ColumnKey::new("on");
const NAME: ColumnKey = ColumnKey::new("name");
const GROUP: ColumnKey = ColumnKey::new("group");
const PROPERTY: ColumnKey = ColumnKey::new("property");
const FAMILY: ColumnKey = ColumnKey::new("family");
const STYLE: ColumnKey = ColumnKey::new("style");
const COUNT: ColumnKey = ColumnKey::new("count");

struct ExportRows<'a> {
    controls: &'a [ExportControl],
    enabled: Vec<bool>,
    names: Vec<String>,
    groups: Vec<String>,
}

impl DisplayOrder<usize> for ExportRows<'_> {
    fn len(&self) -> usize {
        self.controls.len()
    }
    fn key(&self, at: usize) -> usize {
        at
    }
}
impl ItemSource<usize> for ExportRows<'_> {
    fn toggled(&self, at: usize, column: &ColumnKey) -> bool {
        *column == ENABLED && self.enabled.get(at).copied().unwrap_or(false)
    }
}

struct FontRows<'a>(&'a [(String, String, usize, bool)]);
impl DisplayOrder<usize> for FontRows<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn key(&self, at: usize) -> usize {
        at
    }
}
impl ItemSource<usize> for FontRows<'_> {}

struct ExportForm {
    clip: u64,
    controls: Vec<ExportControl>,
}

impl FormOwner for ExportForm {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let controls: Vec<Value> = self
            .controls
            .iter()
            .enumerate()
            .filter(|(index, _)| fields.bool(&format!("control.{index}.on")).unwrap_or(false))
            .map(|(index, control)| {
                json!({
                    "layer": control.layer,
                    "param": control.param,
                    "name": fields.text(&format!("control.{index}.name")).unwrap_or(&control.name),
                    "group": fields.text(&format!("control.{index}.group")).unwrap_or_default(),
                })
            })
            .collect();
        let params = json!({
            "clip": self.clip,
            "name": fields.text("name").unwrap_or_default(),
            "category": fields.text("category").unwrap_or_default(),
            "description": fields.text("description").unwrap_or_default(),
            "controls": controls,
        });
        match app.session.execute("graphics.template.export", params) {
            Ok(value) => {
                app.ui.status = tlf!("Exported graphics template to {path}", path = value["path"].as_str().unwrap_or_default());
                Accepted::Close
            }
            Err(error) => Accepted::Refused(error.to_string()),
        }
    }
}

struct ReplaceForm;

impl FormOwner for ReplaceForm {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &ParamResult) -> Accepted {
        let fields = &result.fields;
        let params = json!({"from": fields.text("from").unwrap_or_default(), "to": fields.text("to").unwrap_or_default()});
        match app.session.execute("file.replaceFonts", params) {
            Ok(value) => {
                app.ui.status = tlf!("Replaced {n} font uses", n = value["replaced"]);
                Accepted::Close
            }
            Err(error) => Accepted::Refused(error.to_string()),
        }
    }
}

fn build_export(ctx: &egui::Context, name: String, controls: Vec<ExportControl>) -> HostedParamDialog {
    let mut fields = DialogFields::new();
    fields.set("name", name);
    fields.set("category", tl!("My Templates"));
    fields.set("description", "");
    for (index, control) in controls.iter().enumerate() {
        fields.set(format!("control.{index}.on"), control.on);
        fields.set(format!("control.{index}.name"), control.name.clone());
        fields.set(format!("control.{index}.group"), control.group.clone());
    }
    HostedParamDialog::command(ctx, "exportTemplate", fields, move |fields| {
        let mut params = vec![
            Param::new("name", tl!("Name").to_string(), ParamKind::text("")),
            Param::new("category", tl!("Category").to_string(), ParamKind::text(tl!("My Templates"))),
            Param::new("description", tl!("Description").to_string(), ParamKind::text("")),
            Param::section(tl!("Editable properties").to_string()),
        ];
        let rows = controls.clone();
        let companions: Vec<_> =
            (0..rows.len()).flat_map(|index| [format!("control.{index}.on"), format!("control.{index}.name"), format!("control.{index}.group")]).collect();
        params.push(
            Param::custom("controls", tl!("Editable properties").to_string(), move |ui, fields, context| {
                let source = ExportRows {
                    controls: &rows,
                    enabled: rows.iter().enumerate().map(|(index, row)| fields.bool(&format!("control.{index}.on")).unwrap_or(row.on)).collect(),
                    names: rows.iter().enumerate().map(|(index, row)| fields.text(&format!("control.{index}.name")).unwrap_or(&row.name).to_owned()).collect(),
                    groups: rows
                        .iter()
                        .enumerate()
                        .map(|(index, row)| fields.text(&format!("control.{index}.group")).unwrap_or(&row.group).to_owned())
                        .collect(),
                };
                let edits = std::cell::RefCell::new(Vec::new());
                let group_edits = std::cell::RefCell::new(Vec::new());
                let columns = vec![
                    ColumnSpec::toggle(ENABLED, "", ToggleColumn::default()),
                    ColumnSpec::new(NAME, tl!("Name").to_string(), ColumnWidth::fill(1.0)),
                    ColumnSpec::new(GROUP, tl!("Group").to_string(), ColumnWidth::fill(1.0)),
                    ColumnSpec::new(PROPERTY, tl!("Property").to_string(), ColumnWidth::Content),
                ];
                let out = Table::<usize>::new(tl!("Editable properties").to_string(), columns).max_rows(8).show_items(ui, &source, &mut |index, icx| {
                    let index = *index;
                    let control = &source.controls[index];
                    let mut input = TextField::new(tl!("Property name").to_string(), Bind::given(source.names[index].clone()));
                    if let Some(key) = context.part_key(&format!("control.{index}.name")) {
                        input = input.automation_key(key);
                    }
                    let mut group_input = TextField::new(tl!("Group").to_string(), Bind::given(source.groups[index].clone()));
                    if let Some(key) = context.part_key(&format!("control.{index}.group")) {
                        group_input = group_input.automation_key(key);
                    }
                    let edits = &edits;
                    let group_edits = &group_edits;
                    let mut row = ListRow::new(control.name.clone())
                        .cells(icx.cells())
                        .striped(icx.row.striped)
                        .toggle(ToggleCell::check(ENABLED, ToggleState::of(source.enabled[index]), tl!("Include {row}").to_string()))
                        .cell(PROPERTY, control.param.replace('_', " "))
                        .cell_field(NAME, input, move |out| edits.borrow_mut().push((index, out)))
                        .cell_field(GROUP, group_input, move |out| group_edits.borrow_mut().push((index, out)));
                    if let Some(key) = context.part_key(&format!("control.{index}")) {
                        row = row.automation_key(key);
                    }
                    row
                });
                let mut toggles = craft::behavior::EditEvents::new();
                for event in &out.events {
                    if let CollectionEvent::Toggle(edit) = event
                        && let Some(change) = edit.landed()
                    {
                        fields.set(format!("control.{}.on", change.key), change.on);
                    }
                    if let CollectionEvent::Toggle(edit) = event {
                        toggles.push(edit.clone());
                    }
                }
                context.gesture(&toggles);
                for (index, edit) in edits.into_inner() {
                    context.gesture(&edit.events);
                    if let Some(value) = edit.events.landed() {
                        fields.set(format!("control.{index}.name"), value.clone());
                    }
                }
                for (index, edit) in group_edits.into_inner() {
                    context.gesture(&edit.events);
                    if let Some(value) = edit.events.landed() {
                        fields.set(format!("control.{index}.group"), value.clone());
                    }
                }
                out.response
            })
            .companions(companions)
            .full_width(),
        );
        params.push(
            Param::custom("saveNote", "", |ui, _, _| {
                Text::new(tl!("Saved as a FilmCraft graphics template (.fcgt) in your templates folder.").to_string())
                    .shade(craft::ui::display::Shade::Faint)
                    .show(ui)
            })
            .full_width(),
        );
        // The accept button names the dialog's verb, as production's.
        ParamDialog::command("exportTemplate", tl!("Export As Motion Graphics Template").to_string(), params)
            .ok_label(tl!("Export").into())
            // Production's row: Export, then Cancel, in a window 420 px wide.
            .button_places(0, 1)
            .shaped(crate::panels::command_forms::width(crate::panels::command_forms::MENU_DIALOG))
            .values(Bind::bound(fields))
    })
}

fn build_replace(ctx: &egui::Context, used: Vec<(String, String, usize)>) -> HostedParamDialog {
    let mut families = Vec::<String>::new();
    let used_rows: Vec<_> =
        used.iter().map(|(family, style, count)| (family.clone(), style.clone(), *count, filmcraft_text::resolve(family, style).missing)).collect();
    for (family, _, _) in &used {
        if !families.iter().any(|f| f.eq_ignore_ascii_case(family)) {
            families.push(family.clone());
        }
    }
    let from = families.first().cloned().unwrap_or_default();
    let mut fields = DialogFields::new();
    fields.set("from", from.clone());
    fields.set("to", filmcraft_text::fonts::DEFAULT_FAMILY);
    HostedParamDialog::command(ctx, "replaceFonts", fields, move |fields| {
        let options = families.iter().map(|family| (family.clone(), family.clone().into())).collect();
        let rows = used_rows.clone();
        let mut params = vec![
            Param::custom("used", tl!("Fonts used in the project").to_string(), move |ui, _, _| {
                let columns = vec![
                    ColumnSpec::new(FAMILY, tl!("Family").to_string(), ColumnWidth::fill(1.0)),
                    ColumnSpec::new(STYLE, tl!("Style").to_string(), ColumnWidth::Content),
                    ColumnSpec::new(COUNT, tl!("Uses").to_string(), ColumnWidth::Content).numeric(),
                ];
                Table::<usize>::new(tl!("Fonts used in the project").to_string(), columns)
                    .striped(true)
                    .max_rows(12)
                    .show_items(ui, &FontRows(&rows), &mut |index, icx| {
                        let (family, style, count, missing) = &rows[*index];
                        let mut row =
                            ListRow::new(family.clone()).cells(icx.cells()).striped(icx.row.striped).cell(STYLE, style.clone()).cell(COUNT, count.to_string());
                        if *missing {
                            row = row.cell_field(FAMILY, Text::new(tlf!("{f} (missing)", f = family)).tone(craft::theme::variant::Tone::Warn), |_| {});
                        }
                        row
                    })
                    .response
            })
            .full_width(),
        ];
        params.push(Param::new("from", tl!("Replace").to_string(), ParamKind::choice(options, Some(from.clone()))));
        params.push(
            Param::custom("to", tl!("With").to_string(), |ui, fields, context| {
                let mut family = fields.text("to").unwrap_or(filmcraft_text::fonts::DEFAULT_FAMILY).to_owned();
                let mut picker =
                    craft::font_manager::picker::FontPicker::new(tl!("With").to_string(), Bind::bound(&mut family), craft::font_catalog::Catalog::global());
                if let Some(key) = context.part_key("to") {
                    picker = picker.automation_key(key);
                }
                let out = picker.show(ui);
                context.gesture(&out.edit.events);
                fields.set("to", family);
                out.edit.response
            })
            .opens_with(filmcraft_text::fonts::DEFAULT_FAMILY)
            // 'Replace: [family] with: [family]' is one line, as production's.
            .beside_previous(),
        );
        // Production's row: OK, then Cancel.
        ParamDialog::command("replaceFonts", tl!("Replace Fonts in Projects").to_string(), params).values(Bind::bound(fields)).button_places(0, 1)
    })
}

/// Routes commands whose empty arguments open a template-related dialog.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    let empty = params.as_object().is_none_or(|m| m.is_empty());
    match id {
        "graphics.template.install" if params.get("path").is_none() => {
            let request = craft::host::PickRequest::open("graphicsTemplate")
                .title(tl!("FilmCraft Graphics Template"))
                .filter(tl!("FilmCraft Graphics Template"), &["fcgt"]);
            Some(app.pick(request, |app, picked| {
                if let craft::host::Picked::Paths(paths) = picked
                    && let Some(path) = paths.first()
                    && let Err(error) = app.session.execute("graphics.template.install", json!({"path": path.to_string_lossy()}))
                {
                    app.ui.status = error.to_string();
                }
            }))
        }
        "graphics.template.export" | "file.exportGraphicsTemplate" if empty => {
            let Some(clip) = filmcraft_engine::graphics::target_clip(&app.session, &Value::Null) else {
                return Some(Err("select a graphic clip".into()));
            };
            let Some(item) = app.session.active_sequence().and_then(|sequence| sequence.find_item(clip)).map(|(_, item)| item) else {
                return Some(Err("select a graphic clip".into()));
            };
            let link = item.graphic.as_ref().and_then(|meta| meta.template.as_ref());
            let mut controls = Vec::new();
            for (layer, &index) in layer_indices(&item.effects).iter().enumerate() {
                let effect = &item.effects[index];
                let name = layer_display_name(effect, layer);
                let uid = filmcraft_project::gtemplate::layer_uid(effect);
                let mut add = |param, name, on| {
                    let group = link
                        .and_then(|link| link.controls.iter().find(|control| control.layer == uid && control.param == param))
                        .and_then(|control| control.group.clone())
                        .unwrap_or_default();
                    controls.push(ExportControl { layer, param, name, group, on });
                };
                if effect.effect == graphic::TEXT_LAYER {
                    add("text", name.clone(), true);
                    add("font", tlf!("{n} Font", n = name), false);
                    add("size", tlf!("{n} Size", n = name), false);
                }
                add("fill_color", tlf!("{n} Color", n = name), false);
                add("position", tlf!("{n} Position", n = name), false);
                add("enabled", tlf!("Show {n}", n = name), false);
            }
            let form = build_export(ctx, item.name.clone(), controls.clone());
            Some(command_forms::open(app, ctx, form, Box::new(ExportForm { clip: clip.0, controls })))
        }
        "file.replaceFonts" if empty => {
            let used = filmcraft_engine::graphic_templates::fonts_used(&app.session);
            let form = build_replace(ctx, used);
            Some(command_forms::open(app, ctx, form, Box::new(ReplaceForm)))
        }
        _ => None,
    }
}
