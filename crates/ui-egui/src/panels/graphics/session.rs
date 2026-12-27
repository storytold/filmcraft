//! In-place editing of a graphic text layer.

use std::ops::Range;
use std::sync::Arc;

use craft::behavior::kurbo::Point;
use craft::text::ui::editor::{CaretAffinity, CaretLine, EditKind, EditorMode, HostLine, HostRun, TextEditor, TextEditorHost, TextReplacement, TextSelection};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::focus::FocusRequest;
use filmcraft_project::graphic::TextProps;
use filmcraft_text::layout::Layout;
use serde_json::{Value, json};

use super::layer_identity::{current_layer_identity, current_layer_text, layer_fingerprint};
use super::{Affine, ClipId, FilmcraftApp, GfxEdit, ItemKind, ParamValue, Session, Vec2, eval_layer, graphic, layer_indices, layer_matrix, text_layout};
use crate::dock::PanelKind;
use crate::state::MadeLayer;

/// Start editing the specified layer with a selection in character offsets.
pub(crate) fn start(app: &mut FilmcraftApp, clip: u64, layer: usize, sel: TextSelection) {
    let (layer, created) = take_over(app, clip, layer);
    let Some((uid, fingerprint)) = current_layer_identity(&app.session, clip, layer) else { return };
    app.ui.gfx_edit = Some(GfxEdit {
        clip,
        layer,
        caret: sel.caret,
        anchor: sel.anchor,
        upstream: sel.affinity == CaretAffinity::Upstream,
        uid,
        fingerprint,
        panel: Some(app.ui.focused),
        focus: true,
        focus_passes: 0,
        epoch: Some(app.session.document_epoch),
        created,
    });
}

/// Before an edit starts on `layer` of `clip`: an edit of that same layer, wherever a reorder put it, hands on what the
/// Type tool made; any other (of another layer, or of a project replaced since) is ended, so its empty title goes.
/// Returns the layer's place after that, and what was handed on.
fn take_over(app: &mut FilmcraftApp, clip: u64, layer: usize) -> (usize, Option<MadeLayer>) {
    let epoch = Some(app.session.document_epoch);
    let same = |running: &&GfxEdit| running.clip == clip && running.epoch == epoch && resolve_layer(&app.session, running).is_some_and(|(at, ..)| at == layer);
    if let Some(running) = app.ui.gfx_edit.as_ref().filter(same) {
        return (layer, running.created.clone());
    }
    let uid = current_layer_identity(&app.session, clip, layer).map_or(0, |(uid, _)| uid);
    end(app);
    // a removed layer moves the ones in front of it down a place
    let moved = (0..=layer).find(|&at| uid != 0 && current_layer_identity(&app.session, clip, at).is_some_and(|(found, _)| found == uid));
    (moved.unwrap_or(layer), None)
}

/// Keep the edited text and end the session. A layer the Type tool made that ends its session with no text goes, with
/// the clip made for it. While only the session's own steps are on top of the history they are taken back, and neither
/// undo nor redo keeps them. With another edit on top the layer is deleted as a step of its own, and that edit stays:
/// the clip goes with its only layer unless another clip is linked to it, and the selection is kept.
pub(crate) fn end(app: &mut FilmcraftApp) {
    let Some(edit) = app.ui.gfx_edit.take() else { return };
    let Some(made) = &edit.created else { return };
    if edit.epoch != Some(app.session.document_epoch) {
        return;
    }
    let Some((layer, alone)) = empty_text_layer(&app.session, &edit) else { return };
    if made.on_top(&app.session) {
        // every redo step left was undone from on top of the title, so it would bring the title back
        if app.session.revert_to(made.before) > 0 {
            app.session.history.delete_redoable();
        }
        return;
    }
    delete_keeping_selection(app, edit.clip, layer, alone);
}

/// Delete layer `layer` of `clip`, or the whole clip when `alone`. Both commands let go of the selection, which by now
/// is often what the user picked next, so what is left of it is selected again.
fn delete_keeping_selection(app: &mut FilmcraftApp, clip: u64, layer: usize, alone: bool) {
    let selection = app.session.state.selection.clone();
    let mut layers = app.session.state.graphic_layers.clone();
    // the selected layers are those of the selected graphic: in this clip, the ones in front move down a place
    if super::selected_graphic(app).is_some_and(|(selected, _)| selected.0 == clip) {
        layers.retain(|&at| at != layer);
        for at in &mut layers {
            if *at > layer {
                *at -= 1;
            }
        }
    }
    let (command, params) = if alone { ("edit.clear", json!({"clips": [clip]})) } else { ("graphics.deleteLayer", json!({"clip": clip, "layer": layer})) };
    if let Err(error) = app.session.execute(command, params) {
        app.ui.status = error.to_string();
        return;
    }
    let sequence = app.session.active_sequence();
    let left = selection.into_iter().filter(|selected| sequence.is_some_and(|seq| seq.find_item(*selected).is_some())).collect();
    app.session.state.selection = left;
    app.session.state.graphic_layers = layers;
}

/// The session's layer while it has no text at any time and its track is not locked: its place among the clip's layers,
/// and whether the clip can go with it (it is the only layer, and clearing the clip takes no linked clip along).
fn empty_text_layer(session: &Session, ed: &GfxEdit) -> Option<(usize, bool)> {
    let (layer, ..) = resolve_layer(session, ed)?;
    let sequence = session.active_sequence()?;
    let (track, it) = sequence.find_item(ClipId(ed.clip))?;
    if sequence.track(track).is_none_or(|track| track.locked) {
        return None;
    }
    let indices = layer_indices(&it.effects);
    let effect = it.effects.get(*indices.get(layer)?).filter(|effect| effect.effect == graphic::TEXT_LAYER)?;
    let text = effect.params.get("text")?;
    let empty = |value: &ParamValue| matches!(value, ParamValue::Text(s) if s.is_empty());
    let none = if text.keyframes.is_empty() { empty(&text.value) } else { text.keyframes.iter().all(|key| empty(&key.value)) };
    let linked = filmcraft_engine::commands::with_links(session, &[it.id]).len() > 1;
    none.then_some((layer, indices.len() == 1 && !linked))
}

/// Return the nonempty selected character range for the requested layer.
pub(crate) fn selection(app: &FilmcraftApp, clip: u64, layer: usize) -> Option<(usize, usize)> {
    let edit = app.ui.gfx_edit.as_ref().filter(|edit| edit.clip == clip && edit.layer == layer)?;
    let range = TextSelection::new(edit.anchor, edit.caret).range();
    (!range.is_empty()).then_some((range.start, range.end))
}

/// Set or clear the session from a control request.
///
/// The control channel names `caret` and `anchor` as UTF-8 byte offsets into the layer's text, as it
/// always has; the editor keeps char offsets. [`control_offsets`] gives them back as bytes.
pub(crate) fn set_from_control(app: &mut FilmcraftApp, v: &Value) -> Result<(), String> {
    let mut edit: Option<GfxEdit> = serde_json::from_value(v.clone()).map_err(|e| format!("bad `gfxEdit`: {e}"))?;
    if let Some(edit) = &mut edit {
        let clip = ClipId(edit.clip);
        if app.session.active_sequence().is_some_and(|seq| seq.find_item(clip).is_some()) && !under_playhead(&app.session, edit.clip) {
            return Err("bad `gfxEdit`: the playhead is not on that clip".into());
        }
        (edit.layer, edit.created) = take_over(app, edit.clip, edit.layer);
        if let Some(text) = current_layer_text(&app.session, edit.clip, edit.layer) {
            let chars = |byte: usize| text.char_indices().take_while(|(start, _)| *start < byte).count();
            (edit.caret, edit.anchor) = (chars(edit.caret), chars(edit.anchor));
        }
        let (uid, fingerprint) = current_layer_identity(&app.session, edit.clip, edit.layer).unwrap_or((0, 0));
        edit.uid = uid;
        edit.fingerprint = fingerprint;
        edit.panel = Some(app.ui.focused);
        edit.focus = true;
        edit.epoch = Some(app.session.document_epoch);
    } else {
        end(app);
    }
    app.ui.gfx_edit = edit;
    Ok(())
}

/// The text session's `(caret, anchor)` as the control channel names them: UTF-8 byte offsets into
/// the layer's text.
pub(crate) fn control_offsets(app: &FilmcraftApp) -> Option<(usize, usize)> {
    let edit = app.ui.gfx_edit.as_ref()?;
    let text = current_layer_text(&app.session, edit.clip, edit.layer)?;
    let byte = |at: usize| text.char_indices().nth(at).map_or(text.len(), |(i, _)| i);
    Some((byte(edit.caret), byte(edit.anchor)))
}

/// The text is edited where it shows: a playhead before the clip's start or at or past its end leaves no text to type
/// into.
pub(crate) fn under_playhead(session: &Session, clip: u64) -> bool {
    let playhead = session.playhead();
    session.active_sequence().and_then(|seq| seq.find_item(ClipId(clip))).is_some_and(|(_, it)| playhead >= it.start && playhead < it.end())
}

/// Where the session's layer is now: its place among the clip's layers, its uid and its fingerprint.
fn resolve_layer(session: &Session, ed: &GfxEdit) -> Option<(usize, u64, u64)> {
    let seq = session.active_sequence()?;
    let (_, it) = seq.find_item(ClipId(ed.clip))?;
    let indices = layer_indices(&it.effects);
    let resolved = if ed.uid != 0 {
        indices.iter().position(|&ei| it.effects.get(ei).and_then(|e| e.layer.as_ref()).is_some_and(|x| x.uid == ed.uid))
    } else {
        let at = |i: usize| it.effects.get(indices[i]).map(layer_fingerprint);
        let mut found = indices.get(ed.layer).and_then(|_| at(ed.layer)).filter(|fp| ed.fingerprint == 0 || *fp == ed.fingerprint).map(|_| ed.layer);
        if found.is_none() && ed.fingerprint != 0 {
            let mut best: Option<(usize, usize)> = None;
            for i in 0..indices.len() {
                if at(i) == Some(ed.fingerprint) {
                    let distance = i.abs_diff(ed.layer);
                    if best.is_none_or(|(d, _)| distance < d) {
                        best = Some((distance, i));
                    }
                }
            }
            found = best.map(|(_, i)| i);
        }
        found
    }?;
    let effect = it.effects.get(*indices.get(resolved)?)?;
    Some((resolved, effect.layer.as_ref().map_or(0, |x| x.uid), layer_fingerprint(effect)))
}

/// Follow the edited layer through reorders, deletions and undo, drop the session when its layer or document is gone,
/// and end it when the playhead has left its clip, whether or not the monitor is drawn.
pub(crate) fn reconcile(app: &mut FilmcraftApp) {
    let Some(ed) = app.ui.gfx_edit.clone() else { return };
    let epoch = app.session.document_epoch;
    if ed.epoch.is_some_and(|e| e != epoch) {
        end(app);
        return;
    }
    let resolved = resolve_layer(&app.session, &ed);
    if resolved.is_some() && !under_playhead(&app.session, ed.clip) {
        end(app);
        return;
    }
    app.ui.gfx_edit = resolved.map(|(layer, uid, fingerprint)| GfxEdit { layer, uid, fingerprint, epoch: Some(epoch), ..ed });
}

struct GraphicsTextHost {
    props: TextProps,
    layout: Arc<Layout>,
    matrix: Affine,
    locked: bool,
}

impl GraphicsTextHost {
    fn byte(&self, at: usize) -> usize {
        self.props.text.char_indices().nth(at).map_or(self.props.text.len(), |(i, _)| i)
    }
    fn chars(&self, byte: usize) -> usize {
        self.props.text.char_indices().take_while(|(start, ch)| *start + ch.len_utf8() <= byte).count()
    }
    fn columns(&self) -> Vec<Range<usize>> {
        filmcraft_text::layout::hard_paragraphs(&self.props.text).into_iter().map(|(start, column)| start..start + column.len()).collect()
    }
    fn point(&self, x: f32, y: f32) -> Point {
        let p = self.matrix.apply(Vec2::new(f64::from(x), f64::from(y)));
        Point::new(p.x, p.y)
    }
    fn to_layer(&self, p: Point) -> (f32, f32) {
        let p = self.matrix.inverse().map(|m| m.apply(Vec2::new(p.x, p.y))).unwrap_or_default();
        (p.x as f32, p.y as f32)
    }
    fn quad(&self, r: [f32; 4]) -> [Point; 4] {
        [self.point(r[0], r[1]), self.point(r[2], r[1]), self.point(r[2], r[3]), self.point(r[0], r[3])]
    }
    /// Whether the byte `byte` ends laid-out line `line` and starts the next: a soft wrap with two caret places.
    fn wraps_at(&self, byte: usize, line: usize) -> bool {
        self.layout.lines.get(line).is_some_and(|l| l.range.end == byte) && self.layout.lines.get(line + 1).is_some_and(|l| l.range.start == byte)
    }
    /// The laid-out line of the byte `byte`: under `Upstream` at a soft wrap, the line it ends.
    fn line_for(&self, byte: usize, affinity: CaretAffinity) -> usize {
        let line = self.layout.line_of(byte);
        if affinity == CaretAffinity::Upstream
            && let Some(before) = line.checked_sub(1)
            && self.wraps_at(byte, before)
        {
            return before;
        }
        line
    }
    /// The x of the caret drawn at the byte `byte`: on the line `affinity` picks, so a caret at a soft wrap stands at
    /// the end of the line it ends under `Upstream`.
    fn caret_x(&self, byte: usize, affinity: CaretAffinity) -> f32 {
        let x = self.layout.caret(byte).0;
        self.layout.lines.get(self.line_for(byte, affinity)).and_then(|l| l.carets.iter().min_by_key(|(b, _)| b.abs_diff(byte))).map_or(x, |(_, x)| *x)
    }
    /// The affinity that keeps a caret at the byte `byte` on laid-out line `line`.
    fn affinity_on(&self, byte: usize, line: usize) -> CaretAffinity {
        if self.wraps_at(byte, line) { CaretAffinity::Upstream } else { CaretAffinity::Downstream }
    }
}

impl TextEditorHost for GraphicsTextHost {
    fn text(&self) -> &str {
        &self.props.text
    }
    fn replace(&mut self, range: Range<usize>, text: &str, _kind: EditKind) -> Option<TextReplacement> {
        if self.locked {
            return None;
        }
        let bytes = self.byte(range.start)..self.byte(range.end);
        self.props.text.replace_range(bytes, text);
        self.layout = text_layout(&self.props);
        let end = range.start + text.chars().count();
        Some(TextReplacement::new(range.start..end, TextSelection::caret_at(end)))
    }
    fn hit(&mut self, at: Point) -> (usize, usize) {
        let (x, y) = self.to_layer(at);
        let byte = self.layout.hit(x, y);
        (self.chars(byte), self.layout.line_of(byte))
    }
    fn caret(&mut self, offset: usize, affinity: CaretAffinity) -> Option<CaretLine> {
        let byte = self.byte(offset);
        let x = self.caret_x(byte, affinity);
        let l = self.layout.lines.get(self.line_for(byte, affinity))?;
        let (a, b) = if self.layout.vertical {
            let y = if byte >= l.range.end { l.baseline + l.descent } else { l.baseline - l.ascent };
            (self.point(l.x, y), self.point(l.x + l.width, y))
        } else {
            (self.point(x, l.baseline - l.ascent), self.point(x, l.baseline + l.descent))
        };
        Some(CaretLine::new(a, b))
    }
    fn selection_quads(&mut self, range: Range<usize>) -> Vec<[Point; 4]> {
        let (start, end) = (self.byte(range.start), self.byte(range.end));
        if self.layout.vertical {
            self.layout
                .lines
                .iter()
                .filter(|line| line.range.start < end && start < line.range.end)
                .map(|line| self.quad([line.x, line.baseline - line.ascent, line.x + line.width, line.baseline + line.descent]))
                .collect()
        } else {
            self.layout.selection_rects(start, end).into_iter().map(|r| self.quad(r)).collect()
        }
    }
    fn underline_segments(&mut self, range: Range<usize>) -> Vec<[Point; 2]> {
        let vertical = self.layout.vertical;
        self.selection_quads(range).into_iter().map(|q| if vertical { [q[1], q[2]] } else { [q[3], q[2]] }).collect()
    }
    fn lines(&mut self) -> Vec<HostLine> {
        self.layout
            .lines
            .iter()
            .map(|line| {
                let text = self.props.text.get(line.range.clone()).unwrap_or_default().to_owned();
                let chars = self.chars(line.range.start)..self.chars(line.range.end);
                let bounds = [line.x, line.baseline - line.ascent, line.x + line.width, line.baseline + line.descent];
                let quad = self.quad(bounds);
                let mut rect = egui::Rect::NOTHING;
                for p in quad {
                    rect.extend_with(egui::pos2(p.x as f32, p.y as f32));
                }
                let runs = line
                    .runs
                    .iter()
                    .map(|(range, rtl)| {
                        let mut positions = Vec::new();
                        let mut widths = Vec::new();
                        for (byte, ch) in self.props.text.get(range.clone()).unwrap_or_default().char_indices() {
                            let start = range.start + byte;
                            let end = start + ch.len_utf8();
                            let x = line.carets.iter().find(|(b, _)| *b == start).map_or(line.x, |(_, x)| *x);
                            let next = line.carets.iter().find(|(b, _)| *b == end).map_or(x, |(_, x)| *x);
                            positions.push(x.min(next) - line.x);
                            widths.push((next - x).abs());
                        }
                        HostRun::new(range.start - line.range.start..range.end - line.range.start, *rtl, positions, widths)
                    })
                    .collect();
                HostLine::new(text, chars, rect, self.point(line.x, line.baseline).y as f32, runs)
            })
            .collect()
    }
    fn line_range(&mut self, line: usize) -> Range<usize> {
        let Some(cell) = self.layout.lines.get(line) else { return 0..0 };
        let range = if self.layout.vertical {
            self.columns().into_iter().find(|range| range.start <= cell.range.start && cell.range.start <= range.end).unwrap_or_else(|| cell.range.clone())
        } else {
            cell.range.clone()
        };
        self.chars(range.start)..self.chars(range.end)
    }
    fn line_step(&mut self, offset: usize, affinity: CaretAffinity, lines: i32) -> (usize, CaretAffinity) {
        let byte = self.byte(offset);
        // from the caret as it is drawn: at a soft wrap, the end of the upper line under `Upstream`
        let x = self.caret_x(byte, affinity);
        let index = self.line_for(byte, affinity);
        if self.layout.vertical {
            let columns = self.columns();
            let Some(column) = columns.iter().position(|range| range.start <= byte && byte <= range.end) else { return (offset, affinity) };
            let target = column.saturating_add_signed(lines as isize).min(columns.len().saturating_sub(1));
            if target == column {
                return (offset, affinity);
            }
            let Some(current) = self.layout.lines.get(index) else { return (offset, affinity) };
            let y = if byte >= current.range.end { current.baseline + current.descent } else { current.baseline - current.ascent };
            let range = &columns[target];
            let cell = self
                .layout
                .lines
                .iter()
                .filter(|cell| range.start <= cell.range.start && cell.range.end <= range.end)
                .min_by(|a, b| (a.baseline - y).abs().total_cmp(&(b.baseline - y).abs()));
            let at = cell.map_or(range.start, |cell| if y < cell.baseline + (cell.descent - cell.ascent) / 2.0 { cell.range.start } else { cell.range.end });
            return (self.chars(at), CaretAffinity::Downstream);
        }
        let target = index.saturating_add_signed(lines as isize).min(self.layout.lines.len().saturating_sub(1));
        let Some(line) = self.layout.lines.get(target) else { return (offset, affinity) };
        let at = self.layout.hit(x, line.baseline);
        (self.chars(at), self.affinity_on(at, target))
    }
    fn line_edge(&mut self, offset: usize, affinity: CaretAffinity, end: bool) -> (usize, CaretAffinity) {
        let byte = self.byte(offset);
        let index = self.line_for(byte, affinity);
        let range = self.line_range(index);
        if !end {
            return (range.start, CaretAffinity::Downstream);
        }
        let at = self.layout.lines.get(index).map_or(byte, |l| l.range.end);
        (range.end, self.affinity_on(at, index))
    }
    fn vertical(&self) -> bool {
        self.layout.vertical
    }
}

/// Show the session on the Program canvas and apply this pass's editor events.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    reconcile(app);
    let Some(mut edit) = app.ui.gfx_edit.clone() else { return };
    if edit.panel.is_some_and(|p| p != app.ui.focused) && !matches!(app.ui.focused, PanelKind::Program | PanelKind::Properties | PanelKind::EssentialGraphics) {
        end(app);
        return;
    }
    edit.panel = Some(app.ui.focused);
    let Some(seq) = app.session.active_sequence() else {
        end(app);
        return;
    };
    let Some((track, item)) = seq.find_item(ClipId(edit.clip)) else {
        end(app);
        return;
    };
    let Some(ItemKind::Graphic { width, height, .. }) = app.session.project.item(item.item).map(|p| &p.kind) else {
        end(app);
        return;
    };
    let Some(&index) = layer_indices(&item.effects).get(edit.layer) else {
        end(app);
        return;
    };
    let time = item.source_time_at(app.session.playhead());
    let Some(spec) = eval_layer(&item.effects[index], time, (*width, *height)) else {
        end(app);
        return;
    };
    let Some(props) = super::text_of(&spec).cloned() else {
        end(app);
        return;
    };
    if current_layer_text(&app.session, edit.clip, edit.layer).is_none() {
        end(app);
        return;
    }
    // The canvas works in square document units (frame width times pixel aspect): pre-scale
    // x by the document's width over the frame's, taken from `program_doc`.
    let Some((doc, frame)) = super::overlay::program_doc(app) else {
        end(app);
        return;
    };
    let square = Affine::scale(f64::from(doc.width()) / f64::from(frame.0.max(1)), 1.0);
    let matrix = square.then_apply(&filmcraft_render::motion_matrix(seq, item, (*width, *height), None, time).then_apply(&layer_matrix(&spec)));
    let locked = seq.track(track).is_none_or(|t| t.locked);
    let mut host = GraphicsTextHost { layout: text_layout(&props), props, matrix, locked };
    let mut rect = egui::Rect::NOTHING;
    let env = Env::of(ui);
    let view = craft::ui::canvas::canvas_space(&env.view()).map(|space| space.view);
    for p in host.quad(host.layout.bounds) {
        rect.extend_with(view.as_ref().map_or_else(|| egui::pos2(p.x as f32, p.y as f32), |view| view.to_screen(p)));
    }
    // Empty text has a zero-width box: give the editor room for the caret, or it has no area to
    // take focus or to show a node for.
    if rect.is_finite() && rect.width() < 8.0 {
        rect = rect.expand2(egui::vec2((8.0 - rect.width()) / 2.0, 0.0));
    }
    let affinity = if edit.upstream { CaretAffinity::Upstream } else { CaretAffinity::Downstream };
    let mut selected = TextSelection::new(edit.anchor, edit.caret).with_affinity(affinity);
    let mut editor = TextEditor::new(tl!("Text layer"), &mut host, Bind::bound(&mut selected)).mode(EditorMode::Canvas).automation_key("program.textEdit");
    // The press that starts the session (a click is a press and a release in one pass) can give
    // the canvas the focus after this pass's request, so ask again for a few passes until the
    // editor holds it.
    let asked = edit.focus;
    if asked {
        editor = editor.request_focus(FocusRequest::Take);
    }
    let output = editor.show_at(ui, rect);
    if asked {
        edit.focus_passes = edit.focus_passes.saturating_add(1);
        edit.focus = !output.response.has_focus() && edit.focus_passes < 4;
    }
    edit.anchor = selected.anchor;
    edit.caret = selected.caret;
    edit.upstream = selected.affinity == CaretAffinity::Upstream;
    app.ui.gfx_edit = Some(edit.clone());
    for event in output.edit.events.into_iter().map(|event| event.map(|_| ())) {
        let kind = match &event {
            craft::behavior::EditEvent::Begin { .. } => "begin",
            craft::behavior::EditEvent::Update { .. } => "update",
            craft::behavior::EditEvent::Set { .. } => "set",
            craft::behavior::EditEvent::Commit { .. } => "commit",
            _ => "other",
        };
        let same = current_layer_text(&app.session, edit.clip, edit.layer) == Some(host.props.text.as_str());
        // An update or set that leaves the layer's text as it is (the editor re-reporting after an
        // undo) is no edit: it would add a history step and drop the redo steps.
        if same && matches!(kind, "update" | "set") {
            continue;
        }
        let mine = edit.created.as_ref().is_some_and(|made| made.on_top(&app.session));
        if let Err(error) = crate::value_edit::run(
            app,
            &event,
            "graphics.setText",
            json!({"clip": edit.clip, "layer": edit.layer, "text": host.props.text}),
            &format!("graphics.text:{}:{}", edit.clip, edit.layer),
        ) {
            app.ui.status = error;
        }
        // what this run left on top is the session's too, unless another edit was on top before it
        if let Some(made) = &mut edit.created
            && mine
        {
            (made.after, made.produced) = (app.session.undo_mark(), Arc::downgrade(&app.session.project));
        }
    }
    if let Some(running) = &mut app.ui.gfx_edit {
        running.created = edit.created;
    }
    if output.ended.is_some() {
        end(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host over paragraph text that wraps into several lines.
    fn wrapped() -> GraphicsTextHost {
        let effect = filmcraft_project::graphic::new_text_layer("alpha beta gamma delta epsilon zeta", Vec2::new(0.0, 0.0), 40.0);
        let spec = eval_layer(&effect, filmcraft_time::Tick::ZERO, (1920, 1080)).expect("a text layer");
        let mut props = super::super::text_of(&spec).cloned().expect("text");
        props.box_width = 260.0;
        GraphicsTextHost { layout: text_layout(&props), props, matrix: Affine::IDENTITY, locked: false }
    }

    /// Vertical-text columns end at every mandatory line break, not only `\n`, and the break itself is in no column.
    #[test]
    fn vertical_columns_split_at_every_mandatory_break() {
        let mut host = wrapped();
        for b in ["\n", "\r\n", "\r", "\u{0B}", "\u{0C}", "\u{85}", "\u{2028}", "\u{2029}"] {
            host.props.text = format!("ab{b}cd");
            let columns: Vec<&str> = host.columns().into_iter().map(|r| &host.props.text[r]).collect();
            assert_eq!(columns, ["ab", "cd"], "{b:?}");
        }
    }

    /// Down from the end of a soft-wrapped line keeps the column of the caret drawn there (the line's end), not the
    /// start of the next line.
    #[test]
    fn down_from_a_soft_wrap_end_keeps_the_drawn_column() {
        let mut host = wrapped();
        assert!(host.layout.lines.len() >= 3, "the text wraps: {} lines", host.layout.lines.len());
        let first = host.layout.lines.first().map(|l| l.range.clone()).unwrap_or_default();
        assert!(host.wraps_at(first.end, 0), "the first line ends at a soft wrap");
        let end = host.chars(first.end);
        let (down, _) = host.line_step(end, CaretAffinity::Upstream, 1);
        let second = host.layout.lines.get(1).map(|l| l.range.clone()).unwrap_or_default();
        assert!(host.byte(down) > second.start, "Down left the start of the next line: {down}");
    }
}
