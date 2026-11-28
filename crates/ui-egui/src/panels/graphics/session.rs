//! In-place editing of a graphic text layer.

use std::ops::Range;
use std::sync::Arc;

use craft::behavior::kurbo::Point;
use craft::text::ui::editor::{CaretLine, EditKind, EditorMode, HostLine, HostRun, TextEditor, TextEditorHost, TextSelection};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::focus::FocusRequest;
use filmcraft_project::graphic::TextProps;
use filmcraft_text::layout::Layout;
use serde_json::{Value, json};

use super::layer_identity::{current_layer_identity, current_layer_text, layer_fingerprint};
use super::{Affine, ClipId, FilmcraftApp, GfxEdit, ItemKind, Session, Vec2, eval_layer, layer_indices, layer_matrix, text_layout};
use crate::dock::PanelKind;

/// Start editing the specified layer with a selection in character offsets.
pub(crate) fn start(app: &mut FilmcraftApp, clip: u64, layer: usize, sel: TextSelection) {
    let Some((uid, fingerprint)) = current_layer_identity(&app.session, clip, layer) else { return };
    app.ui.gfx_edit =
        Some(GfxEdit { clip, layer, caret: sel.caret, anchor: sel.anchor, uid, fingerprint, panel: Some(app.ui.focused), focus: true, focus_passes: 0 });
}

/// Keep the edited text and end the session.
pub(crate) fn end(app: &mut FilmcraftApp) {
    app.ui.gfx_edit = None;
}

/// Return the nonempty selected character range for the requested layer.
pub(crate) fn selection(app: &FilmcraftApp, clip: u64, layer: usize) -> Option<(usize, usize)> {
    let edit = app.ui.gfx_edit.as_ref().filter(|edit| edit.clip == clip && edit.layer == layer)?;
    let range = TextSelection::new(edit.anchor, edit.caret).range();
    (!range.is_empty()).then_some((range.start, range.end))
}

/// Set or clear the session from a control request.
pub(crate) fn set_from_control(app: &mut FilmcraftApp, v: &Value) -> Result<(), String> {
    let mut edit: Option<GfxEdit> = serde_json::from_value(v.clone()).map_err(|e| format!("bad `gfxEdit`: {e}"))?;
    if let Some(edit) = &mut edit {
        let (uid, fingerprint) = current_layer_identity(&app.session, edit.clip, edit.layer).unwrap_or((0, 0));
        edit.uid = uid;
        edit.fingerprint = fingerprint;
        edit.panel = Some(app.ui.focused);
        edit.focus = true;
    }
    app.ui.gfx_edit = edit;
    Ok(())
}

fn resolve_gfx_edit(session: &Session, ed: &GfxEdit) -> Option<(usize, u64, u64)> {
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

/// Follow the edited layer through reorders, deletions and undo, and drop the session when its
/// layer or document is gone, whether or not the monitor is drawn.
pub(crate) fn reconcile(app: &mut FilmcraftApp) {
    let Some(ed) = app.ui.gfx_edit.clone() else { return };
    let resolved = resolve_gfx_edit(&app.session, &ed);
    if std::thread::current().name().is_some_and(|n| n.ends_with("identical_layers_with_different_text_keep_the_edit_on_the_started_layer")) {
        let seq = app.session.active_sequence().and_then(|s| s.find_item(ClipId(ed.clip)).map(|(_, it)| layer_indices(&it.effects).len()));
        thread_local!(static LAST: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((usize::MAX, 0, 0)) });
        let now = (app.session.history.undo.len(), app.session.history.redo.len(), seq.unwrap_or(0));
        if LAST.with(|last| last.replace(now)) != now || resolved.map(|r| r.0) != Some(ed.layer) {
            eprintln!(
                "DIAG identical_layers_with_different_text_keep_the_edit_on_the_started_layer: reconcile layer {} uid {} -> {:?}; layers in clip {seq:?}; undo depth {} redo {}",
                ed.layer,
                ed.uid,
                resolved.map(|r| (r.0, r.1)),
                now.0,
                now.1
            );
        }
    }
    app.ui.gfx_edit = resolved.map(|(layer, uid, fingerprint)| GfxEdit { layer, uid, fingerprint, ..ed });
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
        let mut start = 0;
        self.props
            .text
            .split('\n')
            .map(|column| {
                let end = start + column.strip_suffix('\r').unwrap_or(column).len();
                let range = start..end;
                start += column.len() + 1;
                range
            })
            .collect()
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
}

impl TextEditorHost for GraphicsTextHost {
    fn text(&self) -> &str {
        &self.props.text
    }
    fn replace(&mut self, range: Range<usize>, text: &str, _kind: EditKind) -> Option<usize> {
        if self.locked {
            return None;
        }
        let bytes = self.byte(range.start)..self.byte(range.end);
        self.props.text.replace_range(bytes, text);
        self.layout = text_layout(&self.props);
        Some(text.chars().count())
    }
    fn hit(&mut self, at: Point) -> (usize, usize) {
        let (x, y) = self.to_layer(at);
        let byte = self.layout.hit(x, y);
        (self.chars(byte), self.layout.line_of(byte))
    }
    fn caret(&mut self, offset: usize, line: Option<usize>) -> Option<CaretLine> {
        let byte = self.byte(offset);
        let (x, _, default_line) = self.layout.caret(byte);
        let l = self.layout.lines.get(line.unwrap_or(default_line))?;
        let x = l.carets.iter().min_by_key(|(b, _)| b.abs_diff(byte)).map_or(x, |(_, x)| *x);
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
    fn line_step(&mut self, offset: usize, lines: i32) -> usize {
        let byte = self.byte(offset);
        let (x, _, index) = self.layout.caret(byte);
        if self.layout.vertical {
            let columns = self.columns();
            let Some(column) = columns.iter().position(|range| range.start <= byte && byte <= range.end) else { return offset };
            let target = column.saturating_add_signed(lines as isize).min(columns.len().saturating_sub(1));
            if target == column {
                return offset;
            }
            let Some(current) = self.layout.lines.get(index) else { return offset };
            let y = if byte >= current.range.end { current.baseline + current.descent } else { current.baseline - current.ascent };
            let range = &columns[target];
            let cell = self
                .layout
                .lines
                .iter()
                .filter(|cell| range.start <= cell.range.start && cell.range.end <= range.end)
                .min_by(|a, b| (a.baseline - y).abs().total_cmp(&(b.baseline - y).abs()));
            return cell.map_or(self.chars(range.start), |cell| {
                let at = if y < cell.baseline + (cell.descent - cell.ascent) / 2.0 { cell.range.start } else { cell.range.end };
                self.chars(at)
            });
        }
        let target = index.saturating_add_signed(lines as isize).min(self.layout.lines.len().saturating_sub(1));
        self.layout.lines.get(target).map_or(offset, |line| self.chars(self.layout.hit(x, line.baseline)))
    }
    fn line_edge(&mut self, offset: usize, end: bool) -> usize {
        let index = self.layout.line_of(self.byte(offset));
        let range = self.line_range(index);
        if end { range.end } else { range.start }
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
    // The canvas works in square document units (frame width times pixel aspect, q630): pre-scale
    // x by the document's width over the frame's, taken from graphics-w4's `program_doc`.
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
    let mut selected = TextSelection::new(edit.anchor, edit.caret);
    let mut editor = TextEditor::new(tl!("Text layer"), &mut host, Bind::bound(&mut selected)).mode(EditorMode::Canvas).automation_key("program.textEdit");
    // The press that starts the session (a click is a press and a release in one pass) can give
    // the canvas the focus after this pass's request, so ask again for a few passes until the
    // editor holds it.
    let asked = edit.focus;
    if asked {
        editor = editor.request_focus(FocusRequest::Take);
    }
    let output = editor.show_at(ui, rect);
    if std::thread::current().name().is_some_and(|n| n.ends_with("native_menu_gate_follows_text_focus")) {
        thread_local!(static SHOWN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        if SHOWN.with(|n| n.replace(n.get() + 1)) < 4 {
            eprintln!(
                "DIAG native_menu_gate_follows_text_focus: editor shown at {rect:?} text {:?} egui focus {:?} panel {:?}",
                host.props.text,
                ui.ctx().memory(|m| m.focused()),
                app.ui.focused
            );
        }
    }
    if asked {
        edit.focus_passes = edit.focus_passes.saturating_add(1);
        edit.focus = !output.response.has_focus() && edit.focus_passes < 4;
    }
    {
        thread_local!(static N: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        let name = std::thread::current().name().unwrap_or("?").to_string();
        let short = name.rsplit("::").next().unwrap_or("?");
        if matches!(short, "type_tool_edit_style_and_move" | "a_click_in_the_edited_text_moves_the_caret") && N.with(|n| n.replace(n.get() + 1)) < 6 {
            eprintln!(
                "DIAG {short}: text editor pass: asked {asked} editor focus {} ended {} events {} panel_focus {:?} text {:?}",
                output.response.has_focus(),
                output.ended.is_some(),
                output.edit.events.len(),
                app.ui.focused,
                host.props.text
            );
        }
    }
    edit.anchor = selected.anchor;
    edit.caret = selected.caret;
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
        if std::thread::current().name().is_some_and(|n| n.ends_with("identical_layers_with_different_text_keep_the_edit_on_the_started_layer")) {
            eprintln!("DIAG identical_layers_with_different_text_keep_the_edit_on_the_started_layer: editor event {kind} same-text {same}");
        }
        // An update or set that leaves the layer's text as it is (the editor re-reporting after an
        // undo) is no edit: it would add a history step and drop the redo steps.
        if same && matches!(kind, "update" | "set") {
            continue;
        }
        if let Err(error) = crate::value_edit::run(
            app,
            &event,
            "graphics.setText",
            json!({"clip": edit.clip, "layer": edit.layer, "text": host.props.text}),
            &format!("graphics.text:{}:{}", edit.clip, edit.layer),
        ) {
            app.ui.status = error;
        }
    }
    if output.ended.is_some() {
        end(app);
    }
}
