//! Lined Script toolbar, settings, and keyboard coverage controls.

use super::{
    Action, Arc, FilmcraftApp, ItemId, MAX_THUMB_W, MIN_THUMB_W, PanelKind, Rect, ScriptColor, ScriptDocument, Stroke, current_line, guide_contents, json,
    pos2, script_color, select_line, select_source_match, selected_take_lines, source_matches, take_by_id, thumbnail_width, vec2,
};

const BUTTON: f32 = 24.0;
const SEARCH_MIN: f32 = 96.0;
const SEARCH_PREFERRED: f32 = 140.0;

enum CenterControl {
    Jump { scene: bool, caption_width: f32 },
    Search,
    SearchCount,
    Edit,
    Annotations,
    Transport,
    FindSource(u64),
}

pub(super) fn header(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, actions: &mut Vec<Action>) -> f32 {
    let active = super::document(app).cloned();
    let doc = active.as_deref();
    let t = app.tokens;
    let gap = ui.spacing().item_spacing.x;
    let inner = rect.shrink2(vec2(8.0, 0.0));
    let width = inner.width().max(1.0);
    let top = rect.top() + 4.0;
    let import_label = tl!("Import");
    let blank_label = tl!("Blank");
    let [import_width, blank_width] = pair_widths(ui, [import_label, blank_label], &t);
    let files_width = import_width + blank_width;
    let left = Rect::from_min_size(pos2(inner.left(), top), vec2(files_width, BUTTON));
    let mut files = toolbar_cell(ui, "files", left);
    group(&mut files, files_width, |ui| {
        let import = ui.add(segment(import_label, import_width, true, false)).on_hover_text(tl!("Plain text .txt supported."));
        app.auto.add_response("script.import", &import, import_label);
        if import.clicked() {
            actions.push(Action::Import);
        }
        let blank = ui.add(segment(blank_label, blank_width, false, true));
        app.auto.add_response("script.new", &blank, blank_label);
        if blank.clicked() {
            actions.push(Action::Create);
        }
    });

    let row_height = BUTTON.max(ui.spacing().interact_size.y);
    let stride = row_height + ui.spacing().item_spacing.y;
    let edges_fit = files_width + gap + 2.0 * BUTTON <= width;
    let right_y = if edges_fit { top } else { top + stride };
    let right = Rect::from_min_size(pos2(inner.right() - 2.0 * BUTTON, right_y), vec2(2.0 * BUTTON, BUTTON));
    settings_and_help(app, ui, right, rect.width());

    let mut controls = Vec::new();
    if let Some(doc) = active.as_ref() {
        let captions = pair_widths(ui, [tl!("Sc:"), tl!("Pg:")], &t);
        let chrome = ui.spacing().icon_width + ui.spacing().icon_spacing + 2.0 * ui.spacing().button_padding.x.min(4.0);
        for ((scene, caption_width), label) in [true, false].into_iter().zip(captions).zip(jump_label_widths(ui, doc)) {
            if scene || app.ui.script.show_page_controls {
                controls.push((CenterControl::Jump { scene, caption_width }, (caption_width + (label + chrome).ceil() + BUTTON).min(width)));
            }
        }
    }
    controls.push((CenterControl::Search, (SEARCH_MIN + 2.0 * BUTTON).min(width)));
    if doc.is_some() && !app.ui.script.search.is_empty() {
        let text = search_count(app);
        let measured = ui.painter().layout_no_wrap(text, egui::TextStyle::Body.resolve(ui.style()), t.text).size().x;
        controls.push((CenterControl::SearchCount, measured.ceil().min(width)));
    }
    controls.extend([(CenterControl::Edit, BUTTON), (CenterControl::Transport, 2.0 * BUTTON), (CenterControl::Annotations, 3.0 * BUTTON)]);
    if let Some(source) = app.ui.script.find_source {
        controls.push((CenterControl::FindSource(source), 190.0_f32.min(width)));
    }

    // Reserve equal clearance on both sides of the first row. Subsequent rows use the whole panel.
    let mut room = (width - 2.0 * (files_width.max(right.width()) + gap)).max(0.0);
    let mut y = right_y;
    let mut remaining = controls.as_slice();
    while !remaining.is_empty() {
        let mut used = 0.0;
        let mut count = 0;
        for (_, w) in remaining {
            let next = if count == 0 { *w } else { used + gap + w };
            if next > room && (count > 0 || room < width) {
                break;
            }
            used = next;
            count += 1;
        }
        // Pack whole controls at their minimum widths, then give spare room back to Search.
        let row = &remaining[..count];
        let search_extra =
            if row.iter().any(|(control, _)| matches!(control, CenterControl::Search)) { (room - used).clamp(0.0, SEARCH_PREFERRED - SEARCH_MIN) } else { 0.0 };
        let mut x = rect.center().x - (used + search_extra) * 0.5;
        for (control, w) in row {
            let w = if matches!(control, CenterControl::Search) { w + search_extra } else { *w };
            let bounds = Rect::from_min_size(pos2(x, y), vec2(w, row_height));
            let mut cell = toolbar_cell(ui, control.id(), bounds);
            match control {
                CenterControl::Jump { scene, caption_width } => {
                    if let Some(doc) = doc {
                        jump_field(app, &mut cell, doc, *scene, *caption_width, (w - caption_width - BUTTON).max(1.0));
                    }
                }
                CenterControl::Search => search_controls(app, &mut cell, active.as_ref()),
                CenterControl::SearchCount => {
                    let label = cell.label(search_count(app));
                    app.auto.add("script.search.count", label.rect, "Search result count");
                }
                CenterControl::Edit => edit_button(app, &mut cell),
                CenterControl::Annotations => annotation_buttons(app, &mut cell, doc, actions),
                CenterControl::Transport => transport_buttons(app, &mut cell, doc),
                CenterControl::FindSource(source) => find_source(app, &mut cell, *source),
            }
            x += w + gap;
        }
        remaining = &remaining[count..];
        if !remaining.is_empty() {
            y += stride;
            room = width;
        }
    }
    let bottom = (y + row_height + 8.0).min(rect.bottom());
    app.auto.add("script.toolbar", Rect::from_min_max(rect.min, pos2(rect.right(), bottom)), "Lined Script toolbar");
    ui.painter().line_segment([pos2(rect.min.x, bottom - 1.0), pos2(rect.max.x, bottom - 1.0)], Stroke::new(1.0, t.separator));
    bottom
}

impl CenterControl {
    fn id(&self) -> &'static str {
        match self {
            Self::Jump { scene: true, .. } => "scene",
            Self::Jump { scene: false, .. } => "page",
            Self::Search => "search",
            Self::SearchCount => "count",
            Self::Edit => "edit",
            Self::Annotations => "annotations",
            Self::Transport => "transport",
            Self::FindSource(_) => "source",
        }
    }
}

fn toolbar_cell(ui: &mut egui::Ui, id: &str, bounds: Rect) -> egui::Ui {
    ui.new_child(egui::UiBuilder::new().id_salt(("script.toolbar", id)).max_rect(bounds).layout(egui::Layout::left_to_right(egui::Align::Center)))
}

fn edit_button(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    use craft_ui::primitives::{IconSpec, paint_icon};
    let label = tl!("Edit");
    let enabled = app.ui.script.edit_mode;
    let edit = ui.add(segment("", BUTTON, true, true).selected(enabled)).on_hover_text(tl!("Edit screenplay text and headings"));
    edit.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, enabled, label));
    let env = craft_ui::runtime::env::Env::of(ui);
    let icon = IconSpec::svg(craft_behavior::IconId::new("pencil"));
    paint_icon(ui.painter(), &env.tokens, env.view().direction(), Rect::from_center_size(edit.rect.center(), vec2(15.0, 15.0)), &icon);
    app.auto.add_response("script.editMode", &edit, label);
    if edit.clicked() && (!enabled || app.ui.script.edit_line.is_none() || super::finish_script_fields(app)) {
        app.ui.script.edit_mode = !enabled;
    }
}

fn find_source(app: &mut FilmcraftApp, ui: &mut egui::Ui, source: u64) {
    let matches = source_matches(app, ItemId(source));
    let chooser = crate::legacy_dropdown::Dropdown::from_id_salt("script.findSource")
        .selected_text(tlf!("Choose linked take ({count})", count = matches.len()))
        .width(ui.max_rect().width())
        .truncate();
    chooser.show_ui(ui, |ui| {
        for entry in matches {
            let response = ui.selectable_label(false, &entry.label);
            app.auto.add(&format!("script.findSource.{}.{}", entry.item.0, entry.take), response.rect, &entry.label);
            if response.clicked() {
                select_source_match(app, &entry);
                app.ui.script.find_source = None;
            }
        }
    });
}

fn pair_widths(ui: &egui::Ui, labels: [&str; 2], t: &crate::theme::Tokens) -> [f32; 2] {
    let button_font = egui::TextStyle::Button.resolve(ui.style());
    labels.map(|label| {
        let text_width = ui.painter().layout_no_wrap(label.to_owned(), button_font.clone(), t.text).size().x;
        (text_width + 2.0 * ui.spacing().button_padding.x).ceil()
    })
}

fn assign_label_button(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: &ScriptDocument, scene: bool) {
    let row = current_line(doc, &app.ui.script);
    let has_label = row.and_then(|line| jump_label(line, scene)).is_some();
    let (id, tooltip) = match (scene, has_label) {
        (true, false) => ("script.scene.add", tl!("Assign scene number to selected row")),
        (true, true) => ("script.scene.add", tl!("Edit scene number")),
        (false, false) => ("script.page.add", tl!("Assign page number to selected row")),
        (false, true) => ("script.page.add", tl!("Edit page number")),
    };
    let hint = if row.is_some() {
        tooltip
    } else if scene {
        tl!("Select a row to add a scene number in the left margin.")
    } else {
        tl!("Select a row to add a page number in the right margin.")
    };
    let add = ui.add_enabled(row.is_some(), segment("+", BUTTON, false, true)).on_hover_text(hint).on_disabled_hover_text(hint);
    let name = format!("+ {hint}");
    add.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, add.enabled(), &name));
    app.auto.add_response(id, &add, &name);
    if add.clicked()
        && let Some(line) = row
    {
        app.ui.script.label_line = Some(line.id.0);
        app.ui.script.scroll_to_line = Some(line.id.0);
        if scene {
            app.ui.script.label_focus = Some(1);
            app.ui.script.scene_text = line.scene.clone().unwrap_or_default();
            app.ui.script.edit_scene = Some(line.id.0);
            app.ui.script.edit_page = None;
        } else {
            app.ui.script.label_focus = Some(2);
            app.ui.script.page_text = line.page.clone().unwrap_or_default();
            app.ui.script.edit_page = Some(line.id.0);
            app.ui.script.edit_scene = None;
        }
    }
}

fn jump_field(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: &ScriptDocument, scene: bool, caption_width: f32, field_width: f32) {
    let (key, caption) = if scene { ("scene", tl!("Sc:")) } else { ("page", tl!("Pg:")) };
    let t = app.tokens;
    let field_padding = ui.spacing().button_padding.x.min(4.0);
    let font = egui::TextStyle::Button.resolve(ui.style());
    group(ui, caption_width + field_width + BUTTON, |ui| {
        let name = if scene { tl!("Sc: Jump to scene") } else { tl!("Pg: Jump to page") };
        let (rect, label) = ui.allocate_exact_size(vec2(caption_width, 24.0), egui::Sense::hover());
        ui.painter().rect(rect, segment_corners(true, false), t.panel_bg, Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, caption, font, t.text_dim);
        label.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, caption));
        app.auto.add_response(&format!("script.{key}.caption"), &label, caption);
        let current = current_line(doc, &app.ui.script)
            .and_then(|line| doc.line_index(line.id))
            .and_then(|index| doc.lines[..=index].iter().rev().find(|line| jump_label(line, scene).is_some()));
        let selected = current.and_then(|line| jump_label(line, scene)).unwrap_or("—");
        ui.spacing_mut().button_padding.x = field_padding;
        let combo = crate::legacy_dropdown::Dropdown::from_id_salt(format!("script.{key}.combo"))
            .selected_text(selected)
            .width(field_width)
            .joined(segment_corners(false, false))
            .show_ui(ui, |ui| {
                // Repeated labels point to distinct rows and stay in screenplay order.
                for (value, line) in doc.lines.iter().filter_map(|line| Some((jump_label(line, scene)?, line))) {
                    let response = ui.selectable_label(current.is_some_and(|selected| selected.id == line.id), value);
                    app.auto.add(&format!("script.{key}.option.{}", line.id.0), response.rect, value);
                    if response.clicked() {
                        select_line(&mut app.ui.script, line, false);
                        app.ui.script.scroll_to_line = Some(line.id.0);
                    }
                }
            });
        let field = combo.response.on_hover_text(name);
        app.auto.add_response(&format!("script.{key}.combo"), &field, name);
        assign_label_button(app, ui, doc, scene);
    });
}

fn search_count(app: &FilmcraftApp) -> String {
    let count = app.ui.script.search_results.len();
    if count == 0 { tl!("No matches").to_owned() } else { tlf!("{current} of {count}", current = app.ui.script.search_result_index + 1, count = count) }
}

fn search_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: Option<&Arc<ScriptDocument>>) {
    let t = app.tokens;
    let field_width = (ui.max_rect().width() - 2.0 * BUTTON).max(48.0);
    group(ui, field_width + 2.0 * BUTTON, |ui| {
        let hint = tl!("Search script");
        let response = crate::widgets::search_field_sized(ui, &mut app.ui.script.search, hint, vec2(field_width, 24.0), segment_corners(true, false), &t);
        app.auto.add_response("script.search", &response, hint);
        if let Some(doc) = doc {
            let query_changed =
                response.changed() || app.ui.script.search_cache_query != app.ui.script.search || app.ui.script.search_cache_item != app.ui.script.item;
            if query_changed || app.ui.script.search_cache_doc.as_ref().is_none_or(|cached| !Arc::ptr_eq(cached, doc)) {
                let query = app.ui.script.search.to_lowercase();
                app.ui.script.search_results = if query.is_empty() {
                    Vec::new()
                } else {
                    doc.lines.iter().filter(|line| line.text.to_lowercase().contains(&query)).map(|line| line.id.0).collect()
                };
                app.ui.script.search_cache_item = app.ui.script.item;
                app.ui.script.search_cache_doc = Some(Arc::clone(doc));
                app.ui.script.search_cache_query = app.ui.script.search.clone();
                if query_changed {
                    app.ui.script.search_result_index = 0;
                    if let Some(&id) = app.ui.script.search_results.first()
                        && let Some(line) = doc.lines.iter().find(|line| line.id.0 == id)
                    {
                        select_line(&mut app.ui.script, line, false);
                        app.ui.script.scroll_to_line = Some(id);
                    } else if !query.is_empty() {
                        app.ui.script.selected_lines = None;
                    }
                } else {
                    app.ui.script.search_result_index = app.ui.script.search_result_index.min(app.ui.script.search_results.len().saturating_sub(1));
                }
            }
        }
        let count = doc.map_or(0, |_| app.ui.script.search_results.len());
        let mut step = None;
        for (backwards, glyph, key, label) in
            [(true, "‹", "script.search.previous", tl!("Previous match (Shift+Enter)")), (false, "›", "script.search.next", tl!("Next match (Enter)"))]
        {
            let button = ui.add_enabled(count > 0, segment(glyph, 24.0, false, !backwards)).on_hover_text(label);
            button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, button.enabled(), format!("{glyph} {label}")));
            app.auto.add_response(key, &button, label);
            if button.clicked() {
                step = Some(backwards);
            }
        }
        if let Some(doc) = doc.filter(|_| !app.ui.script.search.is_empty()) {
            if (response.has_focus() || response.lost_focus()) && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                step = Some(ui.input(|input| input.modifiers.shift));
                response.request_focus();
            }
            if let Some(backwards) = step.filter(|_| count > 0) {
                let index = &mut app.ui.script.search_result_index;
                *index = if backwards { (*index + count - 1) % count } else { (*index + 1) % count };
                let id = app.ui.script.search_results[*index];
                if let Some(line) = doc.lines.iter().find(|line| line.id.0 == id) {
                    select_line(&mut app.ui.script, line, false);
                    app.ui.script.scroll_to_line = Some(id);
                }
            }
        }
    });
}

fn jump_label(line: &filmcraft_project::ScriptLine, scene: bool) -> Option<&str> {
    (if scene { line.scene.as_deref() } else { line.page.as_deref() }).map(str::trim).filter(|label| !label.is_empty())
}

#[derive(Clone)]
struct JumpWidths {
    document: std::sync::Weak<ScriptDocument>,
    font: egui::FontId,
    pixels_per_point: f32,
    labels: [f32; 2],
}

/// The menus list only the active script's labels, including temporary edits in Help.
fn jump_label_widths(ui: &egui::Ui, doc: &Arc<ScriptDocument>) -> [f32; 2] {
    let cache_id = ui.scope_id().with("script.jumpWidths");
    let document = Arc::downgrade(doc);
    let font = egui::TextStyle::Body.resolve(ui.style());
    let pixels_per_point = ui.pixels_per_point();
    if let Some(cache) = ui.data(|data| data.get_temp::<JumpWidths>(cache_id))
        && cache.document.ptr_eq(&document)
        && cache.font == font
        && cache.pixels_per_point == pixels_per_point
    {
        return cache.labels;
    }
    let mut values = [std::collections::HashSet::from(["—"]), std::collections::HashSet::from(["—"])];
    for row in &doc.lines {
        for (labels, scene) in values.iter_mut().zip([true, false]) {
            if let Some(value) = jump_label(row, scene) {
                labels.insert(value);
            }
        }
    }
    let labels = ui.fonts_mut(|fonts| {
        values.map(|values| {
            values.into_iter().map(|value| fonts.layout_no_wrap(value.to_owned(), font.clone(), egui::Color32::WHITE).size().x).fold(0.0, f32::max)
        })
    });
    ui.data_mut(|data| data.insert_temp(cache_id, JumpWidths { document, font, pixels_per_point, labels }));
    labels
}

/// Pin the joined settings and help buttons to the top-right of the toolbar.
fn settings_and_help(app: &mut FilmcraftApp, ui: &mut egui::Ui, bounds: Rect, panel_width: f32) {
    let t = app.tokens;
    let width = BUTTON;
    let mut tools = toolbar_cell(ui, "settingsAndHelp", bounds);
    group(&mut tools, 2.0 * width, |ui| {
        let settings_label = tl!("Lined Script Display Settings");
        let button = segment("", width, true, false);
        let (settings, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
            ui.label(settings_label);
            let mut font_size = super::layout::script_font(&app.ui.script).size;
            let size = ui.add(egui::Slider::new(&mut font_size, 10.0..=24.0).text(tl!("Text size")).suffix(" pt"));
            app.auto.add("script.settings.textSize", size.rect, "Lined Script text size");
            if size.changed() {
                app.ui.script.font_size = Some(font_size);
            }
            let mut spacing = app.ui.script.row_spacing();
            let label = tl!("Row spacing");
            let rows = ui.add(egui::Slider::new(&mut spacing, 0..=super::MAX_ROW_SPACING).text(label).suffix(" pt"));
            app.auto.add_response("script.settings.rowSpacing", &rows, label);
            if rows.changed() {
                app.ui.script.row_spacing = Some(spacing);
            }
            let mut thumb_w = thumbnail_width(&app.ui.script);
            let thumb_size = ui.add(egui::Slider::new(&mut thumb_w, MIN_THUMB_W..=MAX_THUMB_W).text(tl!("Thumbnail size")).suffix(" pt"));
            app.auto.add("script.settings.thumbnailSize", thumb_size.rect, "Thumbnail width; picture keeps a 16:9 aspect ratio");
            if thumb_size.changed() {
                app.ui.script.thumbnail_width = Some(thumb_w.round());
            }
            let mut candle_width = app.ui.script.candle_stroke_width();
            let label = tl!("Candle width");
            let candle_size = ui.add(egui::Slider::new(&mut candle_width, super::MIN_CANDLE_W..=super::MAX_CANDLE_W).step_by(1.0).text(label).suffix(" pt"));
            app.auto.add_response("script.settings.candleWidth", &candle_size, label);
            if candle_size.changed() {
                app.ui.script.candle_width = Some(candle_width);
            }
            let mut distance = app.ui.script.candle_distance();
            let label = tl!("Candle distance");
            let response = ui
                .add(egui::Slider::new(&mut distance, super::CANDLE_DISTANCE).text(label).suffix(" pt"))
                .on_hover_text(tl!("Space between the outer edges of script marks on adjacent takes."));
            app.auto.add_response("script.settings.candleDistance", &response, label);
            if response.changed() {
                app.ui.script.candle_distance = Some(distance);
            }
            let mut preroll = app.session.prefs.playback.lined_script_preroll_seconds;
            let label = tl!("Pre-Roll Playback");
            let lead = ui
                .add(egui::Slider::new(&mut preroll, 0.0..=5.0).step_by(0.1).fixed_decimals(1).text(label).suffix(" s"))
                .on_hover_text(tl!("Cue Source this many seconds before a script mark or candle row."));
            app.auto.add_response("script.settings.preroll", &lead, label);
            if lead.changed() {
                super::command(app, "prefs.set", json!({"key":"playback.linedScriptPrerollSeconds","value":preroll}));
            }
            let margins = super::layout::Margins::new(app, ui, panel_width);
            let mut left_margin = margins.left;
            let margin = ui.add(
                egui::DragValue::new(&mut left_margin)
                    .range(margins.left_range.min..=margins.left_range.max)
                    .suffix(" pt")
                    .prefix(format!("{} ", tl!("Left margin"))),
            );
            app.auto.add("script.settings.leftMargin", margin.rect, "Lined Script left margin");
            if margin.changed() {
                app.ui.script.text_inset = Some(left_margin);
            }
            let mut wrap_margin = margins.right;
            let wrap = ui.add(
                egui::DragValue::new(&mut wrap_margin)
                    .range(margins.right_range.min..=margins.right_range.max)
                    .suffix(" pt")
                    .prefix(format!("{} ", tl!("Wrap margin"))),
            );
            app.auto.add("script.settings.wrapMargin", wrap.rect, "Lined Script wrap margin");
            if wrap.changed() {
                app.ui.script.text_column_width = Some(wrap_margin);
            }
            let label = tl!("Keep setup thumbnails visible while scrolling");
            let pin = ui.checkbox(&mut app.ui.script.keep_thumbnails_visible, label);
            app.auto.add_response("script.settings.keepThumbnailsVisible", &pin, label);
            let mut row_colors = app.ui.script.show_row_colors.unwrap_or(true);
            let stripes = ui.checkbox(&mut row_colors, tl!("Show row colors"));
            app.auto.add("script.settings.rowColors", stripes.rect, "Show row colors");
            if stripes.changed() {
                app.ui.script.show_row_colors = Some(row_colors);
            }
            let mut line_numbers = app.ui.script.show_line_numbers.unwrap_or(true);
            let numbers = ui.checkbox(&mut line_numbers, tl!("Show line numbers"));
            app.auto.add("script.settings.lineNumbers", numbers.rect, "Show line numbers");
            if numbers.changed() {
                app.ui.script.show_line_numbers = Some(line_numbers);
            }
            let label = tl!("Show page controls");
            let controls = ui.checkbox(&mut app.ui.script.show_page_controls, label);
            app.auto.add_response("script.settings.showPageControls", &controls, label);
            let name = tl!("Hide page numbers in the right margin");
            let pages = ui.checkbox(&mut app.ui.script.hide_page_numbers, name);
            app.auto.add_response("script.settings.hidePageNumbers", &pages, name);
        });
        let settings = settings.on_hover_text(settings_label);
        let icon_rect = Rect::from_center_size(settings.rect.center(), vec2(14.0, 14.0));
        crate::icons::paint(ui.painter(), icon_rect, crate::icons::Icon::Wrench, t.text_dim);
        app.auto.add_response("script.settings", &settings, settings_label);
        let help_label = tl!("Lined Script help");
        let help = ui.add(segment("?", width, false, true)).on_hover_text(help_label);
        help.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, help.enabled(), format!("? {help_label}")));
        app.auto.add_response("script.help", &help, help_label);
        let help_width = (ui.ctx().content_rect().width() - 32.0).clamp(1.0, 640.0);
        let help_height = (ui.ctx().content_rect().height() - 120.0).max(1.0);
        egui::Popup::menu(&help).width(help_width).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_width(help_width);
            egui::ScrollArea::vertical().id_salt("script.help.scroll").max_height(help_height).show(ui, |ui| {
                let name = tl!("Show Help script");
                let show = ui.button(name);
                app.auto.add_response("script.help.showScript", &show, name);
                if show.clicked() {
                    super::tabs::activate(app, None);
                    ui.close();
                }
                guide_contents(app, ui, "script.help.guide");
            });
        });
    });
}

fn segment_corners(left: bool, right: bool) -> egui::CornerRadius {
    let l = if left { 3 } else { 0 };
    let r = if right { 3 } else { 0 };
    egui::CornerRadius { nw: l, sw: l, ne: r, se: r }
}

fn segment(label: &str, width: f32, left: bool, right: bool) -> egui::Button<'_> {
    egui::Button::new(label).min_size(vec2(width, 24.0)).corner_radius(segment_corners(left, right))
}

fn group(ui: &mut egui::Ui, total_width: f32, contents: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(vec2(total_width, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        contents(ui);
    });
}

fn transport_buttons(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: Option<&ScriptDocument>) {
    let take = doc.and_then(|doc| take_by_id(doc, app.ui.script.selected_take));
    let enabled = take.is_some_and(|take| !super::recovery::needs_rebind(app, take));
    let hint = if take.is_some() { tl!("Reconnect the candle’s source first.") } else { tl!("Select a candle first.") };
    // A pass for another candle keeps running; these buttons start the selected take.
    let active = app.ui.script.screening.filter(|pass| take.is_some_and(|take| take.id.0 == pass.take()));
    group(ui, 2.0 * BUTTON, |ui| {
        for (record, id, name, tooltip) in [
            (false, "script.playTake", tl!("Play take"), tl!("Play the selected take in Source.")),
            (true, "script.recordMarks", tl!("Record script marks"), tl!("Play the take and click candle rows to time script marks.")),
        ] {
            let on = active.is_some_and(|pass| pass.recording == record);
            let response = ui
                .add_enabled(enabled, segment("", BUTTON, !record, record).selected(on))
                .on_hover_text(if on { tl!("Stop take playback") } else { tooltip })
                .on_disabled_hover_text(hint);
            response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, on, name));
            app.auto.add_response(id, &response, name);
            let center = response.rect.center();
            let ink = if enabled { app.tokens.text } else { app.tokens.text_dim };
            if on {
                ui.painter().rect_filled(Rect::from_center_size(center, vec2(9.0, 9.0)), 1.0, ink);
            } else if record {
                ui.painter().circle_filled(center, 5.0, if enabled { app.tokens.danger } else { ink });
            } else {
                crate::icons::paint(ui.painter(), Rect::from_center_size(center, vec2(16.0, 16.0)), crate::icons::Icon::Play, ink);
            }
            if response.clicked()
                && let Err(error) = crate::menus::invoke_command(app, ui.ctx(), id, json!({}))
            {
                app.ui.status = error;
            }
        }
    });
}

fn annotation_buttons(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: Option<&ScriptDocument>, actions: &mut Vec<Action>) {
    let t = app.tokens;
    let width = BUTTON;
    group(ui, 3.0 * width, |ui| {
        let button = |left, right| segment(" ", width, left, right).stroke(Stroke::new(1.0, t.separator));
        let take = doc.and_then(|doc| take_by_id(doc, app.ui.script.selected_take));
        let ids = doc.zip(take).map_or_else(Vec::new, |(doc, take)| selected_take_lines(doc, &app.ui.script, take));
        let other_pass = app.ui.script.screening.is_some_and(|pass| take.is_some_and(|take| take.id.0 != pass.take()));
        let can_mark = !other_pass
            && take.is_some_and(|take| take.source.is_some())
            && doc.and_then(|doc| current_line(doc, &app.ui.script)).is_some_and(|line| ids.contains(&line.id));
        let label = tl!("Add script mark");
        let mark_hint = if other_pass {
            tl!("Stop the running take before marking another candle.")
        } else if take.is_some_and(|take| take.source.is_none()) {
            tl!("Drag the source clip from Project onto this candle to reconnect it.")
        } else {
            tl!("Click a candle on the row where you want to add a script mark.")
        };
        let mark = crate::widgets::accessible_name(ui.add_enabled(can_mark, button(true, false)), label)
            .on_hover_text(tl!("Add a mark at the Source playhead; cues the selected candle's source if needed"))
            .on_disabled_hover_text(mark_hint);
        app.auto.add_response("script.mark.add", &mark, label);
        let icon_color = if can_mark { t.text } else { t.text_dim };
        crate::icons::paint_script_mark(ui.painter(), mark.rect.center(), 5.5, 1.5, icon_color);
        if mark.clicked() {
            actions.push(Action::AddMarkAtSelection);
        }
        let all_offscreen = !ids.is_empty() && take.is_some_and(|take| ids.iter().all(|id| take.offscreen_lines.contains(id)));
        let label = tl!("Mark offscreen");
        let offscreen = crate::widgets::accessible_name(ui.add_enabled(!ids.is_empty(), button(false, false).selected(all_offscreen)), label)
            .on_hover_text(tl!("Mark or clear the selected candle rows as off-screen"))
            .on_disabled_hover_text(tl!("Click a candle on the row to mark offscreen. Shift-click the same candle to select a range."));
        app.auto.add_response("script.offscreen.toggle", &offscreen, label);
        let center = offscreen.rect.center();
        ui.painter().add(egui::Shape::line(
            vec![center + vec2(0.0, -6.0), center + vec2(-3.0, -3.0), center + vec2(3.0, 0.0), center + vec2(-3.0, 3.0), center + vec2(0.0, 6.0)],
            Stroke::new(2.5, if ids.is_empty() { t.text_dim } else { t.text }),
        ));
        if offscreen.clicked() {
            actions.push(Action::ToggleOffscreenSelection);
        }
        let paint_color = app.ui.script.paint_color.unwrap_or(super::DEFAULT_SWATCH);
        let sample = script_color(app, paint_color);
        let paint = ui
            .add(button(false, true).fill(sample))
            .on_hover_text(tl!("Set selected candle rows to the current color; right-click or press Shift+F10 for palette"));
        app.auto.add_response("script.color.apply", &paint, &tlf!("Color candle: {color}", color = crate::i18n::t(paint_color.name())));
        let corner = paint.rect.right_bottom() - vec2(3.0, 3.0);
        ui.painter().add(egui::Shape::convex_polygon(
            vec![corner - vec2(6.0, 0.0), corner - vec2(0.0, 6.0), corner],
            if sample.intensity() > 0.5 { egui::Color32::BLACK } else { egui::Color32::WHITE },
            Stroke::NONE,
        ));
        let popup = egui::Popup::context_menu(&paint).at_position(paint.rect.left_bottom());
        let popup = if paint.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::F10)) {
            popup.open_memory(egui::SetOpenCommand::Bool(true))
        } else {
            popup
        };
        popup.show(|ui| {
            ui.label(tl!("Candle color"));
            for colors in ScriptColor::ALL.chunks(9) {
                ui.horizontal(|ui| {
                    for &color in colors {
                        let response = ui
                            .add(egui::Button::new("  ").fill(script_color(app, color)).min_size(vec2(24.0, 21.0)))
                            .on_hover_text(crate::i18n::t(color.name()));
                        app.auto.add_response(&format!("script.color.{}", color.name().to_lowercase()), &response, crate::i18n::t(color.name()));
                        if response.clicked() {
                            app.ui.script.paint_color = Some(color);
                            ui.close();
                        }
                    }
                });
            }
        });
        if paint.clicked() && !ids.is_empty() {
            actions.push(Action::ApplyCandleColor);
        }
    });
}

/// The selected take's keyboard coverage commands stay active without a second toolbar row.
pub(super) fn coverage_hotkeys(app: &mut FilmcraftApp, ui: &egui::Ui, doc: &ScriptDocument, actions: &mut Vec<Action>) {
    if app.ui.focused == PanelKind::Script
        && !ui.ctx().text_edit_focused()
        && let Some(take) = take_by_id(doc, app.ui.script.selected_take)
    {
        let move_key = ui.input(|input| {
            input.events.iter().find_map(|event| {
                let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { return None };
                if modifiers.alt && !modifiers.command && !modifiers.ctrl {
                    match key {
                        egui::Key::ArrowUp => Some((!modifiers.shift, -1_i32)),
                        egui::Key::ArrowDown => Some((!modifiers.shift, 1_i32)),
                        _ => None,
                    }
                } else {
                    None
                }
            })
        });
        if let Some((top, delta)) = move_key {
            let start = doc.lines.iter().position(|line| line.id == take.start_line);
            let end = doc.lines.iter().position(|line| line.id == take.end_line);
            if let (Some(start), Some(end)) = (start, end) {
                let idx = if top { start } else { end };
                let next = if delta < 0 { idx.checked_sub(1) } else { idx.checked_add(1) };
                if let Some(line) = next.filter(|n| *n < doc.lines.len() && if top { *n <= end } else { *n >= start }).and_then(|n| doc.lines.get(n)) {
                    actions.push(Action::Command(
                        "script.setCoverage",
                        json!({"item": app.ui.script.item, "take": take.id.0,
                        "startLine": if top { line.id.0 } else { take.start_line.0 },
                        "endLine": if top { take.end_line.0 } else { line.id.0 }}),
                    ));
                }
            }
        }
    }
}
