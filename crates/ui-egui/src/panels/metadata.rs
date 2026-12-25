//! Metadata panel: the clip and file properties of the selected item (Project panel selection, or
//! the clip selected in the Timeline, retained while an inspector has focus). Name, Label and the log fields
//! (Description, Scene, Shot, Log Note, Comment, Tape Name, Client, Camera Angle) are editable;
//! each committed edit is one `metadata.set` (undoable, saved in the project).
//!
//! Automation ids: `metadata.empty` (nothing selected), `metadata.header`, `metadata.field.<Name>` (spaces removed: `metadata.field.LogNote`),
//! `metadata.label`, `metadata.section.<Clip|File>`.

use craft::behavior::{EditEvent, EditPolicy};
use craft::ui::contract::{Bind, Entry, LabelScheme, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Elide;
use craft::ui::form::{Field, FieldGroup};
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
use crate::i18n::{I18N, code_lang, lang};

/// Remember the selection source even when both item inspectors are hidden.
pub(crate) fn follow_selection(app: &mut FilmcraftApp, _ctx: &egui::Context) {
    // The focused Project or Timeline names the source on every pass, as production does; any other focused
    // panel keeps the last source.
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
    if filmcraft_project::find::metadata_key(name).is_some() { format!("metadata.field.{name}") } else { format!("metadata.field.{}", name.replace(' ', "")) }
}

/// The panel and Find share the displayed spelling of generated fields.
fn display_value(language: craft::i18n::Lang, column: &str, original: &str) -> Option<String> {
    match column {
        "Media Type" => Some(I18N.t(language, original).to_owned()),
        "Frame Rate" | "Audio Info" => Some(I18N.message(language, original)),
        _ => None,
    }
}

/// The original English value is always indexed. Keep Mongolian searches and
/// saved bins working when the editor switches back to English.
pub(crate) fn search_alias(column: &str, original: &str) -> Option<String> {
    let language = lang();
    let alternate = if language == craft::i18n::Lang::EN { code_lang("mn")? } else { language };
    display_value(alternate, column, original)
}

/// Shows the selected item's metadata and commits edits as commands.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: egui::Rect) {
    // Production's metadata form stood inside the panel padding, off the panel's edges.
    let mut child = super::padded_body(ui, rect);
    let ui = &mut child;
    let item = target(app);
    let mut inspector =
        Inspector::new(tl!("Metadata")).empty(tl!("Select a clip to view its metadata.")).header_key("metadata.header").empty_key("metadata.empty");
    if let Some(item) = item {
        let name = app.session.project.item(item).map(|i| i.name.clone()).unwrap_or_default();
        inspector = inspector.target(item.0).header(tlf!("Clip: {name}", name));
    }
    let fields = item.map(|item| metadata_fields(&app.session.project, item, |name| crate::i18n::t(name).to_owned())).unwrap_or_default();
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
            let heading = crate::i18n::t(section);
            // Production's metadata reads as a form: one column of labels ending in colons, the values beside it.
            Section::fixed(heading).automation_key(format!("metadata.section.{section}")).show(ui, |ui, _| {
                FieldGroup::new(heading).labels(LabelScheme::Form).show(ui, |ui, _| {
                    for f in &fields[start..end] {
                        // A field is known by its id (#2535): a custom metadata field keeps the exact name it
                        // was given, untranslated, and its edits and automation key follow the id.
                        let label = if filmcraft_project::find::metadata_key(&f.id).is_some() { f.name.clone() } else { crate::i18n::t(&f.name).to_owned() };
                        // Only generated, read-only fields have localized values. Preserve user metadata verbatim.
                        let shown = display_value(lang(), &f.id, &f.value).unwrap_or_else(|| f.value.clone());
                        let mut row = Field::new(label.clone());
                        if !f.editable || f.id == "Label" {
                            row = row.automation_key(field_id(&f.id)).value(shown.clone());
                        }
                        row.show(ui, |ui, _| {
                            if f.id == "Label" {
                                let current = Label::from_name(&f.value).unwrap_or(Label::Violet);
                                let entries: Vec<_> = Label::ALL
                                    .into_iter()
                                    .map(|l| Entry::new(l, labels::name(prefs, l, None)).swatch(labels::rgba(prefs, l, None)).key(l.name()))
                                    .collect();
                                let out = Select::new(label.clone(), Bind::given(current), &entries).automation_key("metadata.label").show(ui);
                                if let Some(&picked) = out.value()
                                    && picked != current
                                {
                                    commit = Some((f.id.clone(), picked.name().to_owned()));
                                }
                            } else if f.editable {
                                let bind = Bind::given(f.value.clone()).policy(EditPolicy::OnCommit);
                                let name = if f.section == "Metadata" { tlf!("{field} (metadata)", field = f.name) } else { label.clone() };
                                let out = TextField::new(name, bind).submits().automation_key(field_id(&f.id)).show(ui);
                                for event in out.events.iter() {
                                    if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event
                                        && *after != f.value
                                    {
                                        commit = Some((f.id.clone(), after.clone()));
                                    }
                                }
                            } else {
                                SelectableText::new(label.clone(), &shown).elide(Elide::End).field_inset().show(ui);
                            }
                        });
                    }
                });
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
