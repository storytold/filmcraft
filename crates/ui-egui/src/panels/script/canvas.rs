//! The document shown in the lined script: rows, setups, takes and marks mapped onto the framework's script, what
//! the user does there applied to the panel's state and the project, its context menus, and the Project drop target.

use std::collections::HashMap;

use crate::drag::DragPayload;
use craft::behavior::DropOperation;
use craft::timeline::ui::{
    LinedScript, ScriptEditor, ScriptEvent, ScriptField, ScriptGeometry, ScriptHit, ScriptMargins, ScriptMarkInfo, ScriptMenu, ScriptRowInfo, ScriptSelection,
    ScriptSetupInfo, ScriptTakeInfo, ScriptTarget as MenuOn, ScriptView,
};
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::{ContentPainterCx, LineBreak};
use craft::ui::runtime::drag::{DropMark, DropTarget, DropZone, zone_target};
use craft::ui::runtime::env::Label;
use egui::{Rect, pos2};

use super::{
    Action, Arc, FilmcraftApp, ItemId, MenuAct, ScriptColor, ScriptDocument, ScriptMode, ScriptTake, Tick, candle_distance, candle_width, json, recovery,
    row_spacing, script_color, select_line, selected_range, selected_take_lines, take_by_id, thumbnail_width, toggle_offscreen, truncate,
};

enum ProjectDropTarget {
    Rebind(u64),
    Thumbnail { slate: u64, start: u64, end: u64 },
}

enum ScriptDrop {
    Object(ItemId, ProjectDropTarget, Rect),
    Rows(ItemId, usize, usize, f32, Rect, bool),
}

struct ScriptTarget<F>(F);

impl<F: Fn(&DragPayload, egui::Pos2) -> Option<ScriptDrop>> DropTarget<DragPayload> for ScriptTarget<F> {
    type Drop = ScriptDrop;

    fn accept(&self, payload: &DragPayload, at: egui::Pos2, _op: DropOperation) -> Option<ScriptDrop> {
        (self.0)(payload, at)
    }

    fn mark(&self, drop: &ScriptDrop) -> DropMark {
        match drop {
            ScriptDrop::Object(_, _, rect) | ScriptDrop::Rows(_, _, _, _, rect, _) => DropMark::Into(*rect),
        }
    }

    fn mark_node(&self, drop: &ScriptDrop) -> Option<(Arc<str>, Label)> {
        let (key, name) = match drop {
            ScriptDrop::Rows(_, _, _, _, _, true) => ("script.linkMediaPreview", tl!("Link media to this script line")),
            ScriptDrop::Rows(..) => ("script.dropPreview", tl!("Drop clip on these script lines")),
            ScriptDrop::Object(_, ProjectDropTarget::Thumbnail { .. }, _) => ("script.addCandlePreview", tl!("Add candle to this setup")),
            ScriptDrop::Object(_, ProjectDropTarget::Rebind(_), _) => ("script.rebindPreview", tl!("Reconnect matching candles")),
        };
        Some((Arc::from(key), Label::from(name)))
    }
}

/// One take's rows, colours and marks as row indexes: the storage the framework's take infos borrow.
struct TakeRows {
    id: u64,
    first: usize,
    last: usize,
    color: Option<craft::theme::color::Srgba>,
    row_colors: Vec<(usize, Option<craft::theme::color::Srgba>)>,
    offscreen: Vec<usize>,
    marks: Vec<ScriptMarkInfo>,
    number: String,
}

/// One setup: its takes, the row its thumbnail sits above, its stored place, and the take its thumbnail shows.
struct SetupRows {
    id: u64,
    anchor: usize,
    x: Option<f32>,
    caption: String,
    shown: usize,
    takes: Vec<TakeRows>,
    /// The picture its thumbnail shows (`picture_of` its shown take), found in the same pass over its takes.
    picture: Option<(ItemId, Tick)>,
}

/// The setups of `doc` in document order, each take's rows as indexes; a take whose lines are not in the script is
/// left out, and a setup left with no take with it.
fn setup_rows(app: &FilmcraftApp, doc: &ScriptDocument, indices: &HashMap<u64, usize>) -> Vec<SetupRows> {
    let mut setups = Vec::with_capacity(doc.slates.len());
    for slate in &doc.slates {
        let mut takes = Vec::with_capacity(slate.takes.len());
        let mut shown = 0;
        let mut caption = String::new();
        for (ordinal, take) in slate.takes.iter().enumerate() {
            let (Some(&first), Some(&last)) = (indices.get(&take.start_line.0), indices.get(&take.end_line.0)) else { continue };
            if app.ui.script.selected_take == Some(take.id.0) || takes.is_empty() {
                shown = takes.len();
                caption.clone_from(&take.source_name);
            }
            // The take number is the source's own Take metadata, else the candle's place under the thumbnail.
            let number = take
                .source
                .and_then(|id| super::practice::source_session(app, id).project.item(id))
                .and_then(|item| item.metadata.get("Take"))
                .and_then(|value| value.trim().parse::<u32>().ok())
                .map_or_else(|| (ordinal + 1).to_string(), |value| value.to_string());
            takes.push(TakeRows {
                id: take.id.0,
                first,
                last,
                color: script_color(app, take.color),
                row_colors: take.line_colors.iter().filter_map(|entry| Some((*indices.get(&entry.line.0)?, script_color(app, entry.color)))).collect(),
                offscreen: take.offscreen_lines.iter().filter_map(|line| indices.get(&line.0).copied()).collect(),
                marks: take.marks.iter().filter_map(|mark| Some(ScriptMarkInfo::new(mark.id.0, *indices.get(&mark.line.0)?))).collect(),
                number,
            });
        }
        let Some(first_row) = takes.iter().map(|take| take.first.min(take.last)).min() else { continue };
        let anchor = slate.thumbnail_line.and_then(|line| indices.get(&line.0).copied()).unwrap_or(first_row);
        // the take `shown_take` gives, without a second search of the setups
        let picture = slate
            .takes
            .iter()
            .find(|take| app.ui.script.selected_take == Some(take.id.0))
            .or_else(|| slate.takes.first())
            .and_then(|take| picture_of(app, doc, take));
        setups.push(SetupRows { id: slate.id.0, anchor, x: slate.thumbnail_x, caption, shown, takes, picture });
    }
    setups
}

/// The take a setup's thumbnail shows: the selected one of its takes, else its first.
fn shown_take<'d>(app: &FilmcraftApp, doc: &'d ScriptDocument, slate: u64) -> Option<&'d ScriptTake> {
    let slate = doc.slates.iter().find(|candidate| candidate.id.0 == slate)?;
    slate.takes.iter().find(|take| app.ui.script.selected_take == Some(take.id.0)).or_else(|| slate.takes.first())
}

/// The source frame a take's thumbnail shows: its own thumbnail time, its first visible mark, else the start of its
/// source; with the item the picture comes from.
fn picture_of(app: &FilmcraftApp, doc: &ScriptDocument, take: &ScriptTake) -> Option<(ItemId, Tick)> {
    let project = &super::practice::source_session(app, take.source?).project;
    let source = project.item(take.source?)?;
    let resolved = project.resolve_media(source.id);
    let item = resolved.map_or(source.id, |value| value.0);
    let time = take
        .thumbnail_time
        .or_else(|| doc.first_visible_mark_time(take))
        .unwrap_or_else(|| resolved.and_then(|(_, _, span)| span.map(|range| range.start)).unwrap_or(Tick::ZERO));
    Some((item, time))
}

pub(super) fn content(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: &Arc<ScriptDocument>, actions: &mut Vec<Action>) {
    let indices: HashMap<u64, usize> = doc.lines.iter().enumerate().map(|(index, line)| (line.id.0, index)).collect();
    // A coverage trim keeps annotations in the model, but a selected mark stops being selected as soon as its row is
    // hidden.
    let visible_mark = |take_id: u64, mark_id: u64| {
        doc.take(filmcraft_project::ScriptTakeId(take_id)).is_some_and(|take| {
            let Some((&start, &end)) = indices.get(&take.start_line.0).zip(indices.get(&take.end_line.0)) else { return false };
            take.marks.iter().any(|mark| mark.id.0 == mark_id && indices.get(&mark.line.0).is_some_and(|row| (start..=end).contains(row)))
        })
    };
    if app.ui.script.selected_mark.is_some_and(|mark| app.ui.script.selected_take.is_none_or(|take| !visible_mark(take, mark))) {
        app.ui.script.selected_mark = None;
    }
    let hide_pages = app.ui.script.hide_page_numbers;
    let pages: Vec<Option<String>> = doc.lines.iter().map(|line| line.page.as_deref().filter(|_| !hide_pages).map(|page| truncate(page, 3))).collect();
    let social = doc.mode == ScriptMode::SocialMedia;
    let rows: Vec<ScriptRowInfo<'_>> = doc
        .lines
        .iter()
        .zip(&pages)
        .map(|(line, page)| {
            let scene = if social { line.role.as_deref() } else { line.scene.as_deref() };
            ScriptRowInfo::new(line.id.0, &line.text).scene(scene).page(page.as_deref())
        })
        .collect();
    let setup_data = setup_rows(app, doc, &indices);
    // A recording pass makes its take's rows timing buttons.
    let recording = app.ui.script.screening.filter(|pass| pass.recording).map(|pass| pass.take());
    // Help staggers its examples in two lanes beside its text.
    let practicing = app.ui.script.item.is_none();
    let setups: Vec<ScriptSetupInfo<'_>> = setup_data
        .iter()
        .enumerate()
        .map(|(index, setup)| {
            let takes = setup
                .takes
                .iter()
                .map(|take| {
                    ScriptTakeInfo::new(take.id, take.first, take.last, take.number.clone())
                        .color(take.color)
                        .row_colors(&take.row_colors)
                        .offscreen(&take.offscreen)
                        .marks(&take.marks)
                        .timing(recording == Some(take.id))
                })
                .collect();
            let info = ScriptSetupInfo::new(setup.id, setup.anchor, takes).x(setup.x).caption(setup.caption.clone()).shown(setup.shown);
            if practicing { info.lane(index % 2) } else { info }
        })
        .collect();
    // Thumbnails are fetched before the show, which holds the panel's state; the component paints what was fetched.
    // Which setups are in view is known only from the show's geometry: the component paints only the thumbnails in
    // view, so the setups it painted last pass are the ones whose textures are asked for (`app.thumbnail` returns a
    // cached texture after the first). A setup that comes into view gets its picture a pass later.
    let width = thumbnail_width(&app.ui.script).round() as u32;
    let in_view = std::mem::take(&mut app.ui.script.thumbnails_in_view);
    let wanted: Vec<(u64, ItemId, Tick)> =
        setup_data.iter().filter(|setup| in_view.contains(&setup.id)).filter_map(|setup| setup.picture.map(|(item, time)| (setup.id, item, time))).collect();
    // An example clip of Help draws from Help's private project.
    let textures: HashMap<u64, (egui::TextureId, egui::Vec2)> = wanted
        .into_iter()
        .filter_map(|(setup, item, time)| {
            let picture = match super::practice::examples(app, item) {
                Some(examples) => app.thumbnail_in(ui.ctx(), examples, item, time, width, 0),
                None => app.thumbnail(ui.ctx(), item, time, width),
            };
            Some((setup, picture?))
        })
        .collect();
    let painted = std::cell::Cell::new(Vec::new());
    let paint = |setup: u64, cx: &ContentPainterCx<'_>, rect: Rect| {
        let mut seen = painted.take();
        seen.push(setup);
        painted.set(seen);
        if let Some((texture, size)) = textures.get(&setup) {
            cx.picture(*texture, crate::panels::monitor::fit(rect, size.x, size.y), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), 0.0);
        }
    };
    let state = &app.ui.script;
    let range = selected_range(doc, state.selected_lines);
    let rows_selected = state.selected_lines.and_then(|(anchor, focus)| Some((*indices.get(&anchor)?, *indices.get(&focus)?)));
    let mut chosen = state.selected_section_slates.clone();
    if let Some(slate) = state.selected_slate.filter(|slate| !chosen.contains(slate)) {
        chosen.push(slate);
    }
    let selection = ScriptSelection::default().rows(rows_selected).take(state.selected_take).mark(state.selected_mark).setups(&chosen);
    let defaults = ScriptView::default();
    let view = ScriptView::default()
        .text_size(state.font_size.unwrap_or(defaults.text_size))
        .thumbnail_width(thumbnail_width(state))
        .stripes(state.show_row_colors.unwrap_or(defaults.stripes))
        .numbers(state.show_line_numbers.unwrap_or(defaults.numbers))
        .margins(ScriptMargins::new(state.text_inset, state.text_column_width))
        .row_spacing(Some(f32::from(row_spacing(state))))
        .candle_width(Some(candle_width(state)))
        .candle_distance(Some(f32::from(candle_distance(state))))
        .pin_setups(state.keep_thumbnails_visible);
    let reveal = state.scroll_to_line.and_then(|line| indices.get(&line).copied());
    let revision = state.shown_revision;
    let focus = state.focus_editor;
    let editing = if let Some(line) = state.edit_line {
        Some((ScriptField::Text, line))
    } else if let Some(line) = state.edit_scene {
        Some((ScriptField::Scene, line))
    } else {
        state.edit_page.map(|line| (ScriptField::Page, line))
    };
    let editing = editing.and_then(|(field, line)| Some((field, line, *indices.get(&line)?)));
    let text_before = app.ui.script.edit_text.clone();
    let script = &mut app.ui.script;
    let editor = match editing {
        Some((ScriptField::Text, _, row)) => {
            let caret = script.edit_caret_byte.get_or_insert(script.edit_text.len());
            Some(ScriptEditor::new(row, ScriptField::Text, Bind::bound(&mut script.edit_text)).caret(Bind::bound(caret)).focus(focus))
        }
        Some((ScriptField::Scene, _, row)) => Some(ScriptEditor::new(row, ScriptField::Scene, Bind::bound(&mut script.scene_text)).focus(focus)),
        Some((field, _, row)) => Some(ScriptEditor::new(row, field, Bind::bound(&mut script.page_text)).focus(focus)),
        None => None,
    };
    let out = LinedScript::new(tl!("Script"), &rows, &setups, &selection, Bind::bound(&mut script.take_scroll))
        .rows_scroll(Bind::bound(&mut script.rows_scroll))
        .view(view)
        .revision(revision)
        .editor(editor)
        .reveal(reveal)
        .pictures(&paint)
        .automation_key("script")
        .show(ui);
    let mut painted = painted.take();
    painted.sort_unstable();
    painted.dedup();
    // a thumbnail in view whose texture was not asked for this pass asks on the next
    if painted.iter().any(|setup| !in_view.contains(setup)) {
        ui.ctx().request_repaint();
    }
    app.ui.script.thumbnails_in_view = painted;
    // The focus request went to the field in the pass that showed it; a row out of view shows none yet.
    if out.editor.is_some() {
        app.ui.script.focus_editor = false;
    }
    if reveal.is_some() {
        app.ui.script.scroll_to_line = None;
    }
    if let Some(editing) = editing
        && let Some(response) = out.editor.as_ref()
    {
        finish_editor(app, doc, editing, &text_before, response, actions);
    }
    let anchors: HashMap<u64, usize> = setup_data.iter().map(|setup| (setup.id, setup.anchor)).collect();
    for event in out.events.iter().cloned() {
        apply_event(app, doc, &anchors, event, actions);
    }
    if let Some(menu) = out.menu.as_ref() {
        show_menu(app, ui, doc, menu, actions);
    }
    project_drop(app, ui, doc, &out.geometry, range, actions);
}

/// What the row editor reported: a line break goes to the host's split, join or paste; leaving the field commits
/// the text as one edit when it changed, and closes the editor. A label editor commits on Enter or on leaving.
/// `editing` is the field, the line id and the row index of the editor shown; `text_before` its text before the pass.
fn finish_editor(
    app: &mut FilmcraftApp,
    doc: &ScriptDocument,
    editing: (ScriptField, u64, usize),
    text_before: &str,
    response: &craft::ui::contract::EditResponse<String>,
    actions: &mut Vec<Action>,
) {
    let (field, line, row) = editing;
    let state = &mut app.ui.script;
    if field != ScriptField::Text {
        if response.escaped {
            state.edit_scene = None;
            state.edit_page = None;
        } else if response.submitted || response.text_lost_focus {
            if let Some(stored) = doc.lines.get(row).filter(|stored| stored.id.0 == line) {
                let typed = if field == ScriptField::Scene { state.scene_text.trim() } else { state.page_text.trim() };
                if field == ScriptField::Scene && doc.mode == ScriptMode::SocialMedia {
                    let role = (!typed.is_empty()).then_some(typed);
                    if role != stored.role.as_deref() {
                        actions.push(Action::Command("script.setRole", json!({"item": state.item, "line": line, "role": role})));
                    }
                } else {
                    let typed = (!typed.is_empty()).then_some(typed);
                    let (scene, page) = if field == ScriptField::Scene { (typed, stored.page.as_deref()) } else { (stored.scene.as_deref(), typed) };
                    if scene != stored.scene.as_deref() || page != stored.page.as_deref() {
                        actions.push(Action::Command("script.setLabel", json!({"item": state.item, "line": line, "scene": scene, "page": page})));
                    }
                }
            }
            state.edit_scene = None;
            state.edit_page = None;
        }
        return;
    }
    if state.edit_text != text_before {
        state.text_paste_revision = None;
    }
    match &response.line_break {
        // the editor stays open until the split is made: a refused split keeps the draft
        Some(LineBreak::Split { at, .. }) => {
            actions.push(Action::SplitLine { line, text: state.edit_text.clone(), at: *at });
        }
        Some(LineBreak::JoinPrevious) if row > 0 => {
            actions.push(Action::MergeWithPrevious { line, text: state.edit_text.clone() });
        }
        Some(LineBreak::Paste { text, selection, .. }) => {
            actions.push(Action::PasteText { line, text: text.clone(), start: selection.start, end: selection.end });
        }
        _ if response.escaped => {
            state.edit_line = None;
            state.edit_caret_byte = None;
        }
        // a changed text closes the editor once it is saved; a refused save keeps the draft open
        _ if response.text_lost_focus => {
            if doc.lines.get(row).is_some_and(|stored| stored.id.0 == line && stored.text != state.edit_text) {
                actions.push(Action::CommitLine { line, text: state.edit_text.clone() });
            } else {
                state.edit_line = None;
                state.edit_caret_byte = None;
            }
        }
        _ => {}
    }
}

/// The slate holding `take`.
fn slate_of(doc: &ScriptDocument, take: u64) -> Option<u64> {
    doc.slates.iter().find(|slate| slate.takes.iter().any(|candidate| candidate.id.0 == take)).map(|slate| slate.id.0)
}

/// Applies one thing the user did in the script, as production's click and drag rules do.
fn apply_event(app: &mut FilmcraftApp, doc: &ScriptDocument, anchors: &HashMap<u64, usize>, event: ScriptEvent, actions: &mut Vec<Action>) {
    let item = app.ui.script.item;
    let state = &mut app.ui.script;
    match event {
        ScriptEvent::SelectRows { anchor, focus, .. } => {
            let (Some(from), Some(to)) = (doc.lines.get(anchor), doc.lines.get(focus)) else { return };
            select_line(state, to, false);
            state.selected_lines = Some((from.id.0, to.id.0));
            state.clear_object_selection();
        }
        ScriptEvent::ClearRows => {
            state.selected_lines = None;
            state.clear_object_selection();
        }
        ScriptEvent::ClickTake { take, row, extend, .. } => {
            let (Some(line), Some(info)) = (doc.lines.get(row), take_by_id(doc, Some(take))) else { return };
            let coverage = doc.line_range(info.start_line, info.end_line);
            // Shift extends from the anchor only while the anchor lies inside this take's rows.
            let keeps = extend
                && state.selected_take == Some(take)
                && state.selected_lines.is_some_and(|(anchor, _)| {
                    doc.lines.iter().position(|line| line.id.0 == anchor).zip(coverage).is_some_and(|(at, (start, end))| (start..=end).contains(&at))
                });
            let anchor = if keeps { state.selected_lines.map_or(line.id.0, |pair| pair.0) } else { line.id.0 };
            state.selected_slate = slate_of(doc, take);
            state.selected_thumbnail = None;
            state.selected_take = Some(take);
            state.selected_lines = Some((anchor, line.id.0));
            state.selected_mark = None;
        }
        ScriptEvent::TimeRow { take, row, .. } => {
            // A recording pass times the clicked row: it is selected, and its mark is added or retimed.
            let Some(line) = doc.lines.get(row) else { return };
            state.selected_slate = slate_of(doc, take);
            state.selected_thumbnail = None;
            state.selected_take = Some(take);
            state.selected_lines = Some((line.id.0, line.id.0));
            state.selected_mark = None;
            actions.push(Action::AddMarkAtSelection);
        }
        ScriptEvent::OpenTake { take, row, .. } => {
            if let Some(line) = doc.lines.get(row) {
                actions.push(Action::CueLine { take, line: line.id.0 });
            }
        }
        ScriptEvent::ClickEdge { take, top, extend, .. } => {
            let Some(info) = take_by_id(doc, Some(take)) else { return };
            let line = if top { info.start_line.0 } else { info.end_line.0 };
            let keeps = extend && state.selected_take == Some(take);
            let anchor = if keeps { state.selected_lines.map_or(line, |pair| pair.0) } else { line };
            state.selected_slate = slate_of(doc, take);
            state.selected_thumbnail = None;
            state.selected_take = Some(take);
            state.selected_lines = Some((anchor, line));
            state.selected_mark = None;
        }
        ScriptEvent::ClickMark { take, mark, extend, .. } => {
            let Some(line) = take_by_id(doc, Some(take))
                .and_then(|info| info.marks.iter().find(|candidate| candidate.id.0 == mark))
                .and_then(|found| doc.lines.iter().find(|line| line.id == found.line))
            else {
                return;
            };
            let same_take = state.selected_take == Some(take);
            state.selected_slate = slate_of(doc, take);
            state.selected_thumbnail = None;
            state.selected_take = Some(take);
            if extend {
                select_line(state, line, same_take);
            } else {
                select_line(state, line, false);
                state.selected_mark = Some(mark);
                actions.push(Action::CueMark { take, mark, focus_source: false });
            }
        }
        ScriptEvent::OpenMark { take, mark, .. } => actions.push(Action::CueMark { take, mark, focus_source: true }),
        ScriptEvent::ClickSetup { setup, .. } => {
            state.selected_slate = Some(setup);
            state.selected_thumbnail = Some(setup);
            state.selected_mark = None;
            if let Some(slate) = doc.slates.iter().find(|slate| slate.id.0 == setup)
                && !slate.takes.iter().any(|take| state.selected_take == Some(take.id.0))
            {
                state.selected_take = slate.takes.first().map(|take| take.id.0);
            }
            state.thumbnail_shuttle_count = 0;
        }
        ScriptEvent::OpenSetup { setup, .. } => {
            let shown = shown_take(app, doc, setup);
            match shown.and_then(|take| Some((take.source?, take))) {
                Some((source, take)) => {
                    actions.push(Action::CueThumbnail { source, time: take.thumbnail_time.or_else(|| doc.first_visible_mark_time(take)) });
                }
                None => app.ui.status = tl!("Reattach this candle's source first.").into(),
            }
        }
        ScriptEvent::EditRow { row, .. } => {
            if let Some(line) = doc.lines.get(row) {
                super::open_editor(state, line.id.0, line.text.clone(), None);
            }
        }
        ScriptEvent::EditLabel { row, field, .. } => {
            let Some(line) = doc.lines.get(row) else { return };
            select_line(state, line, false);
            state.edit_line = None;
            if field == ScriptField::Scene {
                state.scene_text =
                    if doc.mode == ScriptMode::SocialMedia { line.role.clone().unwrap_or_default() } else { line.scene.clone().unwrap_or_default() };
                state.edit_scene = Some(line.id.0);
                state.edit_page = None;
            } else {
                state.page_text = line.page.clone().unwrap_or_default();
                state.edit_page = Some(line.id.0);
                state.edit_scene = None;
            }
            state.focus_editor = true;
        }
        ScriptEvent::Lasso { first, last, setups, .. } => {
            if let (Some(first), Some(last)) = (doc.lines.get(first), doc.lines.get(last)) {
                state.selected_lines = Some((first.id.0, last.id.0));
                state.selected_section_slates = setups;
            }
        }
        ScriptEvent::Edge { take, top, row, .. } => {
            let (Some(line), Some(info)) = (doc.lines.get(row), take_by_id(doc, Some(take))) else { return };
            let (start, end) = if top { (line.id.0, info.end_line.0) } else { (info.start_line.0, line.id.0) };
            actions.push(Action::Command("script.setCoverage", json!({"item": item, "take": take, "startLine": start, "endLine": end})));
        }
        ScriptEvent::Mark { take, mark, row, .. } => {
            if let Some(line) = doc.lines.get(row) {
                actions.push(Action::Command("script.moveMark", json!({"item": item, "take": take, "mark": mark, "line": line.id.0})));
            }
        }
        ScriptEvent::Setup { setup, row, x, group, .. } => {
            let x = if x.is_finite() { x.clamp(0.0, ScriptDocument::MAX_THUMBNAIL_X) } else { 0.0 };
            if group {
                let Some(&anchor) = anchors.get(&setup) else { return };
                let delta = row as i64 - anchor as i64;
                actions.push(Action::Command("script.shiftSlate", json!({"item": item, "slate": setup, "delta": delta, "x": x})));
            } else if let Some(line) = doc.lines.get(row) {
                actions.push(Action::Command("script.moveThumbnail", json!({"item": item, "slate": setup, "line": line.id.0, "x": x})));
            }
        }
        ScriptEvent::Margins(margins) => {
            state.text_inset = margins.inset;
            state.text_column_width = margins.wrap;
        }
        _ => {}
    }
}

/// Shows `entries` as rows of the open menu level, keyed as their entries are, and gives the value of the one that ran.
fn entry_items(ui: &mut egui::Ui, entries: &[Entry<MenuAct>]) -> Option<MenuAct> {
    let mut ran = None;
    for entry in entries {
        if entry.is_separator() {
            Divider::horizontal().show(ui);
            continue;
        }
        let mut row = MenuItem::new(entry.label().clone()).enabled(entry.is_enabled());
        if let Some(key) = entry.full_key_text() {
            row = row.automation_key(key.to_owned());
        }
        if let Some(why) = entry.why_disabled().or(entry.description_text()) {
            row = row.tooltip(why.clone());
        }
        if row.show(ui).ran {
            ran = entry.value().cloned();
        }
    }
    ran
}

/// The context menu the script asked for, built from what it is on.
fn show_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: &ScriptDocument, menu: &ScriptMenu, actions: &mut Vec<Action>) {
    let picked = match menu.on {
        MenuOn::Row(row) => doc.lines.get(row).and_then(|line| {
            let entries = [
                Entry::new(MenuAct::EditLine(line.id.0), tl!("Edit Line")),
                Entry::new(MenuAct::InsertBelow(line.id.0), tl!("Insert Line Below")),
                Entry::new(MenuAct::DeleteLine(line.id.0), tl!("Delete Line")),
            ];
            Menu::context(tl!("Script line"), &menu.opener).pick(ui, &entries).picked
        }),
        MenuOn::Take { take, .. } => take_by_id(doc, Some(take)).and_then(|take| take_menu(app, ui, doc, take, &menu.opener)),
        MenuOn::Mark { take, mark, .. } => {
            let entries = [Entry::new(MenuAct::DeleteMark { take, mark }, tl!("Delete Mark"))];
            Menu::context(tl!("Script mark"), &menu.opener).pick(ui, &entries).picked
        }
        MenuOn::Setup(setup) => {
            let mut entries = shown_take(app, doc, setup).map(|take| recovery::source_entries(app, take)).unwrap_or_default();
            let last = doc.slates.iter().find(|slate| slate.id.0 == setup).and_then(|slate| slate.takes.last());
            if last.is_some_and(|take| take.source.is_some()) {
                entries.push(Entry::new(MenuAct::AddCandle(setup), tl!("Add Another Candle")));
            }
            Menu::context(tl!("Setup"), &menu.opener).pick(ui, &entries).picked
        }
        _ => None,
    };
    if let Some(act) = picked {
        apply_menu(app, doc, act, actions);
    }
}

/// A candle's menu: Move Left and Right among several takes, the source rows, Candle Color, and Mark or Clear
/// Offscreen over the selected rows of the take.
fn take_menu(app: &FilmcraftApp, ui: &mut egui::Ui, doc: &ScriptDocument, take: &ScriptTake, opener: &egui::Response) -> Option<MenuAct> {
    let id = take.id.0;
    let mut moves = Vec::new();
    if let Some(slate) = doc.slates.iter().find(|slate| slate.takes.iter().any(|candidate| candidate.id == take.id))
        && slate.takes.len() > 1
    {
        let index = slate.takes.iter().position(|candidate| candidate.id == take.id).unwrap_or(0);
        moves.push(Entry::new(MenuAct::MoveTake(id, -1), tl!("Move Left")).full_key(format!("script.take.{id}.moveLeft")).enabled(index > 0));
        moves.push(
            Entry::new(MenuAct::MoveTake(id, 1), tl!("Move Right")).full_key(format!("script.take.{id}.moveRight")).enabled(index + 1 < slate.takes.len()),
        );
        moves.push(Entry::separator());
    }
    let sources = recovery::source_entries(app, take);
    let ids = selected_take_lines(doc, &app.ui.script, take);
    let offscreen: Vec<Entry<MenuAct>> = if ids.is_empty() {
        Vec::new()
    } else {
        let all = ids.iter().all(|line| take.offscreen_lines.contains(line));
        vec![Entry::new(MenuAct::Offscreen(id), if all { tl!("Clear Offscreen") } else { tl!("Mark Offscreen") })]
    };
    let mut picked = None;
    let _ = Menu::context(tl!("Candle"), opener).show(ui, |ui, _| {
        picked = entry_items(ui, &moves).or(picked.take());
        picked = entry_items(ui, &sources).or(picked.take());
        Menu::submenu_row_keyed(ui, tl!("Candle Color"), format!("script.take.{id}.color"), true, None, |ui, _| {
            for color in ScriptColor::ALL {
                if MenuItem::new(crate::i18n::t(color.name())).check(take.color == color).show(ui).ran {
                    picked = Some(MenuAct::Color(id, color));
                }
            }
        });
        picked = entry_items(ui, &offscreen).or(picked.take());
    });
    picked
}

/// Runs a context menu row.
fn apply_menu(app: &mut FilmcraftApp, doc: &ScriptDocument, act: MenuAct, actions: &mut Vec<Action>) {
    let item = app.ui.script.item;
    match act {
        MenuAct::EditLine(line) => {
            if let Some(stored) = doc.lines.iter().find(|stored| stored.id.0 == line) {
                super::open_editor(&mut app.ui.script, line, stored.text.clone(), None);
            }
        }
        MenuAct::InsertBelow(line) => actions.push(Action::Command("script.insertLine", json!({"item": item, "after": line, "text": ""}))),
        MenuAct::DeleteLine(line) => actions.push(Action::Command("script.deleteLine", json!({"item": item, "line": line}))),
        MenuAct::MoveTake(take, direction) => {
            actions.push(Action::Command("script.moveTake", json!({"item": item, "take": take, "direction": direction})));
        }
        MenuAct::FindInProject(source) => actions.push(Action::FindInProject(source)),
        MenuAct::RebindSelected(take) => {
            if let Some(source) = recovery::selected_source(app) {
                actions.push(Action::Rebind { take, source: source.0 });
            }
        }
        MenuAct::Color(take, color) => {
            actions.push(Action::Command("script.setTakeStyle", json!({"item": item, "take": take, "color": color.name()})));
        }
        MenuAct::Offscreen(take) => {
            if let Some(take) = take_by_id(doc, Some(take)) {
                let ids = selected_take_lines(doc, &app.ui.script, take);
                if !ids.is_empty() {
                    toggle_offscreen(app, take, ids, actions);
                }
            }
        }
        MenuAct::DeleteMark { take, mark } => actions.push(Action::Command("script.deleteMark", json!({"item": item, "take": take, "mark": mark}))),
        MenuAct::AddCandle(slate) => {
            if let Some(last) = doc.slates.iter().find(|candidate| candidate.id.0 == slate).and_then(|slate| slate.takes.last())
                && let Some(source) = last.source
            {
                actions.push(Action::Command(
                    "script.addTake",
                    json!({"item": item, "slate": slate, "source": source.0, "startLine": last.start_line.0, "endLine": last.end_line.0}),
                ));
            }
        }
    }
}

/// Explicit thumbnail targets and missing sources precede row-range setup creation, in the order the script's parts
/// take presses (the topmost thumbnail, then the candle on top).
fn project_object_drop_target(
    app: &FilmcraftApp,
    doc: &ScriptDocument,
    geometry: &ScriptGeometry,
    at: egui::Pos2,
    selected_rows: bool,
) -> Option<(ProjectDropTarget, Rect)> {
    let hit = geometry.hit(at)?;
    let rect = geometry.hit_rect(hit)?;
    match hit {
        ScriptHit::Setup(setup) => {
            let shown = shown_take(app, doc, setup)?;
            let last = doc.slates.iter().find(|slate| slate.id.0 == setup)?.takes.last()?;
            let target = if recovery::needs_rebind(app, shown) {
                ProjectDropTarget::Rebind(shown.id.0)
            } else {
                ProjectDropTarget::Thumbnail { slate: setup, start: last.start_line.0, end: last.end_line.0 }
            };
            Some((target, rect))
        }
        ScriptHit::Take { take, .. } => {
            let take = take_by_id(doc, Some(take))?;
            // Selected rows anchor the new setup, so a take that needs no rebind is no target; without a selection a
            // drop on any take rebinds it.
            (!selected_rows || recovery::needs_rebind(app, take)).then_some((ProjectDropTarget::Rebind(take.id.0), rect))
        }
        _ => None,
    }
}

/// The Project drop target over the script's body: a thumbnail or a candle that takes the clip, else the selected
/// rows (or the row under the pointer) for a new setup at the pointer's place across the take columns.
fn project_drop(app: &FilmcraftApp, ui: &egui::Ui, doc: &ScriptDocument, geometry: &ScriptGeometry, range: Option<(usize, usize)>, actions: &mut Vec<Action>) {
    let body = geometry.body();
    let target = ScriptTarget(|payload: &DragPayload, at: egui::Pos2| {
        let source = match payload {
            DragPayload::Item(items) => *items.first()?,
            DragPayload::Source(source) => source.item,
            _ => return None,
        };
        if doc.lines.is_empty() {
            return None;
        }
        if let Some((object, rect)) = project_object_drop_target(app, doc, geometry, at, range.is_some()) {
            return Some(ScriptDrop::Object(source, object, rect.intersect(body)));
        }
        let row = geometry.row_at(at.y)?;
        // In Social Media mode dropping on a row links that row; Lined mode keeps adding a take over the selection.
        let social = doc.mode == ScriptMode::SocialMedia;
        let (first, last) = if social { (row, row) } else { range.unwrap_or((row, row)) };
        let rect = geometry.rows_rect(first, last)?.intersect(body);
        let x = geometry.x_share(at.x).clamp(0.0, ScriptDocument::MAX_THUMBNAIL_X);
        Some(ScriptDrop::Rows(source, first, last, x, rect, social))
    });
    let item = app.ui.script.item;
    match zone_target::<DragPayload, _>(ui, ui.scope_id().with("script-project-drop"), DropZone::new(ui.layer_id(), body), &target) {
        Some(ScriptDrop::Object(source, ProjectDropTarget::Rebind(take), _)) => actions.push(Action::Rebind { take, source: source.0 }),
        Some(ScriptDrop::Object(source, ProjectDropTarget::Thumbnail { slate, start, end }, _)) => {
            let (start, end) = range.and_then(|(a, b)| doc.lines.get(a).zip(doc.lines.get(b))).map_or((start, end), |(a, b)| (a.id.0, b.id.0));
            actions.push(Action::Command("script.addTake", json!({"item": item, "slate": slate, "source": source.0, "startLine": start, "endLine": end})));
        }
        Some(ScriptDrop::Rows(source, start, end, x, _, social)) => {
            if social {
                if let Some(line) = doc.lines.get(start) {
                    actions.push(Action::LinkMedia { line: line.id.0, source: source.0 });
                }
            } else if let (Some(a), Some(b)) = (doc.lines.get(start), doc.lines.get(end)) {
                actions.push(Action::Command("script.addTake", json!({"item": item, "source": source.0, "startLine": a.id.0, "endLine": b.id.0, "x": x})));
            }
        }
        None => {}
    }
}
