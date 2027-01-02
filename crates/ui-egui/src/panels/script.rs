//! Lined Script panel. The document is project data; this file keeps only view state.
//! Rows, take coverage and script marks share one vertical scroll coordinate.

use craft::theme::color::Srgba;
use craft::ui::buttons::Link;
use craft::ui::contract::{Props as _, RowAlign, Scroll, Show as _, ShowContainer as _, WrapWidth};
use craft::ui::dialog::{DialogId, DialogResult, PromptChoice, StandardPrompt};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::style::TypeRole;
use egui::Rect;
use filmcraft_project::{ItemId, ItemKind, ScriptColor, ScriptDocument, ScriptLine, ScriptMode, ScriptTake};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::native_dialogs::FileDialog;

const DEFAULT_THUMB_W: f32 = 96.0;
const MIN_THUMB_W: f32 = 64.0;
const MAX_THUMB_W: f32 = 192.0;
const MAX_ROW_SPACING: u8 = 12;
const DEFAULT_CANDLE_W: f32 = 5.0;
const MIN_CANDLE_W: f32 = 2.0;
const MAX_CANDLE_W: f32 = 12.0;
const CANDLE_DISTANCE: std::ops::RangeInclusive<u8> = 2..=10;
const DEFAULT_CANDLE_DISTANCE: u8 = 3;
const IMPORT_LEADING_LINES: &str = "\n\n\n\n\n";
const REBIND_WARNING: &str = "replacement is not identity-confirmed as the same footage;";
const REBIND_SPAN_WARNING: &str = "replacement source span excludes existing marks;";

mod canvas;
mod playback;
mod practice;
mod recovery;
mod selection;
mod tabs;
mod teleprompter;
mod toolbar;

pub(crate) use playback::{active_screening, toggle_screening};
use practice::document;
pub(crate) use practice::{Practice, close_example, example_monitor, example_visible, execute, history_enabled, visible_source, with_example_monitor};
pub(crate) use tabs::activate as activate_tab;

/// Control the Script panel's teleprompter from the automation interface.
pub(crate) fn teleprompter_command(app: &mut FilmcraftApp, p: &Value) -> Result<Value, String> {
    teleprompter::command(app, p)
}

use selection::{current_line, select_line, selected_range, take_by_id};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScriptUi {
    pub item: Option<u64>,
    /// The open documents' tabs, in strip order, each with the view it keeps while another is shown.
    tabs: Vec<tabs::ScriptTab>,
    /// Help's practice script is shown (`item` is `None`); its edits live in a private session until Help is left.
    #[serde(skip)]
    practicing: bool,
    /// The help popover is open.
    #[serde(skip)]
    help_open: bool,
    /// The egui pass the panel last drew in: a pass without it leaves Help's practice.
    #[serde(skip)]
    shown_pass: u64,
    #[serde(skip)]
    project: Option<Arc<()>>,
    #[serde(skip)]
    pub(crate) text_paste_revision: Option<u64>,
    /// Two stable line IDs, inclusive; order records the anchor and extension direction.
    pub selected_lines: Option<(u64, u64)>,
    pub selected_slate: Option<u64>,
    pub selected_take: Option<u64>,
    pub selected_mark: Option<u64>,
    /// Thumbnail selection is distinct from its display take for delete routing.
    pub selected_thumbnail: Option<u64>,
    #[serde(skip)]
    thumbnail_shuttle_at: f64,
    #[serde(skip)]
    thumbnail_shuttle_count: u32,
    #[serde(skip)]
    thumbnail_shuttle_direction: i8,
    #[serde(skip)]
    pub selected_section_slates: Vec<u64>,
    #[serde(skip)]
    pub section_clipboard: Option<Value>,
    /// The setups whose thumbnails the script painted in view last pass: only their pictures are asked for.
    #[serde(skip)]
    pub(crate) thumbnails_in_view: Vec<u64>,
    pub paint_color: ScriptColor,
    pub edit_line: Option<u64>,
    pub edit_text: String,
    /// The row editor's caret as a byte offset into `edit_text`, bound to the field's caret; `None` puts it at the end.
    #[serde(skip)]
    edit_caret_byte: Option<usize>,
    /// The editor opened since the last pass that showed it: that pass sends it the focus, once.
    // `ScriptEditor::focus` must be set only in
    // the pass the editor opens, so this one-shot flag carries the request from the event that opens it to that pass.
    #[serde(skip)]
    focus_editor: bool,
    pub label_line: Option<u64>,
    pub scene_text: String,
    pub page_text: String,
    #[serde(skip)]
    pub edit_scene: Option<u64>,
    #[serde(skip)]
    pub edit_page: Option<u64>,
    /// Script view margins in panel points. They affect wrapping, not stored line text.
    pub text_column_width: Option<f32>,
    pub text_inset: Option<f32>,
    pub font_size: Option<f32>,
    /// The extra height of each row in points, split above and below its text (Script settings ▸ Row spacing).
    pub row_spacing: Option<u8>,
    pub thumbnail_width: Option<f32>,
    /// The candle's stroke in points (Script settings ▸ Candle width).
    pub candle_width: Option<f32>,
    /// The room between the outer edges of the marks of adjacent takes in points (Script settings ▸ Candle distance).
    pub candle_distance: Option<u8>,
    pub show_row_colors: Option<bool>,
    pub show_line_numbers: Option<bool>,
    /// A setup's thumbnail and take numbers stay in view while its candles do (Script settings ▸ Keep setup thumbnails
    /// visible while scrolling).
    pub keep_thumbnails_visible: bool,
    /// The page labels stay out of the right margin (Script settings ▸ Hide page numbers in the right margin).
    pub hide_page_numbers: bool,
    /// The toolbar shows the page jump beside the scene jump (Script settings ▸ Show page controls).
    pub show_page_controls: bool,
    pub search: String,
    #[serde(skip)]
    search_results: Vec<u64>,
    #[serde(skip)]
    search_result_index: usize,
    /// Only the take columns move horizontally; script text stays in view.
    pub take_scroll: f32,
    /// The points of rows above the view.
    #[serde(skip)]
    rows_scroll: f32,
    pub pending_rebind: Option<(u64, u64)>,
    /// The open review prompt of `pending_rebind`.
    #[serde(skip)]
    rebind_prompt: Option<DialogId>,
    /// Source selected by Project ▸ Find in Script; a chooser is shown for multiple matches.
    pub find_source: Option<u64>,
    /// Request to bring this logical line into the viewport on the next frame.
    #[serde(skip)]
    pub scroll_to_line: Option<u64>,
    /// The settings popover is open.
    #[serde(skip)]
    settings_open: bool,
    /// The shooting-plan popover is open.
    #[serde(skip)]
    shooting_plan_open: bool,
    /// The media-suggestions popover is open.
    #[serde(skip)]
    suggest_media_open: bool,
    /// The document last shown; a different one is a new content version.
    #[serde(skip)]
    shown_doc: Option<Arc<ScriptDocument>>,
    /// The content version of the shown document, which the canvas measures its rows by.
    #[serde(skip)]
    shown_revision: u64,
    /// The take's Play or Record pass in Source, while it runs.
    #[serde(skip)]
    screening: Option<playback::Screening>,
    /// The teleprompter view fills the Script panel.
    #[serde(default)]
    pub teleprompter: bool,
    /// Teleprompter timer, line and pacing state; never saved.
    #[serde(skip)]
    prompter: teleprompter::TeleprompterState,
    /// Teleprompter text size: 0 small, 1 medium, 2 large. Optional for old saved UI state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompter_text_size: Option<u8>,
    /// Teleprompter line spacing: 0 compact, 1 comfortable, 2 wide. Optional for old saved UI state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompter_line_spacing: Option<u8>,
    /// Whether teleprompter lines show their roles/scenes; `None` means shown (true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompter_show_roles: Option<bool>,
    /// Target sequence for generated script outputs: `None` uses the active sequence,
    /// `Some(u64::MAX)` targets every sequence with outputs for the script, and another id names
    /// one sequence. Optional for old saved UI state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_sequence: Option<u64>,
    /// The open preview prompt of a sync that found manual edits.
    #[serde(skip)]
    sync_prompt: Option<DialogId>,
    /// The previewed sync awaiting an overwrite or keep choice.
    #[serde(skip)]
    pending_sync: Option<PendingSync>,
}

/// A sync preview waiting for the overwrite or keep answer.
#[derive(Clone, Debug, PartialEq)]
struct PendingSync {
    params: Value,
    preview: Value,
}

#[derive(Clone, Debug)]
enum Action {
    Command(&'static str, Value),
    /// Preview a generated-output sync, then run it or ask how to handle manual edits.
    PreviewSync(Value),
    Create,
    Import,
    FindInProject(ItemId),
    Rebind {
        take: u64,
        source: u64,
    },
    CueMark {
        take: u64,
        mark: u64,
        focus_source: bool,
    },
    CueLine {
        take: u64,
        line: u64,
    },
    CueThumbnail {
        source: ItemId,
        time: Option<Tick>,
    },
    /// Links the selected Project clip to a script line and selects that line.
    LinkMedia {
        line: u64,
        source: u64,
    },
    /// Copies the script's shooting plan text to the system clipboard.
    CopyShootingPlan,
    /// Saves the row editor's `text` to `line` as it closes; a refused save keeps the editor open on its draft.
    CommitLine {
        line: u64,
        text: String,
    },
    /// Splits `line` at the byte offset `at` of `text`.
    SplitLine {
        line: u64,
        text: String,
        at: usize,
    },
    MergeWithPrevious {
        line: u64,
        text: String,
    },
    /// Pastes `text` over the bytes `start..end` of the row editor's text.
    PasteText {
        line: u64,
        text: String,
        start: usize,
        end: usize,
    },
    AddMarkAtSelection,
    ToggleOffscreenSelection,
}

/// What a row of one of the canvas's context menus does.
#[derive(Clone, Debug, PartialEq)]
enum MenuAct {
    EditLine(u64),
    InsertBelow(u64),
    DeleteLine(u64),
    MoveTake(u64, i8),
    FindInProject(ItemId),
    RebindSelected(u64),
    Color(u64, ScriptColor),
    Offscreen(u64),
    DeleteMark { take: u64, mark: u64 },
    AddCandle(u64),
}

/// The thumbnails' width the settings ask for, inside the range the slider offers.
fn thumbnail_width(state: &ScriptUi) -> f32 {
    let width = state.thumbnail_width.unwrap_or(DEFAULT_THUMB_W);
    if width.is_finite() { width.clamp(MIN_THUMB_W, MAX_THUMB_W) } else { DEFAULT_THUMB_W }
}

/// The extra height of each row the settings ask for: Help's examples sit closer by default.
fn row_spacing(state: &ScriptUi) -> u8 {
    state.row_spacing.unwrap_or(if state.practicing { 2 } else { 4 }).min(MAX_ROW_SPACING)
}

/// The candle stroke the settings ask for, inside the range the slider offers.
fn candle_width(state: &ScriptUi) -> f32 {
    let width = state.candle_width.unwrap_or(DEFAULT_CANDLE_W);
    if width.is_finite() { width.clamp(MIN_CANDLE_W, MAX_CANDLE_W) } else { DEFAULT_CANDLE_W }
}

/// The room between the marks of adjacent takes the settings ask for; a larger saved distance is the most.
fn candle_distance(state: &ScriptUi) -> u8 {
    state.candle_distance.unwrap_or(DEFAULT_CANDLE_DISTANCE).clamp(*CANDLE_DISTANCE.start(), *CANDLE_DISTANCE.end())
}

pub(crate) fn add_mark_at_selection(app: &mut FilmcraftApp) -> Result<Value, String> {
    let item = app.ui.script.item;
    let doc = &document(app).ok_or("open a script first")?;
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
    // A recording pass times the row's mark, selected or not.
    let recording = pass.is_some_and(|pass| pass.records(take.id.0));
    let selected_mark = if recording {
        take.marks.iter().find(|mark| mark.line == line.id).map(|mark| mark.id.0)
    } else {
        app.ui.script.selected_mark.filter(|id| take.marks.iter().any(|mark| mark.id.0 == *id && mark.line == line.id))
    };
    let take_id = take.id.0;
    let line_id = line.id.0;
    if !recording {
        practice::open_take_source(app, source)?;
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
    if document(app).is_none() {
        return Ok(Value::Null);
    }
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
    let take = take_by_id(&doc, app.ui.script.selected_take).ok_or("select a candle first")?;
    let ids = selected_take_lines(&doc, &app.ui.script, take);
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
    let params = json!({"item":item,"take":take.id.0,"offscreenLines":updated.iter().map(|id|id.0).collect::<Vec<_>>()});
    execute(app, "script.setTakeStyle", params)
}

/// Paints the selected candle rows of the selected take in the candle colour (`script.applyCandleColor`), as a click
/// on the candle-colour swatch does.
pub(crate) fn apply_candle_color(app: &mut FilmcraftApp) -> Result<Value, String> {
    let doc = document(app).ok_or("open a script first")?;
    let take = take_by_id(&doc, app.ui.script.selected_take).ok_or("select a candle first")?;
    let params = candle_color_params(&app.ui.script, &doc, take).ok_or("select candle rows first")?;
    execute(app, "script.setTakeStyle", params)
}

/// The `script.setTakeStyle` parameters that paint the selected rows of `take` in the candle colour: rows in the
/// take's own colour lose their row colour. `None` with no row selected.
fn candle_color_params(state: &ScriptUi, doc: &ScriptDocument, take: &ScriptTake) -> Option<Value> {
    let ids = selected_take_lines(doc, state, take);
    if ids.is_empty() {
        return None;
    }
    let mut updated = take.line_colors.clone();
    updated.retain(|entry| !ids.contains(&entry.line));
    if state.paint_color != take.color {
        updated.extend(ids.into_iter().map(|line| filmcraft_project::ScriptLineColor { line, color: state.paint_color }));
    }
    Some(json!({"item": state.item, "take": take.id.0,
        "lineColors": updated.iter().map(|entry| json!({"line":entry.line.0,"color":entry.color.name()})).collect::<Vec<_>>()}))
}

pub(crate) fn shuttle_thumbnail(app: &mut FilmcraftApp, ctx: &egui::Context, direction: i8) -> Result<Value, String> {
    let item = app.ui.script.item;
    let slate_id = app.ui.script.selected_slate.ok_or("select a thumbnail first")?;
    let doc = &document(app).ok_or("open a script first")?;
    let slate = doc.slates.iter().find(|slate| slate.id.0 == slate_id).ok_or("select a thumbnail first")?;
    let take =
        slate.takes.iter().find(|take| app.ui.script.selected_take == Some(take.id.0)).or_else(|| slate.takes.first()).ok_or("thumbnail has no candles")?;
    let source = take.source.ok_or("reattach this candle's source first")?;
    let view = filmcraft_engine::clip_ops::source_view(practice::source_session(app, source), source).ok_or("linked source is unavailable")?;
    let first = take.thumbnail_time.or_else(|| doc.first_visible_mark_time(take)).unwrap_or(view.start);
    let take_id = take.id.0;
    let now = ctx.input(|input| input.time);
    if app.ui.script.thumbnail_shuttle_direction == direction && now - app.ui.script.thumbnail_shuttle_at < 0.25 {
        app.ui.script.thumbnail_shuttle_count = app.ui.script.thumbnail_shuttle_count.saturating_add(1);
    } else {
        app.ui.script.thumbnail_shuttle_count = 0;
    }
    app.ui.script.thumbnail_shuttle_at = now;
    app.ui.script.thumbnail_shuttle_direction = direction;
    let seconds = match app.ui.script.thumbnail_shuttle_count {
        0..=5 => 1_i64,
        6..=17 => 2,
        _ => 5,
    };
    let last = (view.end - view.rate.frame_duration()).max(view.start);
    let ticks = first.0.saturating_add(i64::from(direction).saturating_mul(seconds.saturating_mul(TICKS_PER_SECOND)));
    let target = Tick(ticks).clamp(view.start, last);
    let frame = view.rate.frame_at(Tick(target.0.saturating_add(view.rate.frame_duration().0 / 2)));
    let target = view.rate.tick_of(frame).clamp(view.start, last);
    // at the source's edge the thumbnail cannot move: no edit, so no undo step and the redo steps stay
    if target == first {
        return Ok(json!({"time":target.0}));
    }
    execute(app, "script.setThumbnailTime", json!({"item":item,"take":take_id,"time":target.0}))
}

/// The id of the row at `index`, or the error a stale selection gives.
fn line_id_at(doc: &ScriptDocument, index: usize) -> Result<u64, String> {
    doc.lines.get(index).map(|line| line.id.0).ok_or_else(|| String::from("the selected script rows are no longer in the script"))
}

/// Route the ordinary Edit menu shortcuts to Script when this panel has focus.
/// Text fields keep their native clipboard handling before shortcuts reach here.
pub(crate) fn copy_paste_section(app: &mut FilmcraftApp, copy: bool) -> Result<Value, String> {
    // Help's practice script (no item) copies and pastes in its private session.
    let item = app.ui.script.item;
    let doc = document(app).ok_or("open a script first")?;
    if copy {
        let (a, b) = selected_range(&doc, app.ui.script.selected_lines).ok_or("select script rows to copy")?;
        let params = json!({"item":item,"startLine":line_id_at(&doc, a)?,
            "endLine":line_id_at(&doc, b)?,"slates":app.ui.script.selected_section_slates});
        let section = execute(app, "script.copySection", params)?;
        app.ui.script.section_clipboard = Some(section);
        app.ui.status = tl!("Script section copied").into();
        Ok(Value::Null)
    } else {
        let section = app.ui.script.section_clipboard.clone().ok_or("copy a script section first")?;
        let after = selected_range(&doc, app.ui.script.selected_lines).map(|(_, b)| line_id_at(&doc, b)).transpose()?;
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

pub(crate) fn paste_plain_text(app: &mut FilmcraftApp, text: &str) -> Result<Value, String> {
    if text.len() > ScriptDocument::MAX_TEXT_BYTES {
        return Err(tl!("Pasted text exceeds the 4 MiB limit.").into());
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    // Help's section clipboard pastes into Help; other text pasted over Help becomes a new script.
    if copied_plain_text(app).as_deref() == Some(text) && document(app).is_some() {
        return copy_paste_section(app, false);
    }
    let result = if let Some(item) = app.ui.script.item {
        let doc = app.session.project.item(ItemId(item)).and_then(|item| item.as_script()).ok_or("open a script first")?;
        let after = selected_range(doc, app.ui.script.selected_lines).map(|(_, last)| line_id_at(doc, last)).transpose()?;
        app.session.execute("script.pasteText", json!({"item":item,"text":text,"afterLine":after})).map_err(|e| e.to_string())?
    } else {
        let result = app
            .session
            .execute("script.importText", json!({"name":tl!("Untitled Script"),"text":text.replace("\r\n", "\n").replace('\r', "\n")}))
            .map_err(|e| e.to_string())?;
        tabs::activate(app, result["item"].as_u64());
        result
    };
    app.ui.script.clear_object_selection();
    if let (Some(first), Some(last)) = (result["startLine"].as_u64(), result["endLine"].as_u64()) {
        app.ui.script.selected_lines = Some((first, last));
        app.ui.script.scroll_to_line = Some(first);
    }
    Ok(result)
}

pub(crate) fn has_text_paste_undo(app: &FilmcraftApp) -> bool {
    app.ui.script.edit_line.is_some() && app.ui.script.text_paste_revision == Some(practice::revision(app))
}

/// Undoes the row editor's last paste and closes the editor, whose field gives up the focus as it goes.
pub(crate) fn undo_text_paste(app: &mut FilmcraftApp) -> Result<Value, String> {
    let result = execute(app, "edit.undo", json!({}))?;
    app.ui.script.text_paste_revision = None;
    app.ui.script.edit_line = None;
    app.ui.script.edit_text.clear();
    app.ui.script.edit_caret_byte = None;
    app.ui.script.selected_lines = None;
    Ok(result)
}

/// Commits the open row or label editor's text as one edit when it changed, and closes it, before the panel shows
/// another document; `false`, with the editor left open, when the edit fails.
fn finish_script_fields(app: &mut FilmcraftApp) -> bool {
    let item = app.ui.script.item;
    let params = document(app).and_then(|doc| {
        let state = &app.ui.script;
        if let Some(line) = state.edit_line {
            let row = doc.lines.iter().find(|row| row.id.0 == line)?;
            return (row.text != state.edit_text).then(|| ("script.editLine", json!({"item": item, "line": line, "text": state.edit_text})));
        }
        if let Some(line) = state.edit_scene.or(state.edit_page) {
            let row = doc.lines.iter().find(|row| row.id.0 == line)?;
            if state.edit_scene.is_some() && doc.mode == ScriptMode::SocialMedia {
                let role = (!state.scene_text.trim().is_empty()).then_some(state.scene_text.trim());
                return (role != row.role.as_deref()).then(|| ("script.setRole", json!({"item": item, "line": line, "role": role})));
            }
            let label = if state.edit_scene.is_some() { state.scene_text.trim() } else { state.page_text.trim() };
            let label = (!label.is_empty()).then_some(label);
            let (scene, page) = if state.edit_scene.is_some() { (label, row.page.as_deref()) } else { (row.scene.as_deref(), label) };
            return (scene != row.scene.as_deref() || page != row.page.as_deref())
                .then(|| ("script.setLabel", json!({"item": item, "line": line, "scene": scene, "page": page})));
        }
        None
    });
    if let Some((id, params)) = params
        && command(app, id, params).is_none()
    {
        return false;
    }
    let state = &mut app.ui.script;
    state.edit_line = None;
    state.edit_caret_byte = None;
    state.edit_scene = None;
    state.edit_page = None;
    true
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

/// The count of characters of `text` before the byte offset `at`; `None` for an offset inside a character or past the
/// end. The script commands count characters; the field's caret counts bytes.
fn chars_before(text: &str, at: usize) -> Option<usize> {
    text.get(..at).map(|head| head.chars().count())
}

/// The byte offset of character `at` of `text`; the end for a count past the last character.
fn byte_of_char(text: &str, at: usize) -> usize {
    text.char_indices().nth(at).map_or(text.len(), |(byte, _)| byte)
}

/// Opens the row editor on `line` with `text`, its caret at byte `caret` (the end without one), taking the focus.
fn open_editor(state: &mut ScriptUi, line: u64, text: String, caret: Option<usize>) {
    state.edit_line = Some(line);
    state.edit_text = text;
    state.edit_caret_byte = caret;
    state.edit_scene = None;
    state.edit_page = None;
    state.focus_editor = true;
}

/// The status line count summary for a sync result, covering markers, captions and text clips.
fn sync_status(value: &Value) -> String {
    let count = |section: &str, key: &str| value[section][key].as_u64().unwrap_or(0);
    tlf!(
        "Synced script outputs: markers {markers_updated} updated, {markers_added} added, {markers_removed} removed; captions {captions_updated} updated, {captions_added} added, {captions_removed} removed; text clips {clips_updated} updated, {clips_added} added, {clips_removed} removed",
        markers_updated = count("markers", "updated"),
        markers_added = count("markers", "added"),
        markers_removed = count("markers", "removed"),
        captions_updated = count("captions", "updated"),
        captions_added = count("captions", "added"),
        captions_removed = count("captions", "removed"),
        clips_updated = count("clips", "updated"),
        clips_added = count("clips", "added"),
        clips_removed = count("clips", "removed"),
    )
}

/// The status line count summary for an inserted linked-media result.
fn insert_media_status(value: &Value) -> String {
    let count = |key: &str| value[key].as_u64().unwrap_or(0);
    tlf!(
        "Inserted {inserted} linked clip(s); {missing} missing, {skipped} skipped, {shorter} shorter than target",
        inserted = count("inserted"),
        missing = count("missing"),
        skipped = count("skipped"),
        shorter = count("shorter"),
    )
}

/// The status line count summary for a linked-media sync result.
fn sync_media_status(value: &Value) -> String {
    let count = |key: &str| value[key].as_u64().unwrap_or(0);
    tlf!(
        "Synced linked B-roll: {updated} updated, {added} added, {removed} removed, {skipped} skipped; {shorter} shorter than target",
        updated = count("updated"),
        added = count("added"),
        removed = count("removed"),
        skipped = count("skipped"),
        shorter = count("shorter"),
    )
}

fn sync_preview_status(preview: &Value, conflicts: usize) -> String {
    let count = |section: &str, key: &str| preview[section][key].as_u64().unwrap_or(0);
    let updated = count("markers", "updated") + count("captions", "updated") + count("clips", "updated");
    let added = count("markers", "added") + count("captions", "added") + count("clips", "added");
    let removed = count("markers", "removed") + count("captions", "removed") + count("clips", "removed");
    tlf!(
        "Sync preview: {conflicts} generated output(s) were edited by hand or have no change stamp; {updated} to update, {added} to add, {removed} to remove",
        conflicts = conflicts,
        updated = updated,
        added = added,
        removed = removed,
    )
}

fn sync_conflict_prompt(preview: &Value, conflicts: usize) -> StandardPrompt {
    let count = |section: &str, key: &str| preview[section][key].as_u64().unwrap_or(0);
    StandardPrompt::custom(tlf!("{conflicts} generated output(s) were edited by hand or have no change stamp.", conflicts = conflicts))
        .title(tl!("Update generated outputs?"))
        .paragraph(tl!("Overwriting replaces their text and timing from the script. Keeping manual edits syncs only the other outputs."))
        .paragraph(tlf!(
            "Markers: {markers_updated} to update, {markers_added} to add, {markers_removed} to remove; captions: {captions_updated} to update, {captions_added} to add, {captions_removed} to remove; text clips: {clips_updated} to update, {clips_added} to add, {clips_removed} to remove.",
            markers_updated = count("markers", "updated"),
            markers_added = count("markers", "added"),
            markers_removed = count("markers", "removed"),
            captions_updated = count("captions", "updated"),
            captions_added = count("captions", "added"),
            captions_removed = count("captions", "removed"),
            clips_updated = count("clips", "updated"),
            clips_added = count("clips", "added"),
            clips_removed = count("clips", "removed"),
        ))
        .button(PromptChoice::Proceed, tl!("Overwrite manual edits"))
        .button(PromptChoice::Alternate, tl!("Keep manual edits"))
        .button(PromptChoice::Cancel, tl!("Cancel"))
        .answer_key(PromptChoice::Proceed, "overwrite")
        .answer_key(PromptChoice::Alternate, "keep")
        .automation_key("script.syncConflict")
        .instance("script.syncConflict")
}

fn run_command_action(app: &mut FilmcraftApp, id: &str, params: Value) {
    if let Some(value) = command(app, id, params) {
        match id {
            "script.insertMedia" => app.ui.status = insert_media_status(&value),
            "script.syncMedia" => app.ui.status = sync_media_status(&value),
            _ => {}
        }
    }
}

fn run_link_media(app: &mut FilmcraftApp, line: u64, source: u64) {
    if command(app, "script.linkMedia", json!({"item": app.ui.script.item, "line": line, "source": source})).is_some() {
        app.ui.script.selected_lines = Some((line, line));
        app.ui.script.scroll_to_line = Some(line);
        app.ui.status = tl!("Linked media to script line").to_string();
    }
}

fn copy_shooting_plan(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(value) = command(app, "script.shootingPlanText", json!({"item": app.ui.script.item, "format": "text"})) else { return };
    if let Some(text) = value["text"].as_str() {
        ctx.copy_text(text.to_owned());
        app.ui.status = tl!("Shooting plan copied to clipboard").to_string();
    }
}

/// Applies the sync preview's answer: overwrite or keep manual edits runs the sync; cancel keeps
/// the preview status and changes nothing.
fn sync_answer(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(id) = app.ui.script.sync_prompt else { return };
    let host = crate::panels::dialogs::host(ctx);
    let Some(answer) = host.with(|host| host.take_by_id::<StandardPrompt>(id)) else { return };
    app.ui.script.sync_prompt = None;
    let pending = app.ui.script.pending_sync.take();
    let (DialogResult::Ok(answer), Some(pending)) = (answer, pending) else { return };
    let policy = match answer.choice {
        PromptChoice::Proceed => Some("overwrite"),
        PromptChoice::Alternate => Some("skip"),
        _ => None,
    };
    if let Some(policy) = policy {
        let mut params = pending.params;
        params["dryRun"] = json!(false);
        params["onConflict"] = json!(policy);
        if let Some(value) = command(app, "script.syncGenerated", params) {
            app.ui.status = sync_status(&value);
        }
    } else {
        let conflicts = pending.preview["conflicts"].as_array().map_or(0, Vec::len);
        app.ui.status = sync_preview_status(&pending.preview, conflicts);
    }
}

fn run_actions(app: &mut FilmcraftApp, ctx: &egui::Context, actions: Vec<Action>) {
    for action in actions {
        match action {
            Action::Command(id, params) => run_command_action(app, id, params),
            Action::LinkMedia { line, source } => run_link_media(app, line, source),
            Action::CopyShootingPlan => copy_shooting_plan(app, ctx),
            Action::PreviewSync(mut params) => {
                params["dryRun"] = json!(true);
                params["onConflict"] = json!("overwrite");
                if let Some(preview) = command(app, "script.syncGenerated", params.clone()) {
                    let conflicts = preview["conflicts"].as_array().map_or(0, Vec::len);
                    if conflicts == 0 {
                        params["dryRun"] = json!(false);
                        if let Some(value) = command(app, "script.syncGenerated", params) {
                            app.ui.status = sync_status(&value);
                        }
                    } else {
                        app.ui.status = sync_preview_status(&preview, conflicts);
                        let prompt = sync_conflict_prompt(&preview, conflicts);
                        if let Some(id) = crate::panels::dialogs::host(ctx).with(|host| host.open_unless_open(prompt).ok()) {
                            app.ui.script.sync_prompt = Some(id);
                            app.ui.script.pending_sync = Some(PendingSync { params, preview });
                        }
                    }
                }
            }
            Action::Create => {
                if let Some(value) = command(app, "script.create", json!({"name": tl!("Untitled Script")})) {
                    tabs::activate(app, value["item"].as_u64());
                    if let Some(line) = app
                        .ui
                        .script
                        .item
                        .and_then(|id| app.session.project.item(ItemId(id)))
                        .and_then(|item| item.as_script())
                        .and_then(|doc| doc.lines.first())
                        .map(|line| line.id.0)
                    {
                        app.ui.script.selected_lines = Some((line, line));
                        open_editor(&mut app.ui.script, line, String::new(), Some(0));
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
                            app.ui.status = tlf!("Reconnected {count} Script candle(s)", count);
                        }
                    }
                    Err(error) if error.to_string().contains(REBIND_WARNING) || error.to_string().contains(REBIND_SPAN_WARNING) => {
                        app.ui.script.pending_rebind = Some((take, source));
                        if let Some(id) = crate::panels::dialogs::host(ctx).with(|host| host.open_unless_open(rebind_prompt(app.ui.script.practicing)).ok()) {
                            app.ui.script.rebind_prompt = Some(id);
                        }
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
            Action::CommitLine { line, text } => {
                if command(app, "script.editLine", json!({"item": app.ui.script.item, "line": line, "text": text})).is_some() {
                    let state = &mut app.ui.script;
                    if state.edit_line == Some(line) {
                        state.edit_line = None;
                        state.edit_caret_byte = None;
                    }
                } else {
                    // refused (the script's size limit): the draft stays in the open editor, which takes the focus back
                    app.ui.script.focus_editor = true;
                }
            }
            Action::SplitLine { line, text, at: byte } => {
                let Some(at) = chars_before(&text, byte) else { continue };
                match command(app, "script.splitLine", json!({"item": app.ui.script.item, "line": line, "text": text, "at": at})) {
                    Some(value) => {
                        let created = value["line"].as_u64();
                        let new_text = created
                            .and_then(|created| document(app).and_then(|doc| doc.lines.iter().find(|row| row.id.0 == created).map(|row| row.text.clone())));
                        let state = &mut app.ui.script;
                        if let Some(created) = created {
                            state.selected_lines = Some((created, created));
                            state.scroll_to_line = Some(created);
                        }
                        match (created, new_text) {
                            (Some(created), Some(new_text)) => open_editor(state, created, new_text, Some(0)),
                            _ => {
                                state.edit_line = None;
                                state.edit_caret_byte = None;
                            }
                        }
                    }
                    // refused (the row limit): the editor stays open on the draft, the caret where Enter was pressed
                    None => {
                        let state = &mut app.ui.script;
                        if state.edit_line == Some(line) {
                            state.edit_caret_byte = Some(byte);
                            state.focus_editor = true;
                        }
                    }
                }
            }
            Action::PasteText { line, text, start, end } => {
                if text.len() > ScriptDocument::MAX_TEXT_BYTES {
                    app.ui.status = tl!("Pasted text exceeds the 4 MiB limit.").into();
                    continue;
                }
                let base = app.ui.script.edit_text.clone();
                let (Some(start), Some(end)) = (chars_before(&base, start), chars_before(&base, end)) else { continue };
                // Keep typing before this paste as its own edit, so one Undo removes
                // only the paste instead of also discarding the pending typed text.
                let pending = document(app).is_some_and(|doc| doc.lines.iter().find(|row| row.id.0 == line).is_some_and(|row| row.text != base));
                if pending && command(app, "script.editLine", json!({"item":app.ui.script.item,"line":line,"text":base})).is_none() {
                    continue;
                }
                if let Some(value) = command(
                    app,
                    "script.pasteText",
                    json!({"item":app.ui.script.item,"line":line,"baseText":base,"text":text,"start":start.min(end),"end":start.max(end)}),
                ) && let (Some(last), Some(text), Some(at)) = (value["endLine"].as_u64(), value["text"].as_str(), value["at"].as_u64())
                {
                    app.ui.script.text_paste_revision = Some(practice::revision(app));
                    let caret = usize::try_from(at).ok().map(|at| byte_of_char(text, at));
                    open_editor(&mut app.ui.script, last, text.to_owned(), caret);
                    app.ui.script.selected_lines = Some((last, last));
                    app.ui.script.scroll_to_line = Some(last);
                }
            }
            Action::MergeWithPrevious { line, text } => {
                if let Some(value) = command(app, "script.mergeWithPrevious", json!({"item": app.ui.script.item, "line": line, "text": text}))
                    && let (Some(previous), Some(merged), Some(caret)) = (value["line"].as_u64(), value["text"].as_str(), value["at"].as_u64())
                {
                    let caret = usize::try_from(caret).ok().map(|at| byte_of_char(merged, at));
                    open_editor(&mut app.ui.script, previous, merged.to_owned(), caret);
                    app.ui.script.selected_lines = Some((previous, previous));
                    app.ui.script.scroll_to_line = Some(previous);
                }
            }
        }
    }
}

fn import_text(app: &mut FilmcraftApp) {
    app.pick_ui_file_dialog(FileDialog::open_file(tl!("Script text"), &["txt", "md", "markdown"]), |app, paths| {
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
        let markdown = file.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown"));
        let body = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if body.len() + IMPORT_LEADING_LINES.len() > ScriptDocument::MAX_TEXT_BYTES {
            app.ui.status = tl!("Script text needs room for five leading setup lines").into();
            return;
        }
        let padded_text = format!("{IMPORT_LEADING_LINES}{body}");
        let format = if markdown { "markdown" } else { "plain" };
        if let Some(value) = command(app, "script.importText", json!({"name": name, "text": padded_text, "format": format})) {
            tabs::activate(app, value["item"].as_u64());
        }
    });
}

/// The ids of the rows of `doc` whose text holds `query`, ignoring case; none for an empty query.
fn search_matches(doc: &ScriptDocument, query: &str) -> Vec<u64> {
    let query = query.to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    doc.lines.iter().filter(|line| line.text.to_lowercase().contains(&query)).map(|line| line.id.0).collect()
}

/// Turns the shown document's identity into the content version the canvas measures by: a document that is not the
/// one shown last (another script, or an edit, which replaces the shared document) bumps `shown_revision` and rescans
/// the search results. This is the one place a document change is noticed; the session's revision does not move on an
/// in-place edit, so it cannot say this.
fn note_shown(state: &mut ScriptUi, doc: Option<&Arc<ScriptDocument>>) {
    let same = match (&state.shown_doc, doc) {
        (Some(shown), Some(doc)) => Arc::ptr_eq(shown, doc),
        (None, None) => true,
        _ => false,
    };
    if same {
        return;
    }
    state.shown_doc = doc.cloned();
    state.shown_revision = state.shown_revision.wrapping_add(1);
    state.search_results = doc.map(|doc| search_matches(doc, &state.search)).unwrap_or_default();
    state.search_result_index = state.search_result_index.min(state.search_results.len().saturating_sub(1));
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let scripts: Vec<(ItemId, String)> =
        app.session.project.items.values().filter(|item| item.as_script().is_some()).map(|item| (item.id, item.name.clone())).collect();
    // With no script open, Help's practice script shows (#5364).
    app.ui.script.shown_pass = ui.ctx().cumulative_pass_nr();
    tabs::reconcile(app);
    app.ui.script.screening = active_screening(app);
    if app.ui.script.teleprompter {
        match document(app) {
            Some(doc) => {
                note_shown(&mut app.ui.script, Some(&doc));
                teleprompter::show(app, ui, &doc, rect);
            }
            None => {
                app.ui.script.teleprompter = false;
                getting_started(ui);
            }
        }
        return;
    }
    let mut actions = Vec::new();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    Stack::new().fill().show(&mut child, |ui, _| {
        tabs::show(app, ui);
        let doc = document(app);
        note_shown(&mut app.ui.script, doc.as_ref());
        toolbar::toolbar(app, ui, &scripts, doc.as_ref(), &mut actions);
        // The document chooser can change the open script in this pass.
        let doc = document(app);
        note_shown(&mut app.ui.script, doc.as_ref());
        match doc {
            Some(doc) => canvas::content(app, ui, &doc, &mut actions),
            None => getting_started(ui),
        }
    });
    run_actions(app, ui.ctx(), actions);
    rebind_answer(app, ui.ctx());
    sync_answer(app, ui.ctx());
}

/// The empty state: the guide in the middle of the panel, its lines at a readable length.
fn getting_started(ui: &mut egui::Ui) {
    Stack::new().fill().scroll(Scroll::vertical()).show(ui, |ui, _| {
        Row::new().fill_width().align(RowAlign::Center).show(ui, |ui, _| {
            Stack::new().wrap_width(WrapWidth::Dialog).show(ui, |ui, _| guide(ui, "script.getStarted", "script.getStarted.openGuide"));
        });
    });
}

/// The steps of getting started, each a heading and its description, keyed `<prefix>.<step>` under the title keyed
/// `prefix`, with the link to the Lined Script guide keyed `link_key` and the way to mark during playback: the empty
/// state and the help popover show the same guide, and Help's practice script asks its steps. Gives whether the link
/// was clicked; the link opens the guide itself.
fn guide(ui: &mut egui::Ui, prefix: &str, link_key: &str) -> bool {
    Text::new(tl!("Get started with Lined Script")).role(TypeRole::Heading).automation_key(prefix.to_owned()).show(ui);
    let opened = Link::new(tl!("Read the Lined Script guide")).url(crate::links::LINED_SCRIPT_HELP).automation_key(link_key.to_owned()).show(ui).clicked();
    for (key, heading, _, description) in practice::guide_steps() {
        Text::new(heading).role(TypeRole::BodyStrong).show(ui);
        Text::new(description).shade(Shade::Muted).automation_key(format!("{prefix}.{key}")).show(ui);
    }
    Text::new(tl!("To mark during playback, select a candle and choose Record. Click its rows as you hear each line. Click Record again to stop."))
        .automation_key(format!("{prefix}.record"))
        .show(ui);
    opened
}

/// The review of a rebind whose replacement may be other footage.
fn rebind_prompt(practicing: bool) -> StandardPrompt {
    StandardPrompt::custom(tl!("This replacement could be different footage. Old script marks would point to the wrong frames."))
        .title(tl!("Replace take?"))
        .paragraph(if practicing { tl!("This updates matching candles in Help.") } else { tl!("This updates every matching candle in all scripts.") })
        .paragraph(tl!("Replace matching candles and clear their marks?"))
        .button(PromptChoice::Proceed, tl!("Replace and Clear Marks"))
        .button(PromptChoice::Cancel, tl!("Cancel"))
        .answer_key(PromptChoice::Proceed, "confirm")
        .automation_key("script.rebind")
        .instance("script.rebind")
}

/// Applies the rebind review's answer: Replace runs the rebind that drops the marks; Cancel or a closed prompt drops
/// the pending rebind. A prompt whose rebind is no longer pending (another script opened) is cancelled.
fn rebind_answer(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(id) = app.ui.script.rebind_prompt else { return };
    let host = crate::panels::dialogs::host(ctx);
    if app.ui.script.pending_rebind.is_none() {
        host.with(|host| {
            host.cancel_by_id(ctx, id);
        });
    }
    let Some(answer) = host.with(|host| host.take_by_id::<StandardPrompt>(id)) else { return };
    app.ui.script.rebind_prompt = None;
    let pending = app.ui.script.pending_rebind.take();
    if let (DialogResult::Ok(answer), Some((take, source))) = (answer, pending)
        && answer.choice == PromptChoice::Proceed
    {
        let item = app.ui.script.item;
        command(app, "script.rebindTake", json!({"item": item, "take": take, "source": source, "discardMarks": true, "allMatching": true}));
    }
}

/// Reveal the first script take using a selected Project item; exposed as a UI-only command.
pub fn find_source(app: &mut FilmcraftApp, source: ItemId) -> Result<Value, String> {
    let matches = source_matches(app, source);
    let Some(first) = matches.first() else {
        return Err("This clip is not linked to a script".into());
    };
    if matches.len() == 1 {
        // the open row or label edit is saved first: switching scripts drops the editor's text
        if !finish_script_fields(app) {
            return Err("The open edit could not be saved; the script was not changed.".into());
        }
        select_source_match(app, first);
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

/// Shows `entry`'s script, recording its tab in the project's view as a tab switch does, and selects the take's rows.
fn select_source_match(app: &mut FilmcraftApp, entry: &SourceMatch) {
    tabs::activate(app, Some(entry.item.0));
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

/// The colour a candle of `color` shows; `None` is the panel surface.
fn script_color(app: &FilmcraftApp, color: ScriptColor) -> Option<Srgba> {
    let rgb = |r: u8, g: u8, b: u8| Srgba::rgb(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0);
    match color {
        ScriptColor::Default => None,
        ScriptColor::White => Some(rgb(238, 238, 238)),
        ScriptColor::Gray => Some(rgb(126, 129, 135)),
        other => Some(other.label().map_or_else(|| rgb(255, 255, 255), |label| crate::panels::labels::rgba(&app.session.prefs.labels, label, None))),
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

fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_caches_survive_unrelated_edits_and_refresh_for_same_length_text_changes() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        let item = app.session.execute("script.importText", json!({"name":"Cached","text":"Needle\nOther"})).unwrap()["item"].as_u64().unwrap();
        app.ui.script.item = Some(item);
        app.ui.script.search = "needle".into();
        let ctx = egui::Context::default();
        let draw = |app: &mut FilmcraftApp| {
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 980.0))), ..Default::default() },
                |ui| {
                    show(app, ui, ui.max_rect());
                },
            );
            output.textures_delta.clear();
        };
        draw(&mut app);
        let revision = app.ui.script.shown_revision;
        let results = app.ui.script.search_results.as_ptr();
        assert_eq!(app.ui.script.search_results.len(), 1);
        app.session.execute("script.importText", json!({"name":"Unrelated","text":"Another document"})).unwrap();
        draw(&mut app);
        assert_eq!(app.ui.script.shown_revision, revision, "an unrelated edit is no new version of the shown script");
        assert_eq!(app.ui.script.search_results.as_ptr(), results, "unrelated edits must not rescan the script");
        let session_revision = app.session.revision;
        Arc::make_mut(&mut app.session.project).item_mut(ItemId(item)).unwrap().as_script_mut().unwrap().lines[0].text = "Thread".into();
        assert_eq!(app.session.revision, session_revision, "document identity must work independently of the global revision");
        draw(&mut app);
        assert_ne!(app.ui.script.shown_revision, revision, "an in-place edit of the same length is a new version");
        assert!(app.ui.script.search_results.is_empty());
    }
}
