//! Metadata panel: the clip and file properties of the selected item (Project panel selection, or
//! the clip selected in the Timeline, retained while an inspector has focus). Name, Label and the log fields
//! (Description, Scene, Shot, Log Note, Comment, Tape Name, Client, Camera Angle) are editable;
//! each committed edit is one `metadata.set` (undoable, saved in the project).
//!
//! Automation ids: `metadata.empty` (nothing selected), `metadata.header`, `metadata.field.<Name>` (spaces removed: `metadata.field.LogNote`),
//! `metadata.label`, `metadata.section.<Clip|File>`.

use craft::behavior::{EditEvent, EditPolicy};
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Elide;
use craft::ui::form::Field;
use craft::ui::patterns::panels::Inspector;
use craft::ui::pickers::Select;
use craft::ui::sections::Section;
use craft::ui::text::{SelectableText, TextField};
use filmcraft_engine::panels::metadata_fields;
use filmcraft_project::{ItemId, Label};
use serde_json::json;

use super::{labels, panel_state::InspectorSource};
use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// Remember the selection source even when both item inspectors are hidden.
pub(crate) fn follow_selection(app: &mut FilmcraftApp, ctx: &egui::Context) {
    // A changed selection names its source even when the click did not move the panel focus.
    let now = (app.session.state.project_selection.clone(), app.session.state.selection.clone());
    let id = egui::Id::new("filmcraft-inspector-selection");
    let before = ctx.data(|d| d.get_temp::<(Vec<ItemId>, Vec<filmcraft_project::ClipId>)>(id));
    if let Some((project, timeline)) = before {
        if now.1 != timeline && !now.1.is_empty() {
            app.ui.panels.inspector_source = InspectorSource::Timeline;
        } else if now.0 != project && !now.0.is_empty() {
            app.ui.panels.inspector_source = InspectorSource::Project;
        }
    }
    ctx.data_mut(|d| d.insert_temp(id, now));
    // A focus move names the source too, but not while a press is still down: a press on a tab of the
    // group reports the group's previous panel as focused until the click lands on the tab. Only a move
    // names it, so a selection changed in a panel that did not take the focus keeps its source.
    if ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    let focus_id = egui::Id::new("filmcraft-inspector-focus");
    let last = ctx.data(|d| d.get_temp::<PanelKind>(focus_id));
    ctx.data_mut(|d| d.insert_temp(focus_id, app.ui.focused));
    if last == Some(app.ui.focused) {
        return;
    }
    match app.ui.focused {
        PanelKind::Project | PanelKind::Bin(_) => app.ui.panels.inspector_source = InspectorSource::Project,
        PanelKind::Timeline => app.ui.panels.inspector_source = InspectorSource::Timeline,
        _ => {}
    }
}

/// The item Metadata and Info show. Keep the preferred source while entering either inspector;
/// an empty selection falls back to the other panel, as Metadata did before source retention.
pub fn target(app: &FilmcraftApp) -> Option<ItemId> {
    let s = &app.session;
    let exists = |id: &ItemId| s.project.item(*id).is_some();
    let project = s.state.project_selection.first().copied().filter(exists);
    let timeline = s.state.selection.first().and_then(|clip| s.active_sequence()?.find_item(*clip).map(|(_, item)| item.item)).filter(exists);
    match app.ui.panels.inspector_source {
        InspectorSource::Project => project.or(timeline),
        InspectorSource::Timeline => timeline.or(project),
    }
}

pub fn field_id(name: &str) -> String {
    format!("metadata.field.{}", name.replace(' ', ""))
}

/// Shows the selected item's metadata and commits edits as commands.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let item = target(app);
    let mut inspector =
        Inspector::new(tl!("Metadata")).empty(tl!("Select a clip to view its metadata.")).header_key("metadata.header").empty_key("metadata.empty");
    if let Some(item) = item {
        let name = app.session.project.item(item).map(|i| i.name.clone()).unwrap_or_default();
        inspector = inspector.target(item.0).header(tlf!("Clip: {name}", name));
    }
    let fields = item.map(|item| metadata_fields(&app.session.project, item)).unwrap_or_default();
    let prefs = &app.session.prefs.labels;
    let mut commit = None;
    inspector.show(ui, |ui, _| {
        let mut start = 0;
        while start < fields.len() {
            let section = fields[start].section;
            let mut end = start + 1;
            while end < fields.len() && fields[end].section == section {
                end += 1;
            }
            Section::fixed(crate::i18n::t(section)).automation_key(format!("metadata.section.{section}")).show(ui, |ui, _| {
                for f in &fields[start..end] {
                    let label = crate::i18n::t(&f.name).to_owned();
                    let mut row = Field::new(label.clone());
                    if !f.editable || f.name == "Label" {
                        row = row.automation_key(field_id(&f.name)).value(f.value.clone());
                    }
                    row.show(ui, |ui, _| {
                        if f.name == "Label" {
                            let current = Label::from_name(&f.value).unwrap_or(Label::Violet);
                            let entries: Vec<_> = Label::ALL
                                .into_iter()
                                .map(|l| Entry::new(l, labels::name(prefs, l, None)).swatch(labels::rgba(prefs, l, None)).key(l.name()))
                                .collect();
                            let out = Select::new(label.clone(), Bind::given(current), &entries).automation_key("metadata.label").show(ui);
                            if let Some(&picked) = out.value()
                                && picked != current
                            {
                                commit = Some((f.name.clone(), picked.name().to_owned()));
                            }
                        } else if f.editable {
                            let bind = Bind::given(f.value.clone()).policy(EditPolicy::OnCommit);
                            let out = TextField::new(label.clone(), bind).submits().automation_key(field_id(&f.name)).show(ui);
                            for event in out.events.iter() {
                                if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event
                                    && *after != f.value
                                {
                                    commit = Some((f.name.clone(), after.clone()));
                                }
                            }
                        } else {
                            SelectableText::new(label.clone(), &f.value).elide(Elide::End).show(ui);
                        }
                    });
                }
            });
            start = end;
        }
    });
    if let (Some(item), Some((field, value))) = (item, commit)
        && let Err(e) = app.session.execute("metadata.set", json!({"item": item.0, "field": field, "value": value}))
    {
        app.ui.status = e.to_string();
    }
}
