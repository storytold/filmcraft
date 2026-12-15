//! Styled composition picker; filesystem access uses the host's browser services.
use crate::FilmcraftApp;
use craft::behavior::{ColumnWidth, IconId};
use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::contract::{Bind, LeastHeight, LeastWidth, Outcome as _, Props as _, Scroll, Show as _, ShowContainer as _, Sizing};
use craft::ui::dialog::Dialog as CraftDialog;
use craft::ui::display::{Spinner, Text};
use craft::ui::layout_components::{Grid, Row, Stack};
use craft::ui::sections::{DialogFooterLook, DialogRole, FooterButton, Section};
use craft::ui::text::TextField;
use egui::{Context, Id};
use filmcraft_engine::media_browser::{self as mb, DirEntry};
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct Dialog {
    executable: String,
    path: String,
    objects: Vec<Value>,
    object: String,
    message: String,
    bake_path: String,
    initialized: bool,
    folder: String,
    folder_edit: String,
    entries: Vec<DirEntry>,
    places: Vec<(String, String)>,
    browser_error: String,
}

fn id() -> Id {
    Id::unique("linkedProjects.dialog")
}

pub fn open(ctx: &Context) {
    ctx.data_mut(|d| {
        d.insert_temp(id(), Dialog::default());
    });
}

/// Explain session-only renderer authorization before the user attempts a final export.
/// This is a cheap readiness hint; the worker still checks revisions and cache validity.
pub(super) fn export_notice(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let adapters = &app.session.project_links.adapters;
    // The first linked composition `seq` uses whose renderer this session has not enabled.
    let missing = |project: &filmcraft_project::Project, seq| {
        if !project.project_links.values().any(|link| !link.baked && !adapters.contains_key(&link.provider)) {
            return None;
        }
        let used = filmcraft_engine::project_tools::closure(project, &[seq]);
        project
            .project_links
            .iter()
            .find(|(id, link)| used.contains(id) && !link.baked && project.item(**id).is_some() && !adapters.contains_key(&link.provider))
            .map(|(_, link)| link.object_name.clone())
    };
    // Immediate export uses the active sequence; each ready queue item exports its own snapshot.
    let active = app.session.state.active_sequence.and_then(|seq| missing(&app.session.project, seq));
    let name = active.or_else(|| {
        app.session
            .export_queue
            .items
            .iter()
            .filter(|i| i.status == filmcraft_engine::export_tools::QueueStatus::Ready)
            .find_map(|i| missing(&i.project, i.sequence))
    });
    let Some(name) = name else { return };
    let message = tlf!("Export blocked: enable the renderer for linked composition {name} in this session, or bake it to ordinary media.", name);
    craft::ui::sections::Section::new(tl!("Linked projects")).show(ui, |ui, _| {
        Text::new(message.clone()).tone(craft::theme::variant::Tone::Bad).automation_key("export.linkedProject.warning").show(ui);
        if Button::new(tl!("Configure linked projects…")).automation_key("export.linkedProject.configure").show(ui).clicked()
            && let Err(error) = crate::menus::invoke(app, ui.ctx(), "linkedProject.manage", json!({}))
        {
            app.ui.status = error;
        }
    });
    ui.add_space(8.0);
}

fn button(app: &mut FilmcraftApp, ui: &mut egui::Ui, id: &str, label: &str) -> bool {
    let _ = app;
    Button::new(crate::i18n::t(label).to_owned()).automation_key(id.to_owned()).show(ui).clicked()
}

fn selection(ui: &mut egui::Ui, key: String, label: String, selected: bool, folder: bool) -> bool {
    let mut button = ToggleButton::new(label, Bind::given(selected)).automation_key(key).sizing(Sizing::FillWidth);
    if folder {
        button = button.icon(IconId::new("folder"));
    }
    button.show(ui).clicks > 0
}

fn field(ui: &mut egui::Ui, key: &str, label: &str, value: &mut String) -> egui::Response {
    let previous = value.clone();
    let out = TextField::new(crate::i18n::t(label).to_owned(), Bind::bound(value)).sizing(Sizing::FillWidth).automation_key(key.to_owned()).show(ui);
    let mut response = out.response().clone();
    if *value != previous {
        response.mark_changed();
    }
    response
}

fn navigate(app: &FilmcraftApp, state: &mut Dialog, folder: String) {
    state.browser_error.clear();
    match app.session.services.list_entries(&folder) {
        Some(Ok(entries)) => {
            if !state.folder.is_empty() && state.folder != folder {
                state.path.clear();
                state.objects.clear();
                state.object.clear();
            }
            state.entries = entries.into_iter().filter(|e| e.is_dir || e.name.to_ascii_lowercase().ends_with(".ecproj")).collect();
            state.entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
            if state.entries.len() > 2048 {
                state.entries.truncate(2048);
                state.browser_error = "Showing the first 2,048 entries. Enter a project path below to select another file.".into();
            }
            state.folder = folder.clone();
            state.folder_edit = folder;
        }
        Some(Err(e)) => state.browser_error = e.to_string(),
        None => state.browser_error = "Folder browsing is unavailable on this host. Enter the project path below.".into(),
    }
}

fn inspect(app: &mut FilmcraftApp, state: &mut Dialog) {
    // Never leave a composition from the previous file selected after an error.
    state.objects.clear();
    state.object.clear();
    match app.session.execute("linkedProject.inspect", json!({"path":state.path})) {
        Ok(v) => {
            state.objects = v["objects"].as_array().cloned().unwrap_or_default();
            state.object = state.objects.first().and_then(|o| o["id"].as_str()).unwrap_or("").into();
            state.message = if state.objects.is_empty() { "This project contains no compositions.".into() } else { String::new() };
        }
        Err(e) => state.message = e.to_string(),
    }
}

fn initialize(app: &mut FilmcraftApp, state: &mut Dialog) {
    state.initialized = true;
    if let Some(home) = app.session.services.home_dir() {
        state.places.push(("Home".into(), home));
    }
    for path in &app.session.prefs.media_browser.favorites {
        state.places.push((mb::base_name(path), path.clone()));
    }
    for volume in app.session.services.volumes() {
        state.places.push((volume.name, volume.path));
    }
    for path in &app.session.prefs.media_browser.recent {
        state.places.push((mb::base_name(path), path.clone()));
    }
    let mut folder = app.session.prefs.media_browser.last_dir.clone();
    if let Some(link) = app.session.project.project_links.values().find(|l| l.provider == "effectcraft") {
        state.path = link.project_path.clone();
        folder = mb::parent(&state.path).unwrap_or_default();
    }
    if folder.is_empty() {
        folder = app.session.services.home_dir().unwrap_or_default();
    }
    if !folder.is_empty() {
        navigate(app, state, folder);
    }
    if !state.path.is_empty() && app.session.project_links.adapters.contains_key("effectcraft") {
        inspect(app, state);
    }
}

fn browser(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut Dialog, height: f32) {
    Row::new().fill_width().automation_key("linkedProjects.navigation").show(ui, |ui, _| {
        if button(app, ui, "linkedProjects.up", "Up")
            && let Some(parent) = mb::parent(&state.folder)
        {
            navigate(app, state, parent);
        }
        let r = field(ui, "linkedProjects.folderPath", "Folder path", &mut state.folder_edit);
        let go = button(app, ui, "linkedProjects.go", "Go");
        if go || r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            navigate(app, state, state.folder_edit.clone());
        }
        if button(app, ui, "linkedProjects.reload", "Refresh") {
            navigate(app, state, state.folder.clone());
        }
    });
    // Grid consumes resolved widths; Controls must be converted using this window's theme.
    let sidebar_width = 7.0 * craft::ui::runtime::env::Env::of_root(ui.ctx()).tokens.size.control.md;
    let columns = vec![ColumnWidth::Fixed(sidebar_width), ColumnWidth::fill(1.06).giving_way(), ColumnWidth::fill(0.94).giving_way()];
    Grid::of_columns(columns).cells(craft::ui::layout::CellAlign::Top).fill_width().room_height(height).automation_key("linkedProjects.browser").show(
        ui,
        |ui, _| {
            Stack::new()
                .fill_width()
                .room_height(height)
                .scroll(Scroll::vertical())
                .automation_key("linkedProjects.places")
                .header(|ui, _| {
                    Text::new(tl!("Folders")).show(ui);
                })
                .show(ui, |ui, _| {
                    for (index, (name, path)) in state.places.clone().into_iter().enumerate() {
                        if selection(ui, format!("linkedProjects.place.{index}"), name, state.folder == path, false) {
                            navigate(app, state, path);
                        }
                    }
                    let mut ancestors = Vec::new();
                    let mut path = Some(state.folder.clone());
                    for _ in 0..24 {
                        let Some(current) = path else { break };
                        if current.is_empty() {
                            break;
                        }
                        path = mb::parent(&current);
                        ancestors.push(current);
                    }
                    for (depth, path) in ancestors.into_iter().rev().enumerate() {
                        Stack::new().fill_width().indent(depth.min(8) as u8).automation_key(format!("linkedProjects.ancestorRow.{depth}")).show(ui, |ui, _| {
                            if selection(ui, format!("linkedProjects.ancestor.{depth}"), mb::base_name(&path), state.folder == path, false) {
                                navigate(app, state, path.clone());
                            }
                        });
                    }
                });
            Stack::new()
                .fill_width()
                .room_height(height)
                .scroll(Scroll::vertical())
                .automation_key("linkedProjects.files")
                .header(|ui, _| {
                    Text::new(tl!("EffectCraft projects")).show(ui);
                })
                .show(ui, |ui, _| {
                    for (index, entry) in state.entries.clone().into_iter().enumerate() {
                        let path = mb::join(&state.folder, &entry.name);
                        if selection(ui, format!("linkedProjects.file.{index}"), entry.name, state.path == path, entry.is_dir) {
                            if entry.is_dir {
                                navigate(app, state, path);
                            } else {
                                state.path = path;
                                inspect(app, state);
                            }
                        }
                    }
                    if state.entries.is_empty() {
                        Text::new(tl!("No EffectCraft projects in this folder.")).show(ui);
                    }
                });
            Stack::new()
                .fill_width()
                .room_height(height)
                .scroll(Scroll::vertical())
                .automation_key("linkedProjects.objects")
                .header(|ui, _| {
                    Text::new(tl!("Compositions")).show(ui);
                })
                .show(ui, |ui, _| {
                    for object in &state.objects {
                        let key = object["id"].as_str().unwrap_or("");
                        let name = object["name"].as_str().unwrap_or("Composition");
                        if selection(ui, format!("linkedProjects.object.{key}"), name.to_owned(), state.object == key, false) {
                            state.object = key.into();
                        }
                    }
                    if state.objects.is_empty() {
                        Text::new(tl!("Select a project to list its compositions.")).show(ui);
                    }
                });
        },
    );
    if !state.browser_error.is_empty() {
        Text::new(state.browser_error.clone()).tone(craft::theme::variant::Tone::Bad).show(ui);
    }
    Row::new().fill_width().automation_key("linkedProjects.projectPathRow").show(ui, |ui, _| {
        let r = field(ui, "linkedProjects.path", "Project path", &mut state.path);
        if r.changed() {
            state.objects.clear();
            state.object.clear();
        }
        if button(app, ui, "linkedProjects.inspect", "List compositions") {
            inspect(app, state);
        }
    });
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    let Some(mut state) = ctx.data_mut(|d| d.get_temp::<Dialog>(id())) else { return };
    if !state.initialized {
        initialize(app, &mut state);
    }
    let enabled = app.session.project_links.adapters.contains_key("effectcraft");
    let available = ctx.content_rect().size();
    let height = (available.y - 380.0).clamp(120.0, 290.0);
    let buttons = [
        FooterButton::new(tl!("Cancel"), DialogRole::Cancel).key("close"),
        FooterButton::new(tl!("Import"), DialogRole::Accept).key("import").enabled(enabled && !state.object.is_empty()).accented(true).stays_open(true),
    ];
    let status = app.session.execute("linkedProject.status", json!({})).unwrap_or(Value::Null);
    let shown = craft::ui::runtime::env::with_env(
        ui,
        |env| {
            env.values.set(DialogFooterLook::End);
        },
        |ui| {
            CraftDialog::new(tl!("Import EffectCraft Composition"))
                .id_salt("linkedProjects.dialog")
                .automation_key("linkedProjects")
                .resizable(false)
                .buttons(buttons)
                .show(ui, |ui, _| {
                    Stack::new().width(LeastWidth::WideDialog).show(ui, |ui, _| {
                        Text::new(tl!("Choose a project and composition. Saved changes update the linked clip automatically.")).show(ui);
                        Section::new(if enabled { tl!("Renderer ready · Settings") } else { tl!("Enable EffectCraft renderer") })
                            .initially_open(!enabled)
                            .automation_key("linkedProjects.rendererSection")
                            .show(ui, |ui, _| {
                                Text::new(tl!("Select your installed effectcraft-cli executable for this session:")).show(ui);
                                Row::new().fill_width().show(ui, |ui, _| {
                                    field(ui, "linkedProjects.renderer", "Renderer executable", &mut state.executable);
                                    if button(app, ui, "linkedProjects.enable", "Enable renderer") {
                                        state.message = match app.session.execute("linkedProject.configure", json!({"executable":state.executable})) {
                                            Ok(_) => crate::i18n::t("Renderer enabled for this session").into(),
                                            Err(e) => e.to_string(),
                                        };
                                    }
                                });
                            });
                        browser(app, ui, &mut state, height);
                        progress_row(ui, &status);
                        Section::new(tl!("Manage linked items"))
                            .initially_open(false)
                            .automation_key("linkedProjects.management")
                            .show(ui, |ui, _| management(app, ui, &mut state, &status));
                        if !state.message.is_empty() {
                            Text::new(state.message.clone()).show(ui);
                        }
                    });
                })
        },
    );
    let mut open = shown.output.closed.is_none();
    if shown.output.picked == Some(1) {
        let bin = app.import_bin().0;
        match app.session.execute("linkedProject.import", json!({"path":state.path,"object":state.object,"bin":bin})) {
            Ok(_) => {
                app.ui.status = crate::i18n::t("Linked composition imported; rendering in background").into();
                open = false;
            }
            Err(e) => state.message = e.to_string(),
        }
    }
    if status["running"].as_bool() == Some(true) {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    if open {
        ctx.data_mut(|d| d.insert_temp(id(), state));
    } else {
        ctx.data_mut(|d| d.remove::<Dialog>(id()));
    }
}

fn management(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut Dialog, status: &Value) {
    Text::new(tl!("New .mov destination for Bake (existing files are never overwritten):")).show(ui);
    field(ui, "linkedProjects.bakePath", "Bake destination", &mut state.bake_path);
    Stack::new().fill_width().room_height(120.0).scroll(Scroll::vertical()).automation_key("linkedProjects.items").show(ui, |ui, _| {
        for row in status["items"].as_array().into_iter().flatten() {
            let item = row["item"].as_u64().unwrap_or(0);
            Stack::new().fill_width().automation_key(format!("linkedProjects.item.{item}")).show(ui, |ui, _| {
                Text::new(row["link"]["object_name"].as_str().unwrap_or("Linked item").to_owned()).show(ui);
                Text::new(row["status"]["message"].as_str().unwrap_or("Waiting for renderer").to_owned()).show(ui);
                Row::new().wrap(true).show(ui, |ui, _| {
                    for (suffix, label, command, params) in [
                        ("bake", "Bake", "linkedProject.bake", json!({"item":item,"path":state.bake_path})),
                        ("restore", "Restore link", "linkedProject.bake", json!({"item":item,"restore":true})),
                        ("relink", "Relink to selection", "linkedProject.relink", json!({"item":item,"path":state.path,"object":state.object})),
                    ] {
                        if button(app, ui, &format!("linkedProjects.{item}.{suffix}"), label)
                            && let Err(e) = app.session.execute(command, params)
                        {
                            state.message = e.to_string();
                        }
                    }
                });
            });
        }
    });
    Row::new().wrap(true).show(ui, |ui, _| {
        for (suffix, label, command) in [("refresh", "Refresh", "linkedProject.refresh"), ("cancel", "Cancel render", "linkedProject.cancel")] {
            if button(app, ui, &format!("linkedProjects.{suffix}"), label)
                && let Err(e) = app.session.execute(command, json!({}))
            {
                state.message = e.to_string();
            }
        }
    });
}

// Background scans are brief and recurring. Keep their row and widget identities
// present while idle so the linked-item area never jumps when a scan starts/ends.
fn rendering_message(status: &Value) -> Option<&str> {
    status["progress"].as_str().filter(|message| status["running"].as_bool() == Some(true) && !message.trim().is_empty())
}

fn progress_row(ui: &mut egui::Ui, status: &Value) -> egui::Response {
    let message = rendering_message(status);
    Row::new()
        .fill_width()
        .least_height(LeastHeight::Points(20.0))
        .automation_key("linkedProjects.progress")
        .show(ui, |ui, _| {
            Stack::new().width(LeastWidth::Points(20)).automation_key("linkedProjects.spinnerSlot").show(ui, |ui, _| {
                if message.is_some() {
                    Spinner::new().automation_key("linkedProjects.rendering").show(ui);
                }
            });
            Text::new(crate::i18n::t(message.unwrap_or("Watching for saved changes")).to_owned())
                .elide(craft::ui::display::Elide::End)
                .sizing(Sizing::FillWidth)
                .automation_key("linkedProjects.watchStatus")
                .show(ui);
        })
        .output
}

/// EffectCraft's app-icon background, assets/app-icon/effectcraft-small.svg.
pub const EFFECTCRAFT_PINK: egui::Color32 = egui::Color32::from_rgb(0xe0, 0x36, 0x8f);

/// The existing composition drawing in the shared SVG registry, beside the suite's icon packs.
pub fn composition_icon() -> craft::behavior::IconId {
    use craft::ui::primitives::{AppIcons, register_app_icons};
    static ICONS: AppIcons = AppIcons::new(
        "FilmCraft linked compositions",
        Some(1.4),
        &[("filmcraft.effectcraftComposition", include_bytes!("../../../../assets/icons/effectcraft-composition.svg"))],
    );
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(|| register_app_icons(&ICONS));
    craft::behavior::IconId::new("filmcraft.effectcraftComposition")
}

pub fn linked_color(app: &FilmcraftApp, item: filmcraft_project::ItemId) -> Option<egui::Color32> {
    app.session.project.project_links.get(&item).filter(|link| link.provider == "effectcraft" && !link.baked).map(|_| EFFECTCRAFT_PINK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_text_does_not_blink_during_routine_checks() {
        let ctx = Context::default();
        crate::framework::install_headless(&ctx);
        let mut frames = Vec::new();
        for status in [
            json!({"running":false,"progress":null}),
            json!({"running":true,"progress":""}),
            json!({"running":true,"progress":"   "}),
            json!({"running":false,"progress":null}),
        ] {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.set_width(580.0);
                let _ = progress_row(ui, &status);
            });
            output.textures_delta.clear();
            let text = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some((text.galley.text().to_owned(), text.pos)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(text.len(), 1);
            assert_eq!(text[0].0, "Watching for saved changes");
            frames.push(text);
        }
        assert!(frames.windows(2).all(|pair| pair[0] == pair[1]), "text and position must remain unchanged while checking");
        assert_eq!(rendering_message(&json!({"running":true,"progress":"Rendering title"})), Some("Rendering title"));
    }

    #[test]
    fn background_checks_keep_the_linked_item_box_in_place() {
        let ctx = Context::default();
        crate::framework::install_headless(&ctx);
        let mut positions = Vec::new();
        for status in [
            json!({"running":false,"progress":null}),
            json!({"running":true,"progress":"Checking / rendering a long composition name from an external project"}),
            json!({"running":false,"progress":null}),
        ] {
            let mut rect = egui::Rect::NOTHING;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.scope(|ui| {
                    ui.set_width(580.0);
                    let _ = progress_row(ui, &status);
                    rect = ui
                        .group(|ui| {
                            ui.label("One Year Later");
                            ui.button("Bake")
                        })
                        .response
                        .rect;
                });
            });
            output.textures_delta.clear();
            positions.push(rect);
        }
        assert_eq!(positions[0], positions[1], "a background check must not move or resize the linked-item box");
        assert_eq!(positions[0], positions[2]);
    }
}
