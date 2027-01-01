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
//! `gfxTemplates.install`, `gfxTemplates.remove`, `gfxTemplates.browsePreset`; Edit tab:
//! `gfxTemplates.control.<control id>`, `gfxTemplates.preset`, `gfxTemplates.reset`,
//! `gfxTemplates.group.<group slug>`, `graphics.styles.*`, `graphics.palettes.*`,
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
use craft::ui::sections::{HeaderStrength, Panel, Section};
use craft::ui::tabs::{Tab, TabKind, TabStrip};
use craft::ui::text::{FieldLook, NumberField, TextField};
use craft::ui::value_drag::Slider;
use egui::Rect;
use filmcraft_engine::graphic_templates::{self, LibraryEntry, thumbnail_cached};
use filmcraft_project::graphic::{self, layer_display_name, layer_indices};
use filmcraft_project::gtemplate::{ControlKind, TemplateControl};
use filmcraft_project::{ClipId, ParamValue, RollMode, TrackItem};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::FilmcraftApp;

/// Value of a keyframe in the Text Animation keyframe builder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AnimationBuilderValue {
    Float { value: f64 },
    Point { x: f64, y: f64 },
    Color { color: [f32; 4] },
    Text { value: String },
    Bool { value: bool },
    Choice { value: String },
    Curve { points: Vec<[f64; 2]> },
    Path { closed: bool, vertices: Vec<AnimationBuilderVertex> },
}

/// One vertex of a mask path keyframe in the Text Animation keyframe builder: position and optional
/// incoming/outgoing Bézier tangents (absent = corner), in clip pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnimationBuilderVertex {
    pub p: [f64; 2],
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "in")]
    pub t_in: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "out")]
    pub t_out: Option<[f64; 2]>,
}

/// One keyframe row of the Text Animation keyframe builder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnimationBuilderKey {
    pub time: f64,
    pub value: AnimationBuilderValue,
    /// Curve of the segment leaving this key (linear, easeIn, easeOut, easeInOut, hold);
    /// absent means the track's curve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub easing: Option<String>,
}

/// One finished track waiting to be saved with the Text Animation keyframe preset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnimationBuilderTrack {
    pub parameter: String,
    #[serde(default = "default_builder_easing")]
    pub easing: String,
    pub keys: Vec<AnimationBuilderKey>,
}

fn default_builder_easing() -> String {
    "easeInOut".into()
}

/// Frontend state (`UiState::gfx_templates`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GfxTemplatesState {
    /// Essential Graphics tab: "browse", "edit", or "" (Edit when a graphic is selected).
    pub tab: String,
    /// The template browser's state.
    pub browser: PresetState<String>,
    /// Category filter ("" = all).
    pub category: String,
    pub selected: Option<String>,
    /// Preset selected in Browse for the next Apply ("" = the template's defaults).
    pub browse_preset: String,
    /// Style selected in the Styles section ("" = none).
    pub style: String,
    /// Name typed for Save Graphic Style.
    pub style_name: String,
    /// Palette selected in the Palette section ("" = none).
    pub palette: String,
    /// Name typed for New Palette from Layer.
    pub palette_name: String,
    /// Name typed for Save Preset in Template Properties.
    pub preset_name: String,
    /// Text animation preset selected in Properties.
    pub animation_preset: String,
    /// Name typed for Save Preset in Text Animation.
    pub animation_preset_name: String,
    /// Text animation duration in seconds (0 uses the preset default).
    pub animation_duration: f64,
    /// Extra delay before a Start animation or before the end of an End animation, in seconds.
    pub animation_delay: f64,
    /// Direction of Slide In / Slide Out: left, right, top or bottom.
    pub animation_direction: String,
    /// Easing: linear, easeIn, easeOut or easeInOut.
    pub animation_easing: String,
    /// Keyframe builder: parameter of the track being edited.
    pub animation_builder_parameter: String,
    /// Keyframe builder: easing of the track being edited.
    pub animation_builder_easing: String,
    /// Keyframe builder: placement of the keyframe preset ("start" or "end").
    pub animation_builder_placement: String,
    /// Keyframe builder: preset duration in seconds (0 = end of the last keyframe).
    pub animation_builder_duration: f64,
    /// Keyframe builder: keyframes of the track being edited.
    pub animation_builder_keys: Vec<AnimationBuilderKey>,
    /// Keyframe builder: finished tracks included in the next saved preset.
    pub animation_builder_tracks: Vec<AnimationBuilderTrack>,
    /// Keyframe builder for clip effects: target effect index (empty = first maskable effect).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub animation_builder_effect: String,
    /// Mask animation section of a clip's Properties: selected mask keyframe preset.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub animation_mask_preset: String,
}

impl Default for GfxTemplatesState {
    fn default() -> Self {
        Self {
            tab: String::new(),
            browser: PresetState::default(),
            category: String::new(),
            selected: None,
            browse_preset: String::new(),
            style: String::new(),
            style_name: String::new(),
            palette: String::new(),
            palette_name: String::new(),
            preset_name: String::new(),
            animation_preset: "fade-in".into(),
            animation_preset_name: String::new(),
            animation_duration: 0.0,
            animation_delay: 0.0,
            animation_direction: "left".into(),
            animation_easing: "easeInOut".into(),
            animation_builder_parameter: "opacity".into(),
            animation_builder_easing: "easeInOut".into(),
            animation_builder_placement: "start".into(),
            animation_builder_duration: 0.0,
            animation_builder_keys: vec![
                AnimationBuilderKey { time: 0.0, value: AnimationBuilderValue::Float { value: 0.0 }, easing: None },
                AnimationBuilderKey { time: 1.0, value: AnimationBuilderValue::Float { value: 100.0 }, easing: None },
            ],
            animation_builder_tracks: Vec::new(),
            animation_builder_effect: String::new(),
            animation_mask_preset: String::new(),
        }
    }
}

const THUMB_W: u32 = 192;

#[derive(craft::ui::contract::MemoProps)]
struct LibraryRows {
    revision: u64,
    language_revision: u64,
    category: String,
    item_prefix: String,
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
            let mut words = vec![
                template.id.clone(),
                template.name.clone(),
                template.category.clone(),
                translate(&template.category),
                template.description.clone(),
                translate(&template.description),
            ];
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
                .automation_key(format!("{}.{}", input.item_prefix, template.id))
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

fn refresh_templates(app: &mut FilmcraftApp) {
    app.template_watch.set(graphic_templates::user_templates_dir(&app.session).map(|path| ((), path)));
    if !app.template_watch.take_changes().is_empty() {
        graphic_templates::library_changed(&mut app.session);
    }
}

/// The Templates panel: the Graphics Templates library (Browse) as its own dockable panel.
pub fn templates_panel(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    refresh_templates(app);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("graphic-templates-panel"));
    child.set_clip_rect(rect);
    Panel::new(tl!("Templates").to_string()).show(&mut child, |ui, _| browse(app, ui, "graphicTemplates"));
}

/// The Essential Graphics panel: Browse and Edit tabs.
pub fn essential_graphics(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    refresh_templates(app);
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
            browse(app, ui, "gfxTemplates");
        }
    });
}

fn browse(app: &mut FilmcraftApp, ui: &mut egui::Ui, prefix: &str) {
    let (revision, library) = graphic_templates::shared_library(&mut app.session);
    let mut categories: Vec<String> = library.iter().map(|entry| entry.template.category.clone()).collect();
    categories.sort();
    categories.dedup();
    let mut choices = vec![Entry::new(String::new(), tl!("All Categories").to_string())];
    choices.extend(categories.into_iter().map(|category| Entry::new(category.clone(), crate::i18n::I18N.t(crate::i18n::lang(), &category).to_string())));
    let source = PresetSource::new(
        LibraryRows {
            revision,
            language_revision: crate::i18n::generation(),
            category: app.ui.gfx_templates.category.clone(),
            item_prefix: format!("{prefix}.item"),
            library: Arc::clone(&library),
        },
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
        .search_key(format!("{prefix}.search"))
        .tools(|ui| {
            Select::new(tl!("Category").to_string(), Bind::bound(&mut *category), &choices).automation_key(format!("{prefix}.category")).show(ui);
            install = Button::new(tl!("Install…").to_string())
                .tooltip(tl!("Install Motion Graphics Template (.fcgt)").to_string())
                .automation_key(format!("{prefix}.install"))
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
    let template_presets = selected_entry.map(|entry| entry.template.presets.as_slice()).unwrap_or(&[]);
    let committed_preset = app.ui.gfx_templates.browse_preset.clone();
    let mut preset_choice = committed_preset.clone();
    if !template_presets.iter().any(|preset| preset.id == preset_choice) {
        preset_choice.clear();
    }
    let mut preset_changed: Option<String> = None;
    let mut remove = false;
    Row::new().show(ui, |ui, _| {
        if Button::new(tl!("Apply").to_string()).enabled(selected.is_some()).automation_key(format!("{prefix}.apply")).show(ui).clicked() {
            apply = selected.clone();
        }
        if !template_presets.is_empty() {
            let mut entries = vec![Entry::new(String::new(), tl!("Default").to_string()).key("default")];
            entries.extend(
                template_presets
                    .iter()
                    .map(|preset| Entry::new(preset.id.clone(), crate::i18n::I18N.t(crate::i18n::lang(), &preset.name).to_string()).key(preset.id.clone())),
            );
            let out =
                Select::new(tl!("Preset").to_string(), Bind::bound(&mut preset_choice), &entries).automation_key(format!("{prefix}.browsePreset")).show(ui);
            for event in &out.events {
                let picked = event.value().cloned().unwrap_or_else(|| preset_choice.clone());
                if picked != committed_preset {
                    preset_choice = picked.clone();
                    preset_changed = Some(picked);
                }
            }
        }
        remove = Button::new(tl!("Remove").to_string()).enabled(user).automation_key(format!("{prefix}.remove")).show(ui).clicked();
        if let Some(entry) = selected_entry {
            Text::new(tlf!("{n} editable properties", n = entry.template.controls.len())).shade(Shade::Faint).show(ui);
        }
    });
    if let Some(preset) = preset_changed {
        app.ui.gfx_templates.browse_preset = preset;
    }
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
        let preset =
            template_presets.iter().find(|preset| preset.id == app.ui.gfx_templates.browse_preset && !preset.id.is_empty()).map(|preset| preset.id.clone());
        let params = match preset {
            Some(preset) => json!({"template": id, "preset": preset}),
            None => json!({"template": id}),
        };
        match app.session.execute("graphics.template.apply", params) {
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
pub(crate) fn section_open(app: &FilmcraftApp, key: &str) -> bool {
    !app.ui.collapsed_fx.iter().any(|item| item == key)
}

/// Stores the open state a `Section` left in `open` back into `collapsed_fx`.
pub(crate) fn section_sync(app: &mut FilmcraftApp, key: String, open: bool) {
    if open {
        app.ui.collapsed_fx.retain(|item| item != &key);
    } else if !app.ui.collapsed_fx.contains(&key) {
        app.ui.collapsed_fx.push(key);
    }
}

/// One row of Template Properties: `control` edits `effect` of `clip`.
fn template_control_row(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    clip: ClipId,
    effect: &filmcraft_project::EffectInstance,
    control: &TemplateControl,
    mt: Tick,
    merge: &str,
) {
    let label = crate::i18n::I18N.t(crate::i18n::lang(), &control.name).to_string();
    let id = format!("gfxTemplates.control.{}", control.id);
    let current = effect.params.get(&control.param).map(|param| param.value_at(mt));
    macro_rules! send {
        ($event:expr, $value:expr) => {{
            let params = json!({"clip": clip.0, "control": control.id, "value": $value});
            if let Err(error) = crate::value_edit::run(app, $event, "graphics.template.set", params, merge) {
                app.ui.status = error;
            }
        }};
    }
    if control.param == "enabled" || control.kind == ControlKind::Checkbox {
        let mut value = if control.param == "enabled" { effect.enabled } else { current.and_then(|value| value.as_bool()).unwrap_or(false) };
        let row = Field::new(label.clone()).show(ui, |ui, _| Checkbox::new(Bind::bound(&mut value)).label(label.clone()).automation_key(id.clone()).show(ui));
        if let Some(out) = row.inner {
            for event in &out.events {
                send!(event, json!(event.value().copied().unwrap_or(value)));
            }
        }
        return;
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
            let row = Field::new(label.clone()).show(ui, |ui, _| ColorPopover::new(label.clone(), Bind::bound(&mut value)).automation_key(id.clone()).show(ui));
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
            let range = control.min.unwrap_or(0.0)..=control.max.unwrap_or(100.0);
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
        ControlKind::Choice => {
            let current_choice = match current {
                Some(ParamValue::Choice(value)) => value,
                _ => control.default.as_ref().and_then(|value| control.choice_value(value)).unwrap_or(0),
            };
            let entries: Vec<_> = control
                .options
                .iter()
                .map(|option| {
                    Entry::new(option.value.to_string(), crate::i18n::I18N.t(crate::i18n::lang(), &option.label).to_string()).key(option.value.to_string())
                })
                .collect();
            let mut selected = current_choice.to_string();
            let row = Field::new(label.clone())
                .show(ui, |ui, _| Select::new(label.clone(), Bind::bound(&mut selected), &entries).automation_key(id.clone()).show(ui));
            if let Some(out) = row.inner {
                for event in &out.events {
                    let chosen = event.value().map(String::as_str).unwrap_or(&selected);
                    if let Ok(value) = chosen.parse::<u32>() {
                        send!(event, json!(value));
                    }
                }
            }
        }
        ControlKind::Checkbox => {}
    }
}

/// The "Template Properties" section of Essential Graphics ▸ Edit. Returns whether the graphic
/// has a template.
pub(crate) fn template_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, it: &TrackItem, mt: Tick) -> bool {
    let Some(link) = it.graphic.as_ref().and_then(|meta| meta.template.as_ref()) else { return false };
    let section_key = "gfx:Template Properties".to_string();
    let mut open = section_open(app, &section_key);
    let merge = clip_merge_key(clip, TEMPLATE_SUFFIX);
    // Ungrouped controls first, then each named group in the order it first appears.
    let mut groups: Vec<Option<&str>> = Vec::new();
    for control in &link.controls {
        let group = control.group.as_deref();
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    let presets = &link.presets;
    let active_preset = link.preset.clone();
    let has_defaults = link.controls.iter().any(|control| control.default.is_some());
    let mut preset_name = app.ui.gfx_templates.preset_name.clone();
    super::graphics::property_section(tl!("Template Properties").to_string())
        .automation_key("graphics.section.TemplateProperties")
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            super::graphics::section_rows(ui, |ui| {
                Text::new(tlf!("Template: {name}", name = link.name)).role(craft::ui::style::TypeRole::Caption).shade(Shade::Faint).show(ui);
                if !presets.is_empty() {
                    // "Custom" is the state of a graphic whose controls were edited by hand.
                    let mut entries = vec![Entry::new(String::new(), tl!("Custom").to_string()).key("custom")];
                    entries.extend(presets.iter().map(|preset| {
                        Entry::new(preset.id.clone(), crate::i18n::I18N.t(crate::i18n::lang(), &preset.name).to_string()).key(preset.id.clone())
                    }));
                    let current = active_preset.clone().unwrap_or_default();
                    let mut selected = current.clone();
                    let row = Field::new(tl!("Preset").to_string()).show(ui, |ui, _| {
                        Select::new(tl!("Preset").to_string(), Bind::bound(&mut selected), &entries).automation_key("gfxTemplates.preset").show(ui)
                    });
                    if let Some(out) = row.inner {
                        for event in &out.events {
                            let picked = event.value().cloned().unwrap_or_else(|| selected.clone());
                            if picked != current {
                                selected = picked.clone();
                                if !picked.is_empty()
                                    && let Err(error) = app.session.execute("graphics.template.applyPreset", json!({"clip": clip.0, "preset": picked}))
                                {
                                    app.ui.status = error.to_string();
                                }
                            }
                        }
                    }
                }
                let mut saved_preset = false;
                Row::new().show(ui, |ui, _| {
                    let out = TextField::new(tl!("Preset name").to_string(), Bind::bound(&mut preset_name)).automation_key("gfxTemplates.presetName").show(ui);
                    for event in &out.events {
                        preset_name = event.value().cloned().unwrap_or_else(|| preset_name.clone());
                    }
                    if Button::new(tl!("Save Preset").to_string())
                        .enabled(!preset_name.trim().is_empty())
                        .automation_key("gfxTemplates.savePreset")
                        .show(ui)
                        .clicked()
                    {
                        match app.session.execute("graphics.template.savePreset", json!({"clip": clip.0, "name": preset_name.trim()})) {
                            Ok(_) => saved_preset = true,
                            Err(error) => app.ui.status = error.to_string(),
                        }
                    }
                });
                if saved_preset {
                    preset_name.clear();
                }
                app.ui.gfx_templates.preset_name = preset_name.clone();
                if has_defaults {
                    Row::new().show(ui, |ui, _| {
                        if Button::new(tl!("Reset").to_string())
                            .tooltip(tl!("Reset the template properties to their default values").to_string())
                            .automation_key("gfxTemplates.reset")
                            .show(ui)
                            .clicked()
                            && let Err(error) = app.session.execute("graphics.template.reset", json!({"clip": clip.0}))
                        {
                            app.ui.status = error.to_string();
                        }
                    });
                }
                for group in &groups {
                    let controls: Vec<&TemplateControl> = link.controls.iter().filter(|control| control.group.as_deref() == *group).collect();
                    let Some(name) = *group else {
                        for control in controls {
                            if let Some(effect) =
                                it.effects.iter().find(|effect| graphic::is_layer(effect) && filmcraft_project::gtemplate::layer_uid(effect) == control.layer)
                            {
                                template_control_row(app, ui, clip, effect, control, mt, &merge);
                            }
                        }
                        continue;
                    };
                    let key = format!("gfx:Template Properties/{name}");
                    let mut group_open = section_open(app, &key);
                    let title = crate::i18n::I18N.t(crate::i18n::lang(), name).to_string();
                    Section::new(title)
                        .strength(HeaderStrength::Subheading)
                        .level(1)
                        .automation_key(format!("gfxTemplates.group.{}", filmcraft_project::gtemplate::slug(name)))
                        .open(Bind::bound(&mut group_open))
                        .show(ui, |ui, _| {
                            super::graphics::section_rows(ui, |ui| {
                                for control in &controls {
                                    if let Some(effect) = it
                                        .effects
                                        .iter()
                                        .find(|effect| graphic::is_layer(effect) && filmcraft_project::gtemplate::layer_uid(effect) == control.layer)
                                    {
                                        template_control_row(app, ui, clip, effect, control, mt, &merge);
                                    }
                                }
                            })
                        });
                    section_sync(app, key, group_open);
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

mod styles;
mod template_dialogs;
pub(crate) use styles::{palette_section, palettes_panel, styles_panel, styles_section};
pub(crate) use template_dialogs::route;
