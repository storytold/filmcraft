//! Shared row measurements and candle geometry; painting and hit targets use the same coordinates.

use egui::Align2;
use filmcraft_project::{ScriptElement, ScriptLine};

use super::{
    Arc, DEFAULT_LINE_H, DEFAULT_THUMB_W, FilmcraftApp, HashMap, MAX_THUMB_W, MAX_VISUAL_LINES, MIN_THUMB_W, Rect, SCRIPT_FONT_SIZE, ScriptDocument,
    ScriptTake, ScriptUi, TAKE_HEADER_H, THUMB_CHIN_H, Tokens,
};

impl ScriptUi {
    /// Total extra height per logical row, split evenly above and below the text.
    pub(super) fn row_spacing(&self) -> u8 {
        self.row_spacing.unwrap_or(if self.practicing { 2 } else { 4 }).min(super::MAX_ROW_SPACING)
    }

    pub(super) fn candle_stroke_width(&self) -> f32 {
        self.candle_width.unwrap_or(super::DEFAULT_CANDLE_W).clamp(super::MIN_CANDLE_W, super::MAX_CANDLE_W)
    }

    pub(super) fn script_mark_gap(&self) -> f32 {
        // Put the flat edges halfway into the 1 pt outline so rounding can't expose the background.
        self.candle_stroke_width() + 1.0
    }

    pub(super) fn script_mark_radius(&self) -> f32 {
        let width = self.candle_stroke_width();
        if width <= super::DEFAULT_CANDLE_W {
            egui::remap_clamp(width, super::MIN_CANDLE_W..=super::DEFAULT_CANDLE_W, 4.5..=5.5)
        } else {
            // The widest candle uses four sevenths of the growth from the default mark to a full row.
            let max_radius = egui::lerp(5.5..=self.single_row_height * 0.5, 4.0 / 7.0);
            egui::remap_clamp(width, super::DEFAULT_CANDLE_W..=super::MAX_CANDLE_W, 5.5..=max_radius)
        }
    }

    pub(super) fn candle_distance(&self) -> u8 {
        let range = super::CANDLE_DISTANCE;
        self.candle_distance.unwrap_or(3).clamp(*range.start(), *range.end())
    }

    pub(super) fn take_column_width(&self) -> f32 {
        self.script_mark_gap() + 2.0 * self.script_mark_radius() + f32::from(self.candle_distance())
    }
}

pub(super) fn thumbnail_width(state: &ScriptUi) -> f32 {
    state.thumbnail_width.unwrap_or(DEFAULT_THUMB_W).clamp(MIN_THUMB_W, MAX_THUMB_W)
}

pub(super) fn thumbnail_height(width: f32) -> f32 {
    width * 9.0 / 16.0 + THUMB_CHIN_H
}

pub(super) fn script_font(state: &ScriptUi) -> egui::FontId {
    Tokens::ui(state.font_size.unwrap_or(SCRIPT_FONT_SIZE).clamp(10.0, 24.0))
}

pub(super) const ROW_NUMBER_INSET: f32 = 6.0;
pub(super) const SCENE_TRAILING_GAP: f32 = 5.0;

pub(super) fn scene_font() -> egui::FontId {
    Tokens::ui(11.0)
}

#[derive(Clone)]
struct SceneWidth {
    document: std::sync::Weak<ScriptDocument>,
    pixel_scale: f32,
    width: f32,
}

fn widest_scene(ui: &egui::Ui, doc: &Arc<ScriptDocument>) -> f32 {
    let key = egui::Id::unique("lined-script.canvas.scene-width");
    let document = Arc::downgrade(doc);
    let pixel_scale = ui.ctx().pixels_per_point();
    if let Some(cached) = ui.data(|data| data.get_temp::<SceneWidth>(key))
        && cached.document.ptr_eq(&document)
        && cached.pixel_scale == pixel_scale
    {
        return cached.width;
    }
    let width = ui.fonts_mut(|fonts| {
        doc.lines
            .iter()
            .filter_map(|line| line.scene.as_deref())
            .map(|scene| fonts.layout_no_wrap(scene.trim().to_owned(), scene_font(), egui::Color32::WHITE).size().x.ceil())
            .fold(0.0, f32::max)
    });
    ui.data_mut(|data| data.insert_temp(key, SceneWidth { document, pixel_scale, width }));
    width
}

const LABEL_GUTTER: f32 = 54.0;
const MAX_DEFAULT_WRAP_MARGIN: f32 = 424.0;
const DEFAULT_SETUP_ORIGIN: f32 = 614.0;

pub(super) struct Margins {
    pub scene_start: f32,
    pub left: f32,
    pub right: f32,
    pub setup_origin: f32,
    pub left_range: egui::Rangef,
    pub right_range: egui::Rangef,
}

impl Margins {
    pub fn new(app: &FilmcraftApp, ui: &egui::Ui, width: f32) -> Self {
        let state = &app.ui.script;
        let doc = super::document(app);
        let mut scene_start = ROW_NUMBER_INSET;
        if state.show_line_numbers.unwrap_or(true)
            && let Some(doc) = doc
        {
            let digits = doc.lines.len().max(1).ilog10() + 1;
            let digit_width = ui.fonts_mut(|fonts| ('0'..='9').map(|c| fonts.glyph_width(&Tokens::ui(10.0), c)).fold(0.0, f32::max));
            scene_start += (digits as f32 * digit_width).ceil() + 5.0;
        }
        // Fit production scene identifiers while reserving at least four fifths of the panel for the script and takes.
        let scene_width = doc.map_or(0.0, |doc| widest_scene(ui, doc)).min(width * 0.2).min(160.0);
        let min_left = LABEL_GUTTER.max(scene_start + scene_width + SCENE_TRAILING_GAP + 2.0);
        let max_right = (width - 85.0).max(100.0);
        let right_range = egui::Rangef::new(180.0_f32.max(min_left + 48.0).min(max_right), max_right);
        // Leave room for the first setup even when the canvas is narrower than the default layout.
        let setup_origin = DEFAULT_SETUP_ORIGIN.min((width - thumbnail_width(state) - 8.0).max(0.0));
        let default_right = (width * 0.70).min(MAX_DEFAULT_WRAP_MARGIN);
        let right = right_range.clamp(state.text_column_width.unwrap_or(default_right));
        let max_left = (right - 48.0).max(42.0);
        let left_range = egui::Rangef::new(min_left.min(max_left), max_left);
        let left = left_range.clamp(state.text_inset.unwrap_or(super::DEFAULT_TEXT_INSET));
        Self { scene_start, left, right, setup_origin, left_range, right_range }
    }
}

/// Return the text origin and wrap width in panel coordinates. Reserve space for text
/// before indenting narrow columns. A row without a role keeps its source indentation.
pub(super) fn row_column(element: Option<ScriptElement>, left: f32, right: f32, space: f32) -> (f32, f32) {
    let available = (right - left).max(1.0);
    let step = (10.0 * space).min((available - 48.0).max(0.0) / 2.0);
    if element == Some(ScriptElement::Character) {
        // All cues share a center twenty spaces into the dialogue column. A narrow
        // ruler brings it inward, and long names can use space back to the left ruler.
        let center = step + (20.0 * space).min((available - step) * 0.5);
        let half_width = center.min(available - center);
        return (left + center - half_width, 2.0 * half_width);
    }
    let offset = match element {
        Some(ScriptElement::Parenthetical) => 1.5 * step,
        Some(ScriptElement::Dialogue) => step,
        _ => 0.0,
    };
    (left + offset, (available - offset).max(48.0))
}

pub(super) fn row_alignment(element: Option<ScriptElement>) -> Align2 {
    match element {
        Some(ScriptElement::Character) => Align2::CENTER_TOP,
        Some(ScriptElement::Transition) => Align2::RIGHT_TOP,
        _ => Align2::LEFT_TOP,
    }
}

pub(super) fn row_galley(ui: &egui::Ui, line: &ScriptLine, font: egui::FontId, color: egui::Color32, width: f32) -> Arc<egui::Galley> {
    let alignment = row_alignment(line.element);
    if alignment != Align2::LEFT_TOP {
        let mut job = egui::text::LayoutJob::simple(line.text.clone(), font, color, width);
        job.halign = alignment.x();
        ui.painter().layout_job(job)
    } else {
        ui.painter().layout(line.text.clone(), font, color, width)
    }
}

/// Measured once per document identity and view settings; a 4 MiB script may have 50,000 rows, so only
/// visible rows are painted while their cached prefix heights keep the candles in exact alignment.
pub(super) fn row_layout(app: &mut FilmcraftApp, ui: &egui::Ui, doc: &Arc<ScriptDocument>, left_w: f32, text_inset: f32) {
    let width = left_w.round().max(1.0) as u32;
    let inset = text_inset.round().max(1.0) as u32;
    let font = script_font(&app.ui.script);
    let font_size = font.size.to_bits();
    let row_spacing = app.ui.script.row_spacing();
    let thumb_w = thumbnail_width(&app.ui.script);
    let thumb_width = thumb_w.round() as u32;
    if app.ui.script.layout_item == app.ui.script.item
        && app.ui.script.layout_doc.as_ref().is_some_and(|cached| Arc::ptr_eq(cached, doc))
        && app.ui.script.layout_width == width
        && app.ui.script.layout_inset == inset
        && app.ui.script.layout_font_size == font_size
        && app.ui.script.layout_row_spacing == row_spacing
        && app.ui.script.layout_thumbnail_width == thumb_width
        && app.ui.script.row_tops.len() == doc.lines.len().saturating_add(1)
    {
        return;
    }
    let mut tops = Vec::with_capacity(doc.lines.len().saturating_add(1));
    // A thumbnail is drawn above its anchor. Reserve extra space only if the
    // actual rows above that anchor are too short to contain it.
    let mut anchors = std::collections::HashSet::new();
    for slate in doc.slates.iter().filter(|slate| !slate.takes.is_empty()) {
        if let Some(line) = slate.thumbnail_line {
            anchors.insert(line);
        } else {
            anchors.extend(slate.takes.iter().map(|take| take.start_line));
        }
    }
    // With no setup rows, keep the same header lane as setups move between lines.
    // A script that starts with editable space can use that space for its thumbnails.
    let has_setup_rows = doc.lines.first().is_some_and(|line| line.text.is_empty());
    let spacing = f32::from(row_spacing);
    let mut total = 0.0;
    let mut first_anchor = (!has_setup_rows && !anchors.is_empty()).then_some(0.0);
    tops.push(total);
    let space = ui.fonts_mut(|fonts| fonts.glyph_width(&font, ' '));
    app.ui.script.layout_space_width = space;
    let visual_line_height = ui.painter().layout_no_wrap("Mg".to_owned(), font.clone(), app.tokens.text).size().y;
    // Preserve the default leading, and let it contract alongside smaller type.
    let min_row = visual_line_height.max(DEFAULT_LINE_H * (font.size / SCRIPT_FONT_SIZE).min(1.0)) + spacing;
    app.ui.script.single_row_height = min_row;
    let max_height = (visual_line_height * MAX_VISUAL_LINES + spacing).max(min_row);
    for line in &doc.lines {
        if first_anchor.is_none() && anchors.contains(&line.id) {
            first_anchor = Some(total);
        }
        let (_, text_w) = row_column(line.element, text_inset, left_w, space);
        // Measure the rendered font instead of assigning a fixed row height.
        // The cap also scales with the font, preserving up to 12 visible lines.
        let galley = row_galley(ui, line, font.clone(), app.tokens.text, text_w);
        let height = (galley.size().y + spacing).clamp(min_row, max_height);
        total += height;
        tops.push(total);
    }
    if let Some(anchor_y) = first_anchor {
        let extra = thumbnail_height(thumb_w) + TAKE_HEADER_H + 10.0 - anchor_y;
        if extra > 0.0 {
            for top in &mut tops {
                *top += extra;
            }
        }
    }
    app.ui.script.row_tops = tops;
    app.ui.script.layout_item = app.ui.script.item;
    app.ui.script.layout_doc = Some(Arc::clone(doc));
    app.ui.script.layout_width = width;
    app.ui.script.layout_inset = inset;
    app.ui.script.layout_font_size = font_size;
    app.ui.script.layout_row_spacing = row_spacing;
    app.ui.script.layout_thumbnail_width = thumb_width;
}

pub(super) fn first_visible(tops: &[f32], y: f32) -> usize {
    tops.partition_point(|top| *top <= y).saturating_sub(1)
}

/// The inclusive visible coverage, including a live endpoint-drag preview.
pub(super) fn coverage_rows(state: &ScriptUi, take: &ScriptTake, indices: &HashMap<u64, usize>) -> Option<(usize, usize)> {
    let (&start, &end) = indices.get(&take.start_line.0).zip(indices.get(&take.end_line.0))?;
    Some(match (state.drag_endpoint, state.drag_target) {
        (Some((id, true)), Some(target)) if id == take.id.0 => (target.min(end), end),
        (Some((id, false)), Some(target)) if id == take.id.0 => (start, target.max(start)),
        _ => (start, end),
    })
}

pub(super) fn candle_row_bounds(row: Rect) -> (f32, f32) {
    (row.top(), row.bottom())
}
