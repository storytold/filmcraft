//! Essential Graphics ▸ Browse (the Graphics Templates library), the template / responsive-design
//! sections of the Edit tab, and the Export As Motion Graphics Template, Install Motion Graphics
//! Template and Replace Fonts in Projects dialogs (M10.7).
//!
//! The library lists the built-in templates (original FilmCraft designs) and the user's
//! `.fcgt` templates with thumbnails rendered by the engine, a search field and a category
//! filter. Click selects, double-click (or Apply) places the template at the playhead, dragging a
//! card onto the timeline places it there. Everything runs engine commands
//! (`graphics.template.*`, `graphics.setRoll`, `graphics.setResponsiveTime`, `graphics.pin`,
//! `file.replaceFonts`).
//!
//! Automation ids: `essentialGraphics.tab.browse|edit`, `gfxTemplates.search`,
//! `gfxTemplates.category`, `gfxTemplates.item.<template id>`, `gfxTemplates.apply`,
//! `gfxTemplates.install`, `gfxTemplates.remove`; Edit tab: `gfxTemplates.control.<control id>`,
//! `graphics.roll.mode`, `graphics.roll.<startOffScreen|endOffScreen|preroll|easeIn|easeOut|postroll>`,
//! `graphics.time.intro|outro`, `graphics.pin.to`, `graphics.pin.<left|top|right|bottom>`;
//! dialogs: `exportTemplate.name|category|control.<n>|ok|cancel`, `replaceFonts.from|to|ok|cancel`.
//! The UI state (`UiState::gfx_templates`) is serde, so agents can read and set it.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use craft::behavior::{DisplayOrder, ItemSource, Selection, SelectionChange};
use craft::color_ui::ui::{ColorPopover, PickedColor};
use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, CollectionEvent, Entry, FieldLayout, Props as _, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::Row;
use craft::ui::list::ThumbAspect;
use craft::ui::patterns::presets::{CellShape, PresetBrowser, PresetEvent, PresetFns, PresetRow, PresetSource, PresetState, PresetTiles, PresetView};
use craft::ui::pickers::Select;
use craft::ui::primitives::FacePaint;
use craft::ui::runtime::env::{Env, UnitKind};
use craft::ui::sections::Panel;
use craft::ui::tabs::{Tab, TabKind, TabStrip};
use craft::ui::text::{FieldLook, NumberField, TextField};
use craft::ui::value_drag::Slider;
use egui::Rect;
use filmcraft_engine::graphic_templates::{self, LibraryEntry, thumbnail_cached};
use filmcraft_project::graphic::{self, layer_display_name, layer_indices};
use filmcraft_project::gtemplate::ControlKind;
use filmcraft_project::{ClipId, ParamValue, RollMode, TrackItem};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::FilmcraftApp;

/// Frontend state (`UiState::gfx_templates`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GfxTemplatesState {
    /// Essential Graphics tab: "browse", "edit", or "" (Edit when a graphic is selected).
    pub tab: String,
    /// The template browser's state.
    pub browser: PresetState<String>,
    /// Category filter ("" = all).
    pub category: String,
    pub selected: Option<String>,
}

const THUMB_W: u32 = 192;

#[derive(craft::ui::contract::MemoProps)]
struct LibraryRows {
    revision: u64,
    language_revision: u64,
    category: String,
    #[memo_props(covered_by = "revision", reason = "`library_changed` bumps the revision whenever the shared library is read again")]
    library: Arc<Vec<LibraryEntry>>,
}

fn library_rows(input: &LibraryRows, _: &Env) -> Vec<PresetRow<String>> {
    input
        .library
        .iter()
        .filter(|entry| input.category.is_empty() || entry.template.category == input.category)
        .map(|entry| {
            let template = &entry.template;
            let translate = |text: &str| crate::i18n::I18N.t(crate::i18n::lang(), text).to_string();
            let category = translate(&template.category);
            let caption = if entry.path.is_some() { tlf!("{category} · My Template", category) } else { category };
            let mut words = vec![template.category.clone(), translate(&template.category), template.description.clone(), translate(&template.description)];
            for tag in &template.tags {
                words.push(tag.clone());
                words.push(translate(tag));
            }
            let pixels = thumbnail_cached(template, THUMB_W);
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            template.id.hash(&mut hash);
            (Arc::as_ptr(&pixels) as usize).hash(&mut hash);
            let identity = hash.finish();
            PresetRow::item(template.id.clone(), translate(&template.name), 0)
                .caption(caption)
                .tooltip(translate(&template.description))
                .keywords(words)
                .automation_key(format!("gfxTemplates.item.{}", template.id))
                .preview_face(
                    ThumbAspect::new(16, 9),
                    FacePaint::new(identity, move |cx, rect| {
                        cx.with_draw(|draw| {
                            let texture = draw.cached_texture(("gfx-template", identity), || {
                                egui::ColorImage::from_rgba_unmultiplied([pixels.0 as usize, pixels.1 as usize], &pixels.2)
                            });
                            let size = egui::vec2(pixels.0 as f32, pixels.1 as f32);
                            let scale = (rect.width() / size.x).min(rect.height() / size.y);
                            let picture = Rect::from_center_size(rect.center(), size * scale);
                            // A template's frame is transparent: it stands on the canvas surface, as on the Program
                            // monitor's canvas, so its white titles read.
                            draw.fill(&craft::ui::primitives::PaintShape::Rect(rect, egui::CornerRadius::ZERO), draw.role(|c| c.surface.canvas));
                            draw.texture(picture, texture, Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)));
                        });
                    }),
                )
        })
        .collect()
}

struct TemplateTabs;
impl DisplayOrder<usize> for TemplateTabs {
    fn len(&self) -> usize {
        2
    }
    fn key(&self, at: usize) -> usize {
        at
    }
}
impl ItemSource<usize> for TemplateTabs {}

/// The Essential Graphics panel: Browse and Edit tabs.
pub fn essential_graphics(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    app.template_watch.set(graphic_templates::user_templates_dir(&app.session).map(|path| ((), path)));
    if !app.template_watch.take_changes().is_empty() {
        graphic_templates::library_changed(&mut app.session);
    }
    let tab = match app.ui.gfx_templates.tab.as_str() {
        "browse" => "browse",
        "edit" => "edit",
        _ if crate::panels::graphics::graphic_selected(app) => "edit",
        _ => "browse",
    };
    let current = usize::from(tab == "edit");
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("essential-graphics"));
    Panel::new(tl!("Essential Graphics").to_string()).show(&mut child, |ui, _| {
        // Production's shown Browse or Edit tab was semibold over an accent underline: the accent text-tab look,
        // scoped to this strip.
        let strip = TabStrip::new(tl!("Essential Graphics").to_string()).kind(TabKind::Text).width(craft::ui::tabs::TabWidth::Even);
        let tabs = craft::ui::runtime::env::with_env(
            ui,
            |overrides| {
                overrides.values.set(craft::ui::tabs::TextTabLook::Accent);
            },
            |ui| {
                strip.shown(current).show_items(ui, &TemplateTabs, &mut |index, _| {
                    let (name, label) = if *index == 0 { ("browse", tl!("Browse")) } else { ("edit", tl!("Edit")) };
                    Tab::new(label.to_string()).automation_key(format!("essentialGraphics.tab.{name}"))
                })
            },
        );
        for event in tabs.response.events {
            if let CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } = event
                && let Some(index) = keys.last()
            {
                app.ui.gfx_templates.tab = if *index == 0 { "browse" } else { "edit" }.into();
            }
        }
        if tab == "edit" {
            let rect = ui.available_rect_before_wrap();
            crate::panels::graphics::properties(app, ui, rect);
        } else {
            browse(app, ui);
        }
    });
}

fn browse(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let (revision, library) = graphic_templates::shared_library(&mut app.session);
    let mut categories: Vec<String> = library.iter().map(|entry| entry.template.category.clone()).collect();
    categories.sort();
    categories.dedup();
    let mut choices = vec![Entry::new(String::new(), tl!("All Categories").to_string())];
    choices.extend(categories.into_iter().map(|category| Entry::new(category.clone(), crate::i18n::I18N.t(crate::i18n::lang(), &category).to_string())));
    let source = PresetSource::new(
        LibraryRows { revision, language_revision: crate::i18n::generation(), category: app.ui.gfx_templates.category.clone(), library: Arc::clone(&library) },
        PresetFns::new(library_rows),
    );
    let selection = app.ui.gfx_templates.selected.clone().map(Selection::single).unwrap_or_default();
    let mut install = false;
    let state = &mut app.ui.gfx_templates;
    let category = &mut state.category;
    // The category filter and Install share the search's row, after the search field.
    let out = PresetBrowser::new(tl!("Templates").to_string(), Bind::bound(&mut state.browser), &source)
        .selection(Bind::given(selection))
        .search_hint(tl!("Search templates").to_string())
        .no_match(tl!("No templates match.").to_string())
        .view_lock(PresetView::Grid)
        // production's template cards: the picture large, the name and category under it
        .tiles(PresetTiles::Cards)
        .card_mark(craft::ui::tile_grid::CardMark::Card)
        .cell_shape(CellShape::ratio(16, 9))
        .toolbar(true)
        .search_key("gfxTemplates.search")
        .tools(|ui| {
            Select::new(tl!("Category").to_string(), Bind::bound(&mut *category), &choices).automation_key("gfxTemplates.category").show(ui);
            install = Button::new(tl!("Install…").to_string())
                .tooltip(tl!("Install Motion Graphics Template (.fcgt)").to_string())
                .automation_key("gfxTemplates.install")
                .show(ui)
                .clicked();
        })
        .drag_payload(|drag| Some(crate::drag::DragPayload::Template(drag.grabbed.clone())))
        .show(ui);
    let mut apply = None;
    for event in out.events {
        match event {
            PresetEvent::Select { key, .. } => app.ui.gfx_templates.selected = Some(key),
            PresetEvent::Activate { key, .. } => {
                app.ui.gfx_templates.selected = Some(key.clone());
                apply = Some(key);
            }
            PresetEvent::Selection(SelectionChange::Set(keys)) => app.ui.gfx_templates.selected = keys.last().cloned(),
            PresetEvent::Selection(SelectionChange::Clear) => app.ui.gfx_templates.selected = None,
            _ => {}
        }
    }
    let selected = app.ui.gfx_templates.selected.clone();
    let selected_entry = selected.as_ref().and_then(|id| library.iter().find(|entry| entry.template.id == *id));
    let user = selected_entry.is_some_and(|entry| entry.path.is_some());
    let mut remove = false;
    Row::new().show(ui, |ui, _| {
        if Button::new(tl!("Apply").to_string()).enabled(selected.is_some()).automation_key("gfxTemplates.apply").show(ui).clicked() {
            apply = selected.clone();
        }
        remove = Button::new(tl!("Remove").to_string()).enabled(user).automation_key("gfxTemplates.remove").show(ui).clicked();
        if let Some(entry) = selected_entry {
            Text::new(tlf!("{n} editable properties", n = entry.template.controls.len())).shade(Shade::Faint).show(ui);
        }
    });
    if install && let Some(Err(error)) = route(app, ui.ctx(), "graphics.template.install", &json!({})) {
        app.ui.status = error;
    }
    if remove
        && let Some(id) = &selected
        && let Err(error) = app.session.execute("graphics.template.remove", json!({"template": id}))
    {
        app.ui.status = error.to_string();
    }
    if let Some(id) = apply {
        match app.session.execute("graphics.template.apply", json!({"template": id})) {
            Ok(_) => app.ui.gfx_templates.tab = "edit".into(),
            Err(error) => app.ui.status = error.to_string(),
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Edit tab sections (called from `graphics::properties`)
// ------------------------------------------------------------------------------------------------

/// Merge-key suffixes of the clip-wide edits (the layer edits use `graphics:<clip>:<layer>`).
const TEMPLATE_SUFFIX: &str = "template";
const TIME_SUFFIX: &str = "time";

fn clip_merge_key(clip: ClipId, suffix: &str) -> String {
    format!("graphics:{}:{suffix}", clip.0)
}

/// Whether the Edit-tab section stored under `key` in `collapsed_fx` is open.
fn section_open(app: &FilmcraftApp, key: &str) -> bool {
    !app.ui.collapsed_fx.iter().any(|item| item == key)
}

/// Stores the open state a `Section` left in `open` back into `collapsed_fx`.
fn section_sync(app: &mut FilmcraftApp, key: String, open: bool) {
    if open {
        app.ui.collapsed_fx.retain(|item| item != &key);
    } else if !app.ui.collapsed_fx.contains(&key) {
        app.ui.collapsed_fx.push(key);
    }
}

/// The "Template Properties" section of Essential Graphics ▸ Edit. Returns whether the graphic
/// has a template.
pub(crate) fn template_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, mt: Tick) -> bool {
    let Some(link) = it.graphic.as_ref().and_then(|meta| meta.template.as_ref()) else { return false };
    let section_key = "gfx:Template Properties".to_string();
    let mut open = section_open(app, &section_key);
    let merge = clip_merge_key(clip, TEMPLATE_SUFFIX);
    super::graphics::property_section(tl!("Template Properties").to_string())
        .automation_key("graphics.section.TemplateProperties")
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            super::graphics::section_rows(ui, |ui| {
                Text::new(tlf!("Template: {name}", name = link.name)).role(craft::ui::style::TypeRole::Caption).shade(Shade::Faint).show(ui);
                for control in &link.controls {
                    let Some(effect) =
                        it.effects.iter().find(|effect| graphic::is_layer(effect) && filmcraft_project::gtemplate::layer_uid(effect) == control.layer)
                    else {
                        continue;
                    };
                    let label = crate::i18n::I18N.t(crate::i18n::lang(), &control.name).to_string();
                    let id = format!("gfxTemplates.control.{}", control.id);
                    let current = effect.params.get(&control.param).map(|param| param.value_at(mt));
                    macro_rules! send {
                    ($event:expr, $value:expr) => {{
                        let params = json!({"clip": clip.0, "control": control.id, "value": $value});
                        if let Err(error) = crate::value_edit::run(app, $event, "graphics.template.set", params, &merge) {
                            app.ui.status = error;
                        }
                    }};
                }
                    if control.param == "enabled" || control.kind == ControlKind::Checkbox {
                        let mut value = if control.param == "enabled" { effect.enabled } else { current.and_then(|value| value.as_bool()).unwrap_or(false) };
                        let row = Field::new(label.clone())
                            .show(ui, |ui, _| Checkbox::new(Bind::bound(&mut value)).label(label.clone()).automation_key(id.clone()).show(ui));
                        if let Some(out) = row.inner {
                            for event in &out.events {
                                send!(event, json!(event.value().copied().unwrap_or(value)));
                            }
                        }
                        continue;
                    }
                    match control.kind {
                        ControlKind::Text => {
                            let mut value = match current {
                                Some(ParamValue::Text(value)) => value,
                                _ => String::new(),
                            };
                            let multiline = value.contains('\n');
                            let mut field = Field::new(label.clone());
                            if multiline {
                                field = field.layout(FieldLayout::Above);
                            }
                            let row = field.show(ui, |ui, _| {
                                let mut input = TextField::new(label.clone(), Bind::bound(&mut value)).automation_key(id.clone());
                                if multiline {
                                    // spans the section under its label and grows with its text, as production showed
                                    // every line of a template's text (as the Source Text area of a text layer)
                                    input = input.lines(2).max_lines(usize::MAX).sizing(craft::ui::contract::Sizing::FillWidth);
                                }
                                input.show(ui)
                            });
                            if let Some(out) = row.inner {
                                for event in &out.events {
                                    send!(event, json!(event.value().unwrap_or(&value)));
                                }
                            }
                        }
                        ControlKind::Color => {
                            let [r, g, b, _] = current.and_then(|value| value.as_color()).unwrap_or([1.0; 4]);
                            let mut value = PickedColor::rgb(craft::theme::Srgba::rgb(r, g, b));
                            let row = Field::new(label.clone())
                                .show(ui, |ui, _| ColorPopover::new(label.clone(), Bind::bound(&mut value)).automation_key(id.clone()).show(ui));
                            if let Some(out) = row.inner {
                                for event in out.events {
                                    let event = event.map(|color| color.color.to_rgba().0);
                                    let color = event.value().copied().unwrap_or(value.color.to_rgba().0);
                                    send!(&event, json!(super::graphics::color_hex(color, false)));
                                }
                            }
                        }
                        ControlKind::Slider => {
                            let mut value = current.and_then(|value| value.as_f64()).unwrap_or(0.0);
                            let range = slider_range(control.min, control.max);
                            let row = Field::new(label.clone())
                                .show(ui, |ui, _| Slider::new(Bind::bound(&mut value), range.clone()).label(label.clone()).automation_key(id.clone()).show(ui));
                            if let Some(out) = row.inner {
                                for event in &out.events {
                                    send!(event, json!(event.value().copied().unwrap_or(value)));
                                }
                            }
                        }
                        ControlKind::Font => {
                            let mut value = match current {
                                Some(ParamValue::Text(value)) => value,
                                _ => String::new(),
                            };
                            let row = Field::new(label.clone()).show(ui, |ui, _| {
                                craft::font_manager::picker::FontPicker::new(label.clone(), Bind::bound(&mut value), craft::font_catalog::Catalog::global())
                                    .automation_key(id.clone())
                                    .show(ui)
                            });
                            if let Some(out) = row.inner {
                                for event in &out.edit.events {
                                    send!(event, json!(event.value().unwrap_or(&value)));
                                }
                            }
                        }
                        ControlKind::Position => {
                            let point = current.and_then(|value| value.as_vec2()).unwrap_or_default();
                            let mut values = [Some(point.x), Some(point.y)];
                            Field::new(label.clone()).show(ui, |ui, _| {
                                Row::new().show(ui, |ui, _| {
                                    for (index, axis) in ["x", "y"].into_iter().enumerate() {
                                        let out = NumberField::new(format!("{label} {}", axis.to_uppercase()), Bind::bound(&mut values[index]))
                                            .look(FieldLook::Inline)
                                            .unit(axis.to_uppercase())
                                            .automation_key(format!("{id}.{axis}"))
                                            .show(ui);
                                        for event in &out.edit.events {
                                            send!(event, json!([values[0].unwrap_or_default(), values[1].unwrap_or_default()]));
                                        }
                                    }
                                });
                            });
                        }
                        ControlKind::Checkbox => {}
                    }
                }
            })
        });
    section_sync(app, section_key, open);
    true
}

/// The "Responsive Design - Time" section of Essential Graphics ▸ Edit.
pub(crate) fn responsive_time(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem) {
    let key = "gfx:Responsive Design - Time".to_owned();
    let mut open = section_open(app, &key);
    let meta = it.graphic.as_deref().cloned().unwrap_or_default();
    let rate = app.session.sequence_rate();
    let frames = |value: Tick| rate.frame_at(rate.snap_nearest(value)) as f64;
    let merge = clip_merge_key(clip, TIME_SUFFIX);
    super::graphics::property_section(tl!("Responsive Design - Time").to_string())
        .automation_key("graphics.section.ResponsiveDesign-Time")
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            super::graphics::section_rows(ui, |ui| {
                frame_field(app, ui, clip, &merge, ("time", "intro"), tl!("Intro Duration"), frames(meta.intro));
                frame_field(app, ui, clip, &merge, ("time", "outro"), tl!("Outro Duration"), frames(meta.outro));

                // The mode names `graphics.setRoll` takes, one per `RollMode::ALL` entry.
                let name_of = |mode: RollMode| match mode {
                    RollMode::Off => "off",
                    RollMode::Roll => "roll",
                    RollMode::CrawlLeft => "crawlLeft",
                    RollMode::CrawlRight => "crawlRight",
                };
                let mut mode = name_of(meta.roll.mode).to_string();
                let choices: Vec<_> = RollMode::ALL
                    .into_iter()
                    .map(|mode| Entry::new(name_of(mode).to_string(), crate::i18n::I18N.t(crate::i18n::lang(), mode.label()).to_string()))
                    .collect();
                let selected = Field::new(tl!("Roll").to_string()).show(ui, |ui, _| {
                    // The choice is as wide as its longest entry, as production's, not the value column's width.
                    Select::new(tl!("Roll").to_string(), Bind::bound(&mut mode), &choices)
                        .sizing(craft::ui::contract::Sizing::Content)
                        .automation_key("graphics.roll.mode")
                        .show(ui)
                });
                if let Some(out) = selected.inner {
                    for event in &out.events {
                        let chosen = event.value().map(String::as_str).unwrap_or(&mode);
                        if let Err(error) = crate::value_edit::run(app, event, "graphics.setRoll", json!({"clip": clip.0, "mode": chosen}), &merge) {
                            app.ui.status = error;
                        }
                    }
                }
                if meta.roll.mode != RollMode::Off {
                    // The checks stand in the value column, under the Roll choice, named by their own labels. A column too
                    // narrow for both puts the second on its own line, its label whole.
                    let side = craft::ui::contract::SideLabel::new().kind(craft::ui::contract::LabelKind::Hidden);
                    Field::new(tl!("Off Screen").to_string()).side(side).show(ui, |ui, _| {
                        Row::new().wrap(true).show(ui, |ui, _| {
                            for (name, label, mut value) in [
                                ("startOffScreen", tl!("Start Off Screen"), meta.roll.start_off_screen),
                                ("endOffScreen", tl!("End Off Screen"), meta.roll.end_off_screen),
                            ] {
                                let out =
                                    Checkbox::new(Bind::bound(&mut value)).label(label.to_string()).automation_key(format!("graphics.roll.{name}")).show(ui);
                                for event in &out.events {
                                    let chosen = event.value().copied().unwrap_or(value);
                                    if let Err(error) = crate::value_edit::run(app, event, "graphics.setRoll", json!({"clip": clip.0, (name): chosen}), &merge)
                                    {
                                        app.ui.status = error;
                                    }
                                }
                            }
                        });
                    });
                    for (name, label, ticks) in [
                        ("preroll", tl!("Preroll"), meta.roll.preroll),
                        ("easeIn", tl!("Ease In"), meta.roll.ease_in),
                        ("easeOut", tl!("Ease Out"), meta.roll.ease_out),
                        ("postroll", tl!("Postroll"), meta.roll.postroll),
                    ] {
                        frame_field(app, ui, clip, &merge, ("roll", name), label, frames(ticks));
                    }
                }
            })
        });
    section_sync(app, key, open);
}

/// One frame-count `NumberField` of the Responsive Design - Time section: `group` is `time` (intro,
/// outro) or `roll`, and picks the command that stores it; `slot` is `(group, name)`.
fn frame_field(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, merge: &str, slot: (&str, &str), label: &str, frames: f64) {
    let (group, name) = slot;
    let mut value = Some(frames);
    let row = Field::new(label.to_string()).show(ui, |ui, _| {
        // A frame count is a boxed field as wide as its value, as production's.
        NumberField::new(label.to_string(), Bind::bound(&mut value))
            .sizing(craft::ui::contract::Sizing::Content)
            .fit(craft::ui::text::NumberFit::Value)
            .unit_kind(UnitKind::Frames)
            .range(0.0..=100_000.0)
            .automation_key(format!("graphics.{group}.{name}"))
            .show(ui)
    });
    if let Some(out) = row.inner {
        for event in &out.edit.events {
            let value = event.value().copied().flatten().or(value).unwrap_or_default().round();
            let command = if group == "time" { "graphics.setResponsiveTime" } else { "graphics.setRoll" };
            let params = json!({"clip": clip.0, (format!("{name}Frames")): value});
            if let Err(error) = crate::value_edit::run(app, event, command, params, merge) {
                app.ui.status = error;
            }
        }
    }
}

/// The "Responsive Design - Position" section of Essential Graphics ▸ Edit.
pub(crate) fn responsive_position(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, layer: usize) {
    let indices = layer_indices(&it.effects);
    let Some(&effect) = indices.get(layer) else { return };
    let pin = it.effects[effect].layer.as_ref().and_then(|data| data.pin.clone());
    let target = match pin.as_ref().map(|pin| pin.to) {
        None => "none".to_string(),
        Some(filmcraft_project::PinTarget::Frame) => "frame".to_string(),
        Some(filmcraft_project::PinTarget::Layer(uid)) => indices
            .iter()
            .position(|&index| filmcraft_project::gtemplate::layer_uid(&it.effects[index]) == uid)
            .map(|index| index.to_string())
            .unwrap_or_else(|| "none".to_string()),
    };
    let mut entries = vec![Entry::new("none".to_string(), tl!("None").to_string()), Entry::new("frame".to_string(), tl!("Video Frame").to_string())];
    entries.extend(
        indices
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != layer)
            .map(|(index, &effect)| Entry::new(index.to_string(), layer_display_name(&it.effects[effect], index))),
    );
    let key = "gfx:Responsive Design - Position".to_owned();
    let merge = format!("graphics:{}:{layer}", clip.0);
    let mut open = section_open(app, &key);
    super::graphics::property_section(tl!("Responsive Design - Position").to_string())
        .automation_key("graphics.section.ResponsiveDesign-Position")
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            super::graphics::section_rows(ui, |ui| {
                let mut selected = target.clone();
                let row = Field::new(tl!("Pin To").to_string())
                    .show(ui, |ui, _| Select::new(tl!("Pin To").to_string(), Bind::bound(&mut selected), &entries).automation_key("graphics.pin.to").show(ui));
                if let Some(out) = row.inner {
                    for event in &out.events {
                        let selected = event.value().unwrap_or(&selected);
                        let to = selected.parse::<usize>().map_or_else(|_| json!(selected), |index| json!(index));
                        if let Err(error) = crate::value_edit::run(app, event, "graphics.pin", json!({"clip": clip.0, "layer": layer, "to": to}), &merge) {
                            app.ui.status = error;
                        }
                    }
                }
                if let Some(pin) = &pin {
                    let mut edges = [pin.left, pin.top, pin.right, pin.bottom];
                    let to = target.parse::<usize>().map_or_else(|_| json!(target), |index| json!(index));
                    Field::new(tl!("Pinned Edges").to_string()).show(ui, |ui, _| {
                        Row::new().show(ui, |ui, _| {
                            for (index, (name, label)) in [("left", "L"), ("top", "T"), ("right", "R"), ("bottom", "B")].into_iter().enumerate() {
                                // Production's edge letters are bare at rest and a solid tile while pinned.
                                let out = ToggleButton::new(label, Bind::bound(&mut edges[index]))
                                    .variant(craft::theme::Variant::GHOST)
                                    .size(craft::theme::ControlSize::Sm)
                                    .automation_key(format!("graphics.pin.{name}"))
                                    .show(ui);
                                for event in &out.events {
                                    let list: Vec<_> =
                                        ["left", "top", "right", "bottom"].into_iter().zip(edges).filter_map(|(name, on)| on.then_some(name)).collect();
                                    let params = if list.is_empty() {
                                        json!({"clip": clip.0, "layer": layer, "to": "none"})
                                    } else {
                                        json!({"clip": clip.0, "layer": layer, "to": to, "edges": list})
                                    };
                                    if let Err(error) = crate::value_edit::run(app, event, "graphics.pin", params, &merge) {
                                        app.ui.status = error;
                                    }
                                }
                            }
                        });
                    });
                }
            })
        });
    section_sync(app, key, open);
}

mod template_dialogs;
pub(crate) use template_dialogs::route;

/// How wide a template slider is drawn on a side the control leaves unbounded: the width of the
/// default range `0..=100` a control with no bounds at all shows.
const SLIDER_SPAN: f64 = 100.0;

/// The range a template slider shows, matching what `graphics.template.set` accepts: a clip saved with `min > max`
/// (or a number that is not finite) must not reach the slider's clamp, which panics on a reversed range. A non-finite
/// bound counts as missing (the engine drops it too); a finite bound stays on its own side, and a missing side is drawn
/// [`SLIDER_SPAN`] away from it, so every position of the slider is a value the engine keeps.
fn slider_range(min: Option<f64>, max: Option<f64>) -> std::ops::RangeInclusive<f64> {
    let finite = |v: Option<f64>| v.filter(|v| v.is_finite());
    match (finite(min), finite(max)) {
        (Some(lo), Some(hi)) if lo <= hi => lo..=hi,
        (Some(lo), Some(hi)) => hi..=lo,
        (Some(lo), None) => lo..=lo + SLIDER_SPAN,
        (None, Some(hi)) => hi - SLIDER_SPAN..=hi,
        (None, None) => 0.0..=SLIDER_SPAN,
    }
}

#[cfg(test)]
mod tests {
    use super::slider_range;

    /// A reversed or non-finite saved range becomes one the slider's clamp accepts.
    #[test]
    fn a_reversed_slider_range_is_normalized() {
        for (min, max) in
            [(Some(10.0), Some(0.0)), (Some(f64::NAN), Some(-5.0)), (Some(1e9), None), (None, Some(-1.0)), (Some(f64::INFINITY), Some(f64::NEG_INFINITY))]
        {
            let r = slider_range(min, max);
            assert!(r.start() <= r.end(), "{min:?} {max:?} -> {r:?}");
            let _ = 5.0f64.clamp(*r.start(), *r.end());
        }
        assert_eq!(slider_range(Some(10.0), Some(0.0)), 0.0..=10.0);
        assert_eq!(slider_range(None, None), 0.0..=100.0);
    }

    /// A control bounded on one side only (or with the other bound not finite) keeps that bound at its own end of the
    /// slider and has room on the other end; the engine leaves the missing side unbounded.
    #[test]
    fn a_one_sided_slider_range_keeps_its_bound_on_its_side() {
        for (min, max) in [(Some(200.0), None), (Some(200.0), Some(f64::NAN)), (None, Some(-5.0)), (Some(f64::INFINITY), Some(-5.0))] {
            let r = slider_range(min, max);
            assert!(r.start() < r.end(), "{min:?} {max:?} -> {r:?}");
            if let Some(lo) = min.filter(|v| v.is_finite()) {
                assert_eq!(*r.start(), lo, "the minimum stays the low end: {r:?}");
            }
            if let Some(hi) = max.filter(|v| v.is_finite()) {
                assert_eq!(*r.end(), hi, "the maximum stays the high end: {r:?}");
            }
        }
    }
}
