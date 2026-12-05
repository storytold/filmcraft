//! The saved text style picker shared by a title's text layer (Properties panel, `graphics.style.*`)
//! and a caption track (Text panel Captions tab, `text.style.*`): a dropdown that lists the
//! project's text styles, shows the linked one (with "Modified" in italics when the text has a
//! local edit) and holds the style actions: Create Style from Selection…, Reset to Style, Redefine
//! Style from This and Manage Styles…. The Manage Styles window renames, duplicates, deletes,
//! imports and exports styles. Every change is a `textStyle.*` command.
//!
//! Automation ids, with `<p>` the prefix: `<p>.picker`, `<p>.picker.option.<id>`, `<p>.picker.none`,
//! `<p>.save`, `<p>.reset`, `<p>.redefine`, `<p>.manage`; the name window `<p>.create.name`,
//! `<p>.create.ok`, `<p>.create.cancel`; the manage window `<p>.manage.<id>.name`,
//! `<p>.manage.<id>.rename`, `<p>.manage.<id>.duplicate`, `<p>.manage.<id>.delete`,
//! `<p>.manage.import`, `<p>.manage.export`, `<p>.manage.close`.

use egui::RichText;
use filmcraft_project::TextStyleId;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::native_dialogs::FileDialog;

/// An automation registration: id, response, label.
pub type Auto = (String, egui::Response, String);

/// What the picker is for: the target params (`{"clip": id}` or `{"captionTrack": id}`), the
/// linked style and whether the text differs from it.
pub struct Picker<'a> {
    pub prefix: &'a str,
    pub target: Value,
    pub linked: Option<TextStyleId>,
    pub modified: bool,
}

/// Draw the picker in `ui`. Commands go to `actions`, automation registrations to `autos`.
pub fn picker(app: &FilmcraftApp, ui: &mut egui::Ui, p: &Picker<'_>, actions: &mut Vec<(String, Value)>, autos: &mut Vec<Auto>) {
    let t = app.tokens;
    let styles: Vec<(TextStyleId, String)> = app.session.project.text_styles.iter().map(|s| (s.id, s.name.clone())).collect();
    let linked_name = p.linked.and_then(|id| styles.iter().find(|(s, _)| *s == id)).map(|(_, n)| n.clone());
    let mut shown = linked_name.clone().unwrap_or_else(|| tl!("No Style").to_string());
    if p.modified {
        shown = format!("{shown} ({})", tl!("Modified"));
    }
    let shown_text = RichText::new(shown.clone()).italics().color(t.text);
    let shown_text = if p.modified { shown_text } else { RichText::new(shown.clone()).color(t.text) };
    let prefix = p.prefix;
    let r = crate::legacy_dropdown::Dropdown::from_id_salt(("text-style-picker", prefix, p.target.to_string()))
        .selected_text(shown_text)
        .width(170.0)
        .height(400.0)
        .show_ui(ui, |ui| {
            let none = ui.selectable_label(p.linked.is_none(), tl!("No Style"));
            if none.clicked() && p.linked.is_some() {
                actions.push(("textStyle.unlink".into(), p.target.clone()));
            }
            autos.push((format!("{prefix}.picker.none"), none, tl!("No Style").into()));
            for (id, name) in &styles {
                let r = ui.selectable_label(p.linked == Some(*id), name);
                if r.clicked() {
                    let mut params = p.target.clone();
                    params["id"] = json!(id.0);
                    actions.push(("textStyle.apply".into(), params));
                }
                autos.push((format!("{prefix}.picker.option.{}", id.0), r, name.clone()));
            }
            ui.separator();
            let save = ui.button(tl!("Create Style from Selection…"));
            if save.clicked() {
                ui.ctx().data_mut(|d| {
                    d.insert_temp(create_id(prefix), Some((p.target.to_string(), app.session.document_epoch)));
                    d.insert_temp(name_id(prefix), String::new());
                });
            }
            autos.push((format!("{prefix}.save"), save, tl!("Create Style from Selection…").into()));
            let reset = ui.add_enabled(p.modified, egui::Button::new(tl!("Reset to Style")));
            if reset.clicked() {
                actions.push(("textStyle.reset".into(), p.target.clone()));
            }
            autos.push((format!("{prefix}.reset"), reset, tl!("Reset to Style").into()));
            let redefine = ui.add_enabled(p.modified, egui::Button::new(tl!("Redefine Style from This")));
            if redefine.clicked()
                && let Some(id) = p.linked
            {
                actions.push(("textStyle.redefine".into(), json!({"id": id.0, "from": p.target})));
            }
            autos.push((format!("{prefix}.redefine"), redefine, tl!("Redefine Style from This").into()));
            let manage = ui.button(tl!("Manage Styles…"));
            if manage.clicked() {
                ui.ctx().data_mut(|d| d.insert_temp(manage_id(prefix), true));
            }
            autos.push((format!("{prefix}.manage"), manage, tl!("Manage Styles…").into()));
        });
    let label = match &linked_name {
        Some(_) => format!("{}: {shown}", tl!("Text Style")),
        None => tl!("Text Style").to_string(),
    };
    autos.push((format!("{prefix}.picker"), r.response, label));
}

fn create_id(prefix: &str) -> egui::Id {
    egui::Id::unique(("text-style-create-open", prefix.to_string()))
}
fn name_id(prefix: &str) -> egui::Id {
    egui::Id::unique(("text-style-create-name", prefix.to_string()))
}
fn manage_id(prefix: &str) -> egui::Id {
    egui::Id::unique(("text-style-manage-open", prefix.to_string()))
}
fn rename_id(prefix: &str, id: TextStyleId) -> egui::Id {
    egui::Id::unique(("text-style-rename", prefix.to_string(), id.0))
}

/// The picker's windows (style name, Manage Styles) for `prefix`; call once a frame after
/// [`picker`] with the target it shows now (`None` when it shows none). The style name window
/// closes when the target changes, so a style is never made from a text no longer shown.
/// Commands go to `actions`, automation registrations straight to `app.auto`.
pub fn windows(app: &mut FilmcraftApp, ctx: &egui::Context, prefix: &str, current: Option<&Value>, actions: &mut Vec<(String, Value)>) {
    create_window(app, ctx, prefix, current, actions);
    manage_window(app, ctx, prefix, actions);
}

fn create_window(app: &mut FilmcraftApp, ctx: &egui::Context, prefix: &str, current: Option<&Value>, actions: &mut Vec<(String, Value)>) {
    let Some((target, epoch)) = ctx.data(|d| d.get_temp::<Option<(String, u64)>>(create_id(prefix))).flatten() else { return };
    let Ok(target) = serde_json::from_str::<Value>(&target) else { return };
    if epoch != app.session.document_epoch || current != Some(&target) {
        ctx.data_mut(|d| d.insert_temp(create_id(prefix), None::<(String, u64)>));
        return;
    }
    let mut open = true;
    let mut close = false;
    let mut name = ctx.data(|d| d.get_temp::<String>(name_id(prefix))).unwrap_or_default();
    egui::Window::new(tl!("New Text Style"))
        .id(egui::Id::unique(("text-style-create-window", prefix.to_string())))
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .show(ctx, |ui| {
            let edit = ui.add(egui::TextEdit::singleline(&mut name).hint_text(tl!("Style name")).desired_width(240.0));
            app.auto.add_response(&format!("{prefix}.create.name"), &edit, tl!("Style name"));
            ui.horizontal(|ui| {
                let ok = ui.add_enabled(!name.trim().is_empty(), egui::Button::new(tl!("Create")));
                app.auto.add_response(&format!("{prefix}.create.ok"), &ok, tl!("Create"));
                if ok.clicked() {
                    actions.push(("textStyle.create".into(), json!({"name": name.trim(), "from": target})));
                    close = true;
                }
                let cancel = ui.button(tl!("Cancel"));
                app.auto.add_response(&format!("{prefix}.create.cancel"), &cancel, tl!("Cancel"));
                close |= cancel.clicked();
            });
        });
    let open = open && !close;
    ctx.data_mut(|d| {
        d.insert_temp(create_id(prefix), open.then(|| (target.to_string(), epoch)));
        d.insert_temp(name_id(prefix), if open { name } else { String::new() });
    });
}

fn manage_window(app: &mut FilmcraftApp, ctx: &egui::Context, prefix: &str, actions: &mut Vec<(String, Value)>) {
    let mut open = ctx.data(|d| d.get_temp::<bool>(manage_id(prefix))).unwrap_or(false);
    if !open {
        return;
    }
    let mut close = false;
    let styles: Vec<(TextStyleId, String)> = app.session.project.text_styles.iter().map(|s| (s.id, s.name.clone())).collect();
    let mut import = false;
    let mut export = false;
    egui::Window::new(tl!("Manage Styles")).id(egui::Id::unique(("text-style-manage-window", prefix.to_string()))).collapsible(false).open(&mut open).show(
        ctx,
        |ui| {
            if styles.is_empty() {
                ui.label(RichText::new(tl!("No text styles yet.")).color(app.tokens.text_dim));
            }
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for (id, current) in &styles {
                    ui.horizontal(|ui| {
                        let key = rename_id(prefix, *id);
                        let mut name = ui.data(|d| d.get_temp::<String>(key)).unwrap_or_else(|| current.clone());
                        let edit = ui.add(egui::TextEdit::singleline(&mut name).desired_width(180.0));
                        app.auto.add_response(&format!("{prefix}.manage.{}.name", id.0), &edit, &format!("{} {current}", tl!("Style name")));
                        let rename = ui.add_enabled(!name.trim().is_empty() && name.trim() != current, egui::Button::new(tl!("Rename")));
                        app.auto.add_response(&format!("{prefix}.manage.{}.rename", id.0), &rename, &format!("{} {current}", tl!("Rename")));
                        if rename.clicked() {
                            actions.push(("textStyle.rename".into(), json!({"id": id.0, "name": name.trim()})));
                        }
                        let dup = ui.button(tl!("Duplicate"));
                        app.auto.add_response(&format!("{prefix}.manage.{}.duplicate", id.0), &dup, &format!("{} {current}", tl!("Duplicate")));
                        if dup.clicked() {
                            actions.push(("textStyle.duplicate".into(), json!({"id": id.0})));
                        }
                        let del = ui.button(tl!("Delete"));
                        app.auto.add_response(&format!("{prefix}.manage.{}.delete", id.0), &del, &format!("{} {current}", tl!("Delete")));
                        if del.clicked() {
                            actions.push(("textStyle.delete".into(), json!({"id": id.0})));
                        }
                        // the edited name is kept only while it differs from the style's
                        ui.data_mut(|d| {
                            if name == *current || rename.clicked() {
                                d.remove::<String>(key);
                            } else {
                                d.insert_temp(key, name);
                            }
                        });
                    });
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                let imp = ui.button(tl!("Import…"));
                app.auto.add_response(&format!("{prefix}.manage.import"), &imp, tl!("Import…"));
                import = imp.clicked();
                let exp = ui.add_enabled(!styles.is_empty(), egui::Button::new(tl!("Export…")));
                app.auto.add_response(&format!("{prefix}.manage.export"), &exp, tl!("Export…"));
                export = exp.clicked();
                let done = ui.button(tl!("Close"));
                app.auto.add_response(&format!("{prefix}.manage.close"), &done, tl!("Close"));
                close = done.clicked();
            });
        },
    );
    if import {
        app.pick_ui(FileDialog::open_file(tl!("Text Styles"), &["json"]), |app, paths| {
            if let Some(path) = paths.first()
                && let Err(e) = app.session.execute("textStyle.import", json!({"path": path}))
            {
                app.ui.status = e.to_string();
            }
        });
    }
    if export {
        app.pick_ui(FileDialog::save_as(tl!("Text Styles"), &["json"], "Text Styles.json"), |app, paths| {
            if let Some(path) = paths.first()
                && let Err(e) = app.session.execute("textStyle.export", json!({"path": path}))
            {
                app.ui.status = e.to_string();
            }
        });
    }
    ctx.data_mut(|d| d.insert_temp(manage_id(prefix), open && !close));
}

/// Register the picker's controls.
pub fn register(app: &mut FilmcraftApp, autos: Vec<Auto>) {
    for (id, r, label) in autos {
        app.auto.add_response(&id, &r, &label);
    }
}
