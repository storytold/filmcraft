//! Lined Script panel. The document is project data; this file keeps only view state.
//! Rows, take coverage and script marks share one vertical scroll coordinate.

use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use filmcraft_project::{ItemId, ItemKind, ScriptColor, ScriptDocument, ScriptLine, ScriptTake};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::native_dialogs::FileDialog;
use crate::theme::Tokens;

const MAX_ROW_SPACING: u8 = 12;
const DEFAULT_LINE_H: f32 = 16.0;
const MAX_VISUAL_LINES: f32 = 12.0;
const SCRIPT_FONT_SIZE: f32 = 12.5;
const DEFAULT_CANDLE_W: f32 = 5.0;
const DEFAULT_SWATCH: ScriptColor = ScriptColor::Green;
const MIN_CANDLE_W: f32 = 2.0;
const MAX_CANDLE_W: f32 = 12.0;
const CANDLE_DISTANCE: std::ops::RangeInclusive<u8> = 2..=10;
const DEFAULT_THUMB_W: f32 = 96.0;
const MIN_THUMB_W: f32 = 64.0;
const MAX_THUMB_W: f32 = 192.0;
const THUMB_CHIN_H: f32 = 16.0;
const TAKE_NUMBER_H: f32 = 15.0;
const TAKE_HEADER_H: f32 = TAKE_NUMBER_H + 2.0;
const CANDLE_CAP_H: f32 = 4.0;
const SLATE_GAP: f32 = 14.0;
const IMPORT_LEADING_LINES: &str = "\n\n\n\n\n";
const DEFAULT_TEXT_INSET: f32 = 64.0;
const REBIND_WARNING: &str = "replacement is not identity-confirmed as the same footage;";
const REBIND_SPAN_WARNING: &str = "replacement source span excludes existing marks;";

mod canvas;
mod layout;
mod practice;
mod recovery;
use practice::document;
pub(crate) use practice::{Practice, close_example, example_monitor, example_visible, execute, history_enabled, with_example_monitor};
mod playback;
mod selection;
pub(crate) use playback::{active_screening, toggle_screening};
mod tabs;
pub(crate) use tabs::activate as activate_tab;
mod toolbar;

use layout::{candle_row_bounds, coverage_rows, first_visible, row_layout, thumbnail_height, thumbnail_width};
use selection::{current_line, select_line, selected_range, take_by_id};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScriptUi {
    pub item: Option<u64>,
    tabs: Vec<tabs::ScriptTab>,
    #[serde(skip)]
    practicing: bool,
    #[serde(skip)]
    project: Option<Arc<()>>,
    #[serde(skip)]
    pub(crate) text_paste_revision: Option<u64>,
    /// Two stable line IDs, inclusive; order records the anchor and extension direction.
    pub selected_lines: Option<(u64, u64)>,
    pub selected_slate: Option<u64>,
    pub selected_take: Option<u64>,
    pub selected_mark: Option<u64>,
    #[serde(skip)]
    screening: Option<playback::Screening>,
    /// Thumbnail selection is distinct from its display take for delete routing.
    pub selected_thumbnail: Option<u64>,
    #[serde(skip)]
    drag_take_number: Option<u64>,
    #[serde(skip)]
    preview_focus: Option<(egui::Id, u64, u64)>,
    #[serde(skip)]
    thumbnail_shuttle_at: f64,
    #[serde(skip)]
    thumbnail_shuttle_count: u32,
    #[serde(skip)]
    thumbnail_shuttle_direction: i8,
    #[serde(skip)]
    thumbnail_shuttle_take: Option<u64>,
    #[serde(skip)]
    pub selected_section_slates: Vec<u64>,
    #[serde(skip)]
    pub section_clipboard: Option<Value>,
    #[serde(skip)]
    lasso_start: Option<egui::Pos2>,
    #[serde(skip)]
    lasso_end: Option<egui::Pos2>,
    pub paint_color: Option<ScriptColor>,
    pub edit_mode: bool,
    pub edit_line: Option<u64>,
    pub edit_text: String,
    #[serde(skip)]
    pub edit_caret: Option<usize>,
    pub label_line: Option<u64>,
    pub scene_text: String,
    pub page_text: String,
    #[serde(skip)]
    pub label_focus: Option<u8>,
    #[serde(skip)]
    pub edit_scene: Option<u64>,
    #[serde(skip)]
    pub edit_page: Option<u64>,
    #[serde(skip)]
    pub drag_endpoint: Option<(u64, bool)>,
    #[serde(skip)]
    pub drag_mark: Option<(u64, u64)>,
    #[serde(skip)]
    pub drag_mark_target: Option<usize>,
    #[serde(skip)]
    pub drag_target: Option<usize>,
    #[serde(skip)]
    pub drag_slate: Option<u64>,
    #[serde(skip)]
    pub drag_slate_target: Option<usize>,
    #[serde(skip)]
    pub drag_slate_group: bool,
    #[serde(skip)]
    drag_slate_delta: egui::Vec2,
    #[serde(skip)]
    drag_slate_grab_y: f32,
    #[serde(skip)]
    drag_slate_origin_x: f32,
    /// Script view margins in panel points. They affect wrapping, not stored line text.
    pub text_column_width: Option<f32>,
    pub text_inset: Option<f32>,
    pub font_size: Option<f32>,
    pub row_spacing: Option<u8>,
    pub thumbnail_width: Option<f32>,
    pub candle_width: Option<f32>,
    pub candle_distance: Option<u8>,
    pub show_row_colors: Option<bool>,
    pub show_line_numbers: Option<bool>,
    pub hide_page_numbers: bool,
    pub show_page_controls: bool,
    pub keep_thumbnails_visible: bool,
    pub search: String,
    #[serde(skip)]
    search_results: Vec<u64>,
    #[serde(skip)]
    search_result_index: usize,
    #[serde(skip)]
    search_cache_item: Option<u64>,
    #[serde(skip)]
    search_cache_doc: Option<Arc<ScriptDocument>>,
    #[serde(skip)]
    search_cache_query: String,
    /// Only the take columns move horizontally; script text stays in view.
    pub take_scroll: f32,
    pub pending_rebind: Option<(u64, u64)>,
    /// Source selected by Project ▸ Find in Lined Script; a chooser is shown for multiple matches.
    pub find_source: Option<u64>,
    /// Request to bring this logical line into the viewport on the next frame.
    #[serde(skip)]
    pub scroll_to_line: Option<u64>,
    #[serde(skip)]
    layout_item: Option<u64>,
    #[serde(skip)]
    layout_doc: Option<Arc<ScriptDocument>>,
    #[serde(skip)]
    layout_width: u32,
    #[serde(skip)]
    layout_inset: u32,
    #[serde(skip)]
    layout_font_size: u32,
    #[serde(skip)]
    layout_row_spacing: u8,
    #[serde(skip)]
    single_row_height: f32,
    #[serde(skip)]
    layout_thumbnail_width: u32,
    #[serde(skip)]
    row_tops: Vec<f32>,
    #[serde(skip)]
    layout_space_width: f32,
}

#[derive(Clone, Debug)]
enum Action {
    Command(&'static str, Value),
    Create,
    Import,
    FindInProject(ItemId),
    Rebind { take: u64, source: u64 },
    CueMark { take: u64, mark: u64, focus_source: bool },
    CueLine { take: u64, line: u64 },
    CueThumbnail { source: ItemId, time: Option<Tick> },
    SplitLine { line: u64, text: String, at: usize },
    MergeWithPrevious { line: u64, text: String },
    PasteText { line: u64, text: String, start: usize, end: usize },
    AddMarkAtSelection,
    ToggleOffscreenSelection,
    ApplyCandleColor,
    FinishSlateDrag,
}

pub(crate) fn add_mark_at_selection(app: &mut FilmcraftApp) -> Result<Value, String> {
    let item = app.ui.script.item;
    let doc = document(app).ok_or("open a script first")?;
    let take = take_by_id(doc, app.ui.script.selected_take).ok_or("select a candle first")?;
    let line = current_line(doc, &app.ui.script).ok_or("select a script line first")?;
    let in_candle = doc
        .line_range(take.start_line, take.end_line)
        .is_some_and(|(start, end)| doc.line_index(line.id).is_some_and(|current| (start..=end).contains(&current)));
    if !in_candle {
        return Err("select a line within the candle".into());
    }
    let source = take.source.ok_or("reattach this candle's source first")?;
    let pass = active_screening(app);
    // A running pass owns the Source playhead; marking another candle would take that frame or swap the clip.
    if pass.is_some_and(|pass| pass.take() != take.id.0) {
        return Err(tl!("Stop the running take before marking another candle.").into());
    }
    let recording = pass.is_some_and(|pass| pass.records(take.id.0));
    let selected_mark = if recording {
        take.marks.iter().find(|mark| mark.line == line.id).map(|mark| mark.id.0)
    } else {
        app.ui.script.selected_mark.filter(|id| take.marks.iter().any(|mark| mark.id.0 == *id && mark.line == line.id))
    };
    let take_id = take.id.0;
    let line_id = line.id.0;
    if !recording {
        playback::open_take_source(app, source)?;
    }
    let time = practice::visible_source(app).session.state.source_playhead.0;
    let (command, params) = if let Some(mark) = selected_mark {
        ("script.setMarkTime", json!({"item":item,"take":take_id,"mark":mark,"sourceTime":time}))
    } else {
        ("script.addMark", json!({"item":item,"take":take_id,"line":line_id,"sourceTime":time}))
    };
    execute(app, command, params)
}

pub(crate) fn delete_selection(app: &mut FilmcraftApp) -> Result<Value, String> {
    let item = app.ui.script.item;
    let (command, params) = if let (Some(take), Some(mark)) = (app.ui.script.selected_take, app.ui.script.selected_mark) {
        ("script.deleteMark", json!({"item":item,"take":take,"mark":mark}))
    } else if let Some(slate) = app.ui.script.selected_thumbnail.filter(|slate| Some(*slate) == app.ui.script.selected_slate) {
        ("script.deleteSlate", json!({"item":item,"slate":slate}))
    } else if let Some(take) = app.ui.script.selected_take {
        ("script.deleteTake", json!({"item":item,"take":take}))
    } else {
        return Ok(Value::Null);
    };
    let result = execute(app, command, params)?;
    app.ui.script.clear_object_selection();
    Ok(result)
}

pub(crate) fn toggle_offscreen_selection(app: &mut FilmcraftApp) -> Result<Value, String> {
    let item = app.ui.script.item;
    let doc = document(app).ok_or("open a script first")?;
    let take = take_by_id(doc, app.ui.script.selected_take).ok_or("select a candle first")?;
    let ids = selected_take_lines(doc, &app.ui.script, take);
    if ids.is_empty() {
        return Err("select candle rows first".into());
    }
    let mut updated = take.offscreen_lines.clone();
    if ids.iter().all(|id| updated.contains(id)) {
        updated.retain(|id| !ids.contains(id));
    } else {
        for id in ids {
            if !updated.contains(&id) {
                updated.push(id);
            }
        }
    }
    execute(app, "script.setTakeStyle", json!({"item":item,"take":take.id.0,"offscreenLines":updated.iter().map(|id|id.0).collect::<Vec<_>>()}))
}

pub(crate) fn apply_candle_color(app: &mut FilmcraftApp) -> Result<Value, String> {
    let doc = document(app).ok_or(tl!("Open a lined script first."))?;
    let take = take_by_id(doc, app.ui.script.selected_take).ok_or(tl!("Select the candle rows to color."))?;
    let rows = selected_take_lines(doc, &app.ui.script, take);
    if rows.is_empty() {
        return Err(tl!("Select the candle rows to color.").into());
    }

    let color = app.ui.script.paint_color.unwrap_or(DEFAULT_SWATCH);
    let selected: std::collections::HashSet<_> = rows.iter().copied().collect();
    let mut updated = take.line_colors.clone();
    updated.retain(|entry| !selected.contains(&entry.line));
    if color != take.color {
        updated.extend(rows.into_iter().map(|line| filmcraft_project::ScriptLineColor { line, color }));
    }
    execute(app, "script.setTakeStyle", json!({"item":app.ui.script.item, "take":take.id, "lineColors":updated}))
}

/// A focused take owns horizontal arrows before the application-wide playhead shortcuts.
pub(crate) fn preview_arrow_keys(app: &mut FilmcraftApp, ctx: &egui::Context) -> bool {
    let Some((id, slate, take)) = app.ui.script.preview_focus else { return false };
    if !ctx.memory(|m| m.has_focus(id)) || egui::Popup::is_any_open(ctx) {
        return false;
    }
    let mut presses = Vec::new();
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            if let egui::Event::Key { key, pressed: true, repeat, modifiers, .. } = event
                && modifiers.is_none()
                && matches!(key, egui::Key::ArrowLeft | egui::Key::ArrowRight)
            {
                presses.push((if *key == egui::Key::ArrowLeft { -1 } else { 1 }, *repeat));
                return false;
            }
            true
        })
    });
    for (direction, repeat) in presses {
        app.ui.script.clear_object_selection();
        app.ui.script.selected_thumbnail = (id == egui::Id::unique(("script.thumbnail", slate))).then_some(slate);
        app.ui.script.selected_slate = Some(slate);
        app.ui.script.selected_take = Some(take);
        if let Err(error) = advance_thumbnail(app, ctx, direction, Some(repeat)) {
            app.ui.status = error;
            break;
        }
    }
    true
}

pub(crate) fn shuttle_thumbnail(app: &mut FilmcraftApp, ctx: &egui::Context, direction: i8) -> Result<Value, String> {
    advance_thumbnail(app, ctx, direction, None)
}

// Plain arrows step by frame, while the assigned shuttle commands start at a second per step.
fn advance_thumbnail(app: &mut FilmcraftApp, ctx: &egui::Context, direction: i8, arrow_repeat: Option<bool>) -> Result<Value, String> {
    let item = app.ui.script.item;
    let slate_id = app.ui.script.selected_slate.ok_or("select a thumbnail first")?;
    let doc = document(app).ok_or("open a script first")?;
    let slate = doc.slates.iter().find(|slate| slate.id.0 == slate_id).ok_or("select a thumbnail first")?;
    let take =
        slate.takes.iter().find(|take| app.ui.script.selected_take == Some(take.id.0)).or_else(|| slate.takes.first()).ok_or("thumbnail has no candles")?;
    let source = take.source.ok_or("reattach this candle's source first")?;
    let view = filmcraft_engine::clip_ops::source_view(practice::source_session(app, source), source).ok_or("linked source is unavailable")?;
    let first = take.thumbnail_time.or_else(|| doc.first_visible_mark_time(take)).unwrap_or(view.start);
    let take_id = take.id.0;
    let now = ctx.input(|input| input.time);
    let state = &mut app.ui.script;
    let repeating = arrow_repeat.unwrap_or(now - state.thumbnail_shuttle_at < 0.25);
    if repeating && state.thumbnail_shuttle_direction == direction && state.thumbnail_shuttle_take == Some(take_id) {
        state.thumbnail_shuttle_count = state.thumbnail_shuttle_count.saturating_add(1);
    } else {
        state.thumbnail_shuttle_count = 0;
    }
    state.thumbnail_shuttle_at = now;
    state.thumbnail_shuttle_direction = direction;
    state.thumbnail_shuttle_take = Some(take_id);
    let step = match (arrow_repeat, state.thumbnail_shuttle_count) {
        (Some(false), _) => view.rate.frame_duration().0,
        (Some(true), 0..=5) => view.rate.frame_duration().0.saturating_mul(5),
        (_, 0..=5) => TICKS_PER_SECOND,
        (_, 6..=17) => TICKS_PER_SECOND * 2,
        _ => TICKS_PER_SECOND * 5,
    };
    let last = (view.end - view.rate.frame_duration()).max(view.start);
    let ticks = first.0.saturating_add(i64::from(direction).saturating_mul(step));
    let target = Tick(ticks).clamp(view.start, last);
    let frame = view.rate.frame_at(Tick(target.0.saturating_add(view.rate.frame_duration().0 / 2)));
    let target = view.rate.tick_of(frame).clamp(view.start, last);
    if target == first {
        return Ok(json!({"time":target.0}));
    }
    execute(app, "script.setThumbnailTime", json!({"item":item,"take":take_id,"time":target.0}))
}

/// Clipboard actions on the script selection for Edit menu commands and shortcuts.
pub(crate) fn section_clipboard_action(app: &mut FilmcraftApp, ctx: &egui::Context, copy: bool) -> Result<Value, String> {
    if copy {
        let result = copy_paste_section(app, true)?;
        if let Some(text) = copied_plain_text(app) {
            ctx.copy_text(text);
        }
        return Ok(result);
    }
    if let Some(text) = app.hooks.clipboard_text.as_mut().and_then(|read| read()) {
        return paste_plain_text(app, &text);
    }
    if app.ui.script.section_clipboard.is_some() {
        return copy_paste_section(app, false);
    }
    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    Ok(Value::Null)
}

/// Route the ordinary Edit menu shortcuts to Script when this panel has focus.
/// Text fields keep their native clipboard handling before shortcuts reach here.
pub(crate) fn copy_paste_section(app: &mut FilmcraftApp, copy: bool) -> Result<Value, String> {
    let item = app.ui.script.item;
    if copy {
        let doc = document(app).ok_or("open a script first")?;
        let (a, b) = selected_range(doc, app.ui.script.selected_lines).ok_or("select script rows to copy")?;
        let params = json!({"item":item,"startLine":doc.lines[a].id.0,
            "endLine":doc.lines[b].id.0,"slates":app.ui.script.selected_section_slates});
        let section = execute(app, "script.copySection", params)?;
        app.ui.script.section_clipboard = Some(section);
        app.ui.status = tl!("Script section copied").into();
        Ok(Value::Null)
    } else {
        require_text_editing(app)?;
        let section = app.ui.script.section_clipboard.clone().ok_or("copy a script section first")?;
        let after = document(app).and_then(|doc| selected_range(doc, app.ui.script.selected_lines).map(|(_, b)| doc.lines[b].id.0));
        let result = execute(app, "script.pasteSection", json!({"item":item,"afterLine":after,"section":section}))?;
        if let (Some(first), Some(last)) = (result["startLine"].as_u64(), result["endLine"].as_u64()) {
            app.ui.script.selected_lines = Some((first, last));
            app.ui.script.selected_section_slates.clear();
            app.ui.script.scroll_to_line = Some(first);
        }
        Ok(result)
    }
}

/// Plain text mirrors the OS clipboard representation of a copied Script section.
pub(crate) fn copied_plain_text(app: &FilmcraftApp) -> Option<String> {
    let rows = app.ui.script.section_clipboard.as_ref()?.get("lines")?.as_array()?;
    let text: Option<Vec<_>> = rows.iter().map(|line| line.get("text")?.as_str()).collect();
    Some(text?.join("\n"))
}

fn require_text_editing(app: &FilmcraftApp) -> Result<(), String> {
    if app.ui.script.edit_mode { Ok(()) } else { Err(tl!("Turn on Edit to paste script text.").into()) }
}

pub(crate) fn paste_plain_text(app: &mut FilmcraftApp, text: &str) -> Result<Value, String> {
    if text.len() > ScriptDocument::MAX_TEXT_BYTES {
        return Err(tl!("Pasted text exceeds the 4 MiB limit.").into());
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    if copied_plain_text(app).as_deref() == Some(text) && document(app).is_some() {
        return copy_paste_section(app, false);
    }
    let result = if let Some(doc) = document(app) {
        require_text_editing(app)?;
        let item = app.ui.script.item;
        let after = selected_range(doc, app.ui.script.selected_lines).map(|(_, last)| doc.lines[last].id.0);
        execute(app, "script.pasteText", json!({"item":item,"text":text,"afterLine":after}))?
    } else {
        let result = execute(app, "script.importText", json!({"name":tl!("Untitled Script"),"text":text.replace("\r\n", "\n").replace('\r', "\n")}))?;
        activate_tab(app, result["item"].as_u64());
        result
    };
    app.ui.script.clear_object_selection();
    if let (Some(first), Some(last)) = (result["startLine"].as_u64(), result["endLine"].as_u64()) {
        app.ui.script.selected_lines = Some((first, last));
        app.ui.script.scroll_to_line = Some(first);
    }
    Ok(result)
}

/// Finish Script fields before another panel/tab can hide them. Plain canvas clicks
/// do not necessarily focus a new egui widget, so explicitly release the old field.
pub(crate) fn finish_edit_on_click_away(app: &mut FilmcraftApp, ctx: &egui::Context) {
    // Opening an editor and giving it keyboard focus are separate egui events.
    // The editor must also close if it never received focus or already lost it.
    let editor = app
        .ui
        .script
        .edit_line
        .map(|line| format!("script.line.{line}.edit"))
        .or_else(|| app.ui.script.edit_scene.map(|line| format!("script.scene.{line}.edit")))
        .or_else(|| app.ui.script.edit_page.map(|line| format!("script.page.{line}.edit")));
    let id = editor
        .as_deref()
        .and_then(|editor| app.auto.find(editor))
        .and_then(|element| element.response_id)
        .or_else(|| (app.ui.focused == PanelKind::Script && ctx.text_edit_focused()).then(|| ctx.memory(|memory| memory.focused())).flatten());
    let Some(id) = id else { return };
    let Some(response) = ctx.read_response(id) else { return };
    let outside = ctx.input(|input| input.pointer.primary_pressed() && input.pointer.interact_pos().is_some_and(|pos| !response.interact_rect.contains(pos)));
    if outside && finish_script_fields(app) {
        ctx.memory_mut(|memory| memory.surrender_focus(id));
    }
}

fn finish_script_fields(app: &mut FilmcraftApp) -> bool {
    let item = app.ui.script.item;
    let params = document(app).and_then(|doc| {
        if let Some(line) = app.ui.script.edit_line {
            let row = doc.lines.iter().find(|row| row.id.0 == line)?;
            return (row.text != app.ui.script.edit_text).then(|| ("script.editLine", json!({"item":item,"line":line,"text":app.ui.script.edit_text})));
        }
        if let Some(line) = app.ui.script.edit_scene.or(app.ui.script.edit_page) {
            let row = doc.lines.iter().find(|row| row.id.0 == line)?;
            let label = if app.ui.script.edit_scene.is_some() { app.ui.script.scene_text.trim() } else { app.ui.script.page_text.trim() };
            let label = (!label.is_empty()).then_some(label);
            let (scene, page) = if app.ui.script.edit_scene.is_some() { (label, row.page.as_deref()) } else { (row.scene.as_deref(), label) };
            return (scene != row.scene.as_deref() || page != row.page.as_deref())
                .then(|| ("script.setLabel", json!({"item":item,"line":line,"scene":scene,"page":page})));
        }
        None
    });
    if let Some((command, params)) = params
        && let Err(error) = execute(app, command, params)
    {
        app.ui.status = error.to_string();
        return false;
    }
    app.ui.script.edit_line = None;
    app.ui.script.edit_caret = None;
    app.ui.script.edit_scene = None;
    app.ui.script.edit_page = None;
    true
}

pub(crate) fn has_text_paste_undo(app: &FilmcraftApp) -> bool {
    app.ui.script.edit_line.is_some() && app.ui.script.text_paste_revision == Some(practice::revision(app))
}

pub(crate) fn undo_text_paste(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let result = execute(app, "edit.undo", json!({}))?;
    app.ui.script.text_paste_revision = None;
    app.ui.script.edit_line = None;
    app.ui.script.edit_text.clear();
    app.ui.script.edit_caret = None;
    app.ui.script.selected_lines = None;
    ctx.memory_mut(|memory| {
        if let Some(id) = memory.focused() {
            memory.surrender_focus(id);
        }
    });
    Ok(result)
}

fn command(app: &mut FilmcraftApp, id: &str, params: Value) -> Option<Value> {
    match execute(app, id, params) {
        Ok(value) => Some(value),
        Err(error) => {
            app.ui.status = error.to_string();
            None
        }
    }
}

fn run_actions(app: &mut FilmcraftApp, actions: Vec<Action>) {
    for action in actions {
        match action {
            Action::Command(id, params) => {
                let _ = command(app, id, params);
            }
            Action::Create => {
                if let Some(value) = command(app, "script.create", json!({"name": tl!("Untitled Script")})) {
                    activate_tab(app, value["item"].as_u64());
                    app.ui.script.edit_mode = true;
                    if let Some(id) = document(app).and_then(|doc| doc.lines.last()).map(|line| line.id.0) {
                        app.ui.script.selected_lines = Some((id, id));
                        app.ui.script.edit_line = Some(id);
                        app.ui.script.edit_text.clear();
                        app.ui.script.edit_caret = Some(0);
                    }
                }
            }
            Action::Import => import_text(app),
            Action::AddMarkAtSelection => {
                if let Err(error) = add_mark_at_selection(app) {
                    app.ui.status = error;
                }
            }
            Action::ToggleOffscreenSelection => {
                if let Err(error) = toggle_offscreen_selection(app) {
                    app.ui.status = error;
                }
            }
            Action::ApplyCandleColor => {
                if let Err(error) = apply_candle_color(app) {
                    app.ui.status = error;
                }
            }
            Action::FinishSlateDrag => {
                app.ui.script.drag_slate = None;
                app.ui.script.drag_slate_target = None;
                app.ui.script.drag_slate_group = false;
                app.ui.script.drag_slate_delta = egui::Vec2::ZERO;
            }
            Action::FindInProject(source) => {
                if command(app, "project.select", json!({"items": [source.0]})).is_some() {
                    app.reveal_in_project(source);
                }
            }
            Action::Rebind { take, source } => {
                let params = json!({"item": app.ui.script.item, "take": take, "source": source, "allMatching": true});
                match execute(app, "script.rebindTake", params) {
                    Ok(value) => {
                        app.ui.script.pending_rebind = None;
                        if let Some(count) = value["rebound"].as_u64() {
                            app.ui.status = tlf!("Reconnected {count} Lined Script candle(s)", count);
                        }
                    }
                    Err(error) if error.to_string().contains(REBIND_WARNING) || error.to_string().contains(REBIND_SPAN_WARNING) => {
                        app.ui.script.pending_rebind = Some((take, source));
                    }
                    Err(error) => app.ui.status = error.to_string(),
                }
            }
            Action::CueMark { take, mark, focus_source } => {
                command(app, "script.cueMark", json!({"item": app.ui.script.item, "take": take, "mark": mark, "focus": focus_source}));
            }
            Action::CueLine { take, line } => {
                if command(app, "script.cueLine", json!({"item": app.ui.script.item, "take": take, "line": line})).is_some() {
                    app.show_panel(PanelKind::Source);
                }
            }
            Action::CueThumbnail { source, time } => {
                if practice::examples(app, source).is_some() {
                    if let Err(error) = practice::open_example(app, source, Some(time.unwrap_or(Tick::ZERO)), true) {
                        app.ui.status = error;
                    }
                } else if command(app, "source.open", json!({"item": source.0})).is_some()
                    && time.is_none_or(|time| command(app, "source.setPlayhead", json!({"time": time.0})).is_some())
                {
                    app.show_panel(PanelKind::Source);
                }
            }
            Action::SplitLine { line, text, at } => {
                if let Some(value) = command(app, "script.splitLine", json!({"item": app.ui.script.item, "line": line, "text": text, "at": at}))
                    && let Some(created) = value["line"].as_u64()
                {
                    app.ui.script.selected_lines = Some((created, created));
                    app.ui.script.scroll_to_line = Some(created);
                    if let Some(new_text) = document(app).and_then(|doc| doc.lines.iter().find(|line| line.id.0 == created)).map(|line| line.text.clone()) {
                        app.ui.script.edit_line = Some(created);
                        app.ui.script.edit_text = new_text;
                        app.ui.script.edit_caret = Some(0);
                    }
                }
            }
            Action::PasteText { line, text, start, end } => {
                if text.len() > ScriptDocument::MAX_TEXT_BYTES {
                    app.ui.status = tl!("Pasted text exceeds the 4 MiB limit.").into();
                    continue;
                }
                // Keep typing before this paste as its own edit, so one Undo removes
                // only the paste instead of also discarding the pending typed text.
                let pending =
                    document(app).and_then(|doc| doc.lines.iter().find(|row| row.id.0 == line)).is_some_and(|row| row.text != app.ui.script.edit_text);
                if pending && command(app, "script.editLine", json!({"item":app.ui.script.item,"line":line,"text":app.ui.script.edit_text})).is_none() {
                    continue;
                }
                if let Some(value) = command(
                    app,
                    "script.pasteText",
                    json!({"item":app.ui.script.item,"line":line,"baseText":app.ui.script.edit_text,"text":text,"start":start,"end":end}),
                ) && let (Some(last), Some(text), Some(at)) = (value["endLine"].as_u64(), value["text"].as_str(), value["at"].as_u64())
                {
                    app.ui.script.text_paste_revision = Some(practice::revision(app));
                    app.ui.script.edit_line = Some(last);
                    app.ui.script.edit_text = text.to_owned();
                    app.ui.script.edit_caret = usize::try_from(at).ok();
                    app.ui.script.selected_lines = Some((last, last));
                    app.ui.script.scroll_to_line = Some(last);
                }
            }
            Action::MergeWithPrevious { line, text } => {
                if let Some(value) = command(app, "script.mergeWithPrevious", json!({"item": app.ui.script.item, "line": line, "text": text}))
                    && let (Some(previous), Some(merged), Some(caret)) = (value["line"].as_u64(), value["text"].as_str(), value["at"].as_u64())
                {
                    app.ui.script.edit_line = Some(previous);
                    app.ui.script.edit_text = merged.to_owned();
                    app.ui.script.edit_caret = usize::try_from(caret).ok();
                    app.ui.script.selected_lines = Some((previous, previous));
                    app.ui.script.scroll_to_line = Some(previous);
                }
            }
        }
    }
}

fn import_text(app: &mut FilmcraftApp) {
    app.pick_ui(FileDialog::open_file(tl!("Plain-text script"), &["txt"]), |app, paths| {
        let Some(path) = paths.into_iter().next() else { return };
        let file = std::path::Path::new(&path);
        let size = match app.session.services.file_size(&path) {
            Ok(size) => size,
            Err(error) => {
                app.ui.status = tlf!("Cannot read script: {error}", error);
                return;
            }
        };
        if size > ScriptDocument::MAX_TEXT_BYTES as u64 {
            app.ui.status = tl!("Script text exceeds the 4 MiB import limit").into();
            return;
        }
        let bytes = match app.session.services.read_file(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                app.ui.status = tlf!("Cannot read script: {error}", error);
                return;
            }
        };
        if bytes.len() > ScriptDocument::MAX_TEXT_BYTES {
            app.ui.status = tl!("Script text exceeds the 4 MiB import limit").into();
            return;
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) => {
                app.ui.status = tlf!("Cannot read script as UTF-8 text: {error}", error);
                return;
            }
        };
        let name = file.file_stem().and_then(std::ffi::OsStr::to_str).filter(|name| !name.is_empty()).unwrap_or(tl!("Untitled Script"));
        let body = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if body.len() + IMPORT_LEADING_LINES.len() > ScriptDocument::MAX_TEXT_BYTES {
            app.ui.status = tl!("Script text needs room for five leading setup lines").into();
            return;
        }
        let padded_text = format!("{IMPORT_LEADING_LINES}{body}");
        if let Some(value) = command(app, "script.importText", json!({"name": name, "text": padded_text})) {
            activate_tab(app, value["item"].as_u64());
        }
    });
}

fn shift_click(ui: &egui::Ui) -> bool {
    ui.input(|input| {
        input.modifiers.shift
            || input.events.iter().any(|event| matches!(event, egui::Event::PointerButton { pressed: true, modifiers, .. } if modifiers.shift))
    })
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    tabs::reconcile(app);
    let strip = Rect::from_min_max(rect.min, pos2(rect.right(), (rect.top() + t.tab_h).min(rect.bottom())));
    tabs::show(app, ui, strip);
    app.ui.script.screening = active_screening(app);
    let mut actions = Vec::new();
    let body_top = toolbar::header(app, ui, Rect::from_min_max(strip.left_bottom(), rect.max), &mut actions);
    if let Some(doc) = document(app).cloned().as_ref() {
        toolbar::coverage_hotkeys(app, ui, doc, &mut actions);
        let body = Rect::from_min_max(pos2(rect.min.x, body_top), rect.max);
        if body.is_positive() {
            canvas::content(app, ui, body, doc, &mut actions);
        }
    }
    run_actions(app, actions);
    rebind_confirmation(app, ui.ctx());
}

fn guide_steps() -> [(&'static str, &'static str, &'static str, &'static str); 4] {
    [
        (
            "import",
            tl!("Step #1: Import a script"),
            tl!("How do I get my script in?"),
            tl!("Choose “Import” and open a UTF-8 plain-text file. Or choose “Blank” and paste script text inside."),
        ),
        (
            "clips",
            tl!("Step #2: Add clips"),
            tl!("How do I add a take?"),
            tl!("Select the rows the take covers. Drag a clip or group from the Project panel onto that selection."),
        ),
        (
            "candles",
            tl!("Step #3: Follow candles"),
            tl!("What’s the vertical line?"),
            tl!(
                "That’s the candle. It shows which rows the take covers. Double-click the candle or its thumbnail to open the take in Source. Press Space to play."
            ),
        ),
        (
            "marks",
            tl!("Step #4: Add marks"),
            tl!("How do I get back to a line?"),
            tl!("Select the candle row, find the frame in Source, and click “Add script mark”. Click the mark to cue Source half a second early by default."),
        ),
    ]
}

fn guide_contents(app: &mut FilmcraftApp, ui: &mut egui::Ui, prefix: &str) {
    let t = app.tokens;
    let title = ui.label(egui::RichText::new(tl!("Get started with Lined Script")).size(19.0).strong().color(t.text));
    app.auto.add(prefix, title.rect, "Get started with Lined Script");
    ui.add_space(12.0);
    let guide = tl!("Read the Lined Script guide");
    let link = ui.link(guide);
    app.auto.add_response("script.help.openGuide", &link, guide);
    if link.clicked() {
        crate::links::open(app, ui.ctx(), crate::links::LINED_SCRIPT_HELP);
        ui.close();
    }
    ui.add_space(12.0);
    for (key, heading, _, description) in guide_steps() {
        ui.label(egui::RichText::new(heading).strong().color(t.text));
        let text = ui.add(egui::Label::new(egui::RichText::new(description).color(t.text_dim)).wrap());
        app.auto.add(&format!("{prefix}.{key}"), text.rect, description);
        ui.add_space(12.0);
    }
    ui.label(tl!("To mark during playback, select a candle and choose Record. Click its rows as you hear each line. Click Record again to stop."));
}

fn rebind_confirmation(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some((take, source)) = app.ui.script.pending_rebind else { return };
    crate::dialog_style::Window::new(&app.tokens, tl!("Replace take?")).centered(ctx).collapsible(false).resizable(false).show(ctx, |ui| {
        ui.label(tl!("This replacement could be different footage. Old script marks would point to the wrong frames."));
        if app.ui.script.practicing {
            ui.label(tl!("This updates matching candles in Help."));
        } else {
            ui.label(tl!("This updates every matching candle in all scripts."));
        }
        ui.label(tl!("Replace matching candles and clear their marks?"));
        crate::dialog_style::actions(ui, |ui| {
            let cancel = ui.add(crate::dialog_style::secondary(&app.tokens, tl!("Cancel")));
            app.auto.add("script.rebind.cancel", cancel.rect, "Cancel take replacement");
            if cancel.clicked() {
                app.ui.script.pending_rebind = None;
            }
            let replace = ui.add(crate::dialog_style::primary(&app.tokens, tl!("Replace and Clear Marks")));
            app.auto.add("script.rebind.confirm", replace.rect, "Replace take and clear marks");
            if replace.clicked() {
                let item = app.ui.script.item;
                if command(app, "script.rebindTake", json!({"item": item, "take": take, "source": source, "discardMarks": true, "allMatching": true})).is_some()
                {
                    app.ui.script.pending_rebind = None;
                }
            }
        });
    });
}

/// Reveal the first script take using a selected Project item; exposed as a UI-only command.
pub fn find_source(app: &mut FilmcraftApp, source: ItemId) -> Result<Value, String> {
    let matches = source_matches(app, source);
    if matches.is_empty() {
        return Err("This clip is not linked to a script".into());
    }
    if matches.len() == 1 {
        select_source_match(app, &matches[0]);
    } else {
        app.ui.script.find_source = Some(source.0);
    }
    app.show_panel(PanelKind::Script);
    Ok(json!({"matches": matches.len(), "chooser": matches.len() > 1}))
}

struct SourceMatch {
    item: ItemId,
    take: u64,
    start: u64,
    end: u64,
    label: String,
}

fn source_matches(app: &FilmcraftApp, source: ItemId) -> Vec<SourceMatch> {
    let mut matches = Vec::new();
    for item in app.session.project.items.values() {
        let Some(doc) = item.as_script() else { continue };
        for slate in &doc.slates {
            for take in &slate.takes {
                if take.source == Some(source) {
                    matches.push(SourceMatch {
                        item: item.id,
                        take: take.id.0,
                        start: take.start_line.0,
                        end: take.end_line.0,
                        label: format!("{} / {} / {}", item.name, slate.name, take.source_name),
                    });
                }
            }
        }
    }
    matches.sort_by_key(|entry| (entry.item.0, entry.take));
    matches
}

fn select_source_match(app: &mut FilmcraftApp, entry: &SourceMatch) {
    activate_tab(app, Some(entry.item.0));
    let state = &mut app.ui.script;
    state.selected_take = Some(entry.take);
    state.selected_thumbnail = None;
    state.selected_mark = None;
    state.selected_lines = Some((entry.start, entry.end));
    state.scroll_to_line = Some(entry.start);
}

fn selected_take_lines(doc: &ScriptDocument, state: &ScriptUi, take: &ScriptTake) -> Vec<filmcraft_project::ScriptLineId> {
    if state.selected_take != Some(take.id.0) {
        return Vec::new();
    }
    let Some((selected_start, selected_end)) = selected_range(doc, state.selected_lines) else { return Vec::new() };
    let Some((take_start, take_end)) = doc.line_range(take.start_line, take.end_line) else { return Vec::new() };
    let start = selected_start.max(take_start);
    let end = selected_end.min(take_end);
    if start > end { Vec::new() } else { doc_ids(doc, (start, end)).collect() }
}

fn script_color(app: &FilmcraftApp, color: ScriptColor) -> Color32 {
    match color {
        ScriptColor::Default => app.tokens.panel_bg,
        ScriptColor::White => Color32::from_rgb(238, 238, 238),
        ScriptColor::Gray => Color32::from_rgb(126, 129, 135),
        other => {
            let Some(label) = other.label() else { return Color32::WHITE };
            let rgb = app.session.prefs.labels.rgb(label);
            Color32::from_rgb(rgb[0], rgb[1], rgb[2])
        }
    }
}

fn toggle_offscreen(app: &FilmcraftApp, take: &ScriptTake, ids: Vec<filmcraft_project::ScriptLineId>, actions: &mut Vec<Action>) {
    let mut updated = take.offscreen_lines.clone();
    if ids.iter().all(|id| updated.contains(id)) {
        updated.retain(|id| !ids.contains(id));
    } else {
        for id in ids {
            if !updated.contains(&id) {
                updated.push(id);
            }
        }
    }
    actions.push(Action::Command(
        "script.setTakeStyle",
        json!({"item": app.ui.script.item, "take": take.id.0,
        "offscreenLines": updated.iter().map(|id| id.0).collect::<Vec<_>>()}),
    ));
}

fn doc_ids(doc: &ScriptDocument, range: (usize, usize)) -> impl Iterator<Item = filmcraft_project::ScriptLineId> + '_ {
    doc.lines.get(range.0..=range.1).unwrap_or_default().iter().map(|line| line.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_ends_with_one_editable_blank_row() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        practice::open(&mut app);
        let doc = document(&app).expect("Help script");
        let [.., dialogue, blank] = doc.lines.as_slice() else { panic!("missing final rows") };
        assert!(!dialogue.text.is_empty());
        assert!(blank.text.is_empty());
        assert_ne!(dialogue.id, blank.id);
        use filmcraft_project::ScriptElement;
        assert_eq!(dialogue.element, Some(ScriptElement::Dialogue));
        let heading = doc.lines.iter().find(|line| line.scene.as_deref() == Some("1")).unwrap();
        assert_eq!(heading.element, Some(ScriptElement::SceneHeading));
        assert!(heading.page.is_none());
        assert!(doc.lines.iter().filter(|line| line.text == "USER" || line.text == "HELP").all(|line| line.element == Some(ScriptElement::Character)));
    }

    #[test]
    fn parenthetical_is_indented_from_dialogue_and_a_wrapped_transition_aligns_right() {
        use filmcraft_project::ScriptElement::{Dialogue, Parenthetical, Transition};
        let column = |role| layout::row_column(Some(role), 64.0, 448.0, 4.0).0;
        assert!(column(Dialogue) < column(Parenthetical));

        let mut doc = ScriptDocument::from_text("DISSOLVE TO THE NEXT SCENE").unwrap();
        let line = &mut doc.lines[0];
        line.element = Some(Transition);
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let galley = layout::row_galley(ui, line, Tokens::ui(12.0), Color32::WHITE, 65.0);
            assert!(galley.rows.len() > 1);
            assert!(galley.rect.left() < 0.0 && galley.rect.right().abs() < 1.0, "the galley ends at its ruler anchor");
        });
        output.textures_delta.clear();
    }

    #[test]
    fn document_caches_survive_unrelated_edits_and_refresh_for_same_length_text_changes() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        let item = app.session.execute("script.importText", json!({"name":"Cached","text":"Needle\nOther"})).unwrap()["item"].as_u64().unwrap();
        app.ui.script.item = Some(item);
        app.ui.script.search = "needle".into();
        let ctx = egui::Context::default();
        let draw = |app: &mut FilmcraftApp| {
            let mut output =
                ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 980.0))), ..Default::default() }, |ui| {
                    show(app, ui, ui.max_rect());
                });
            output.textures_delta.clear();
        };
        draw(&mut app);
        let tops = app.ui.script.row_tops.as_ptr();
        let results = app.ui.script.search_results.as_ptr();
        let first_height = app.ui.script.row_tops[1];
        assert_eq!(app.ui.script.search_results.len(), 1);
        app.session.execute("script.importText", json!({"name":"Unrelated","text":"Another document"})).unwrap();
        draw(&mut app);
        assert_eq!(app.ui.script.row_tops.as_ptr(), tops, "unrelated edits must not remeasure the script");
        assert_eq!(app.ui.script.search_results.as_ptr(), results, "unrelated edits must not rescan the script");
        let cached = Arc::clone(app.ui.script.layout_doc.as_ref().unwrap());
        assert!(Arc::ptr_eq(&cached, app.ui.script.search_cache_doc.as_ref().unwrap()));
        let revision = app.session.revision;
        Arc::make_mut(&mut app.session.project).item_mut(ItemId(item)).unwrap().as_script_mut().unwrap().lines[0].text = "Long wrapping dialogue ".repeat(50);
        assert_eq!(app.session.revision, revision, "document identity must work independently of the global revision");
        draw(&mut app);
        assert!(!Arc::ptr_eq(&cached, app.ui.script.layout_doc.as_ref().unwrap()));
        assert_eq!(cached.lines[0].text, "Needle", "the retained cache document stays immutable");
        assert!(app.ui.script.row_tops[1] > first_height);
        assert!(app.ui.script.search_results.is_empty());
    }
}
