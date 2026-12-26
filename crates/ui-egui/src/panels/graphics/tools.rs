//! The graphics tools of the Program canvas: the Selection and Type tools, and the framework's
//! shape and pen tools set up for graphics. `active_tool` hands the canvas's tool host the tool of
//! `app.ui.tool` with this pass's layers; the tools never change the document themselves, and
//! `finish`, after the host ran, carries out what they asked for in the same pass.

use craft::behavior::kurbo::{Point, Rect as DocRect, Vec2 as DocVec};
use craft::behavior::{CancelReason, Cursor, CursorIcon, EditEvent};
use craft::draw::ui::pen::{PenEvent, PenMode, PenShape, PenTool};
use craft::draw::ui::shape_drag::{ShapeDragEvent, ShapeDragOptions, ShapeDragTool, ShapeKind};
use craft::keymap::Mods;
use craft::text::ui::editor::TextSelection;
use craft::theme::variant::Tone;
use craft::ui::canvas::{CanvasTool, ToolAction, ToolContext, ToolPath, ToolPointer};
use craft::ui::primitives::{Draw, PaintShape, StrokeWidth};

use super::canvas::{canvas_target, to_canvas, unscale, visible_layers};
use super::overlay::{deselect_on_monitor, new_text_action, program_doc, run_actions};
use super::{Affine, ClipId, FilmcraftApp, LayerView, Pos2, Rect, Tool, Value, Vec2, json, pos2, selected_graphic, text_layout, text_of};

/// The graphics tools (`app.graphics_tools`): each keeps its own gesture between passes.
pub(crate) struct GraphicsTools {
    selection: SelectionTool,
    text: TypeTool,
    shape: ShapeDragTool,
    pen: PenTool,
    /// The Program canvas the tools last ran on, which a tool switch tells (`select_tool`).
    canvas: Option<egui::Id>,
}

impl Default for GraphicsTools {
    fn default() -> Self {
        let mut pen = PenTool::new();
        // a graphic's path is a closed outline of corner points, drawn with a rubber band from the last anchor to the
        // pointer, as production's pen always showed
        let mut options = craft::draw::ui::pen::PathOptionsSettings::default();
        options.rubber_band = true;
        pen.mode(PenMode::Corners).shape(PenShape::closed(3)).path_options(options);
        GraphicsTools { selection: SelectionTool::default(), text: TypeTool::default(), shape: ShapeDragTool::new(), pen, canvas: None }
    }
}

impl GraphicsTools {
    /// What the tools asked for since the last call, in order, the shape and pen tools' finished
    /// drawings last.
    fn take_actions(&mut self) -> Vec<Action> {
        let mut actions = std::mem::take(&mut self.selection.actions);
        actions.append(&mut self.text.actions);
        for event in self.shape.take_events() {
            // a click makes nothing, as in Premiere Pro
            if let ShapeDragEvent::Draw(EditEvent::Commit { after, .. } | EditEvent::Set { after, .. }) = event {
                actions.push(Action::NewShape { ellipse: self.shape.kind() == ShapeKind::Ellipse, rect: after.bounds() });
            }
        }
        let mut closed = None;
        for event in self.pen.take_events() {
            match event {
                PenEvent::Edit(EditEvent::Commit { after, .. }) => closed = Some(after).filter(|path| path.closed && path.knots.len() >= 3),
                PenEvent::Finished(_) => {
                    if let Some(path) = closed.take() {
                        actions.push(Action::NewPath(path.knots.iter().map(|knot| knot.anchor).collect()));
                    }
                }
                _ => {}
            }
        }
        actions
    }
}

/// Selects `tool`, the one tool-switch path (Tools panel, its keys, `ui.set {tool}`). Leaving the Pen ends its draft
/// through `ToolHost::switch_from`, as the Pen documents: a draft of three points or more is kept, closed, and becomes
/// a path in the next pass (`finish`); a shorter one is dropped.
pub(crate) fn select_tool(app: &mut FilmcraftApp, ctx: &egui::Context, tool: Tool) {
    if app.ui.tool == Tool::Pen
        && tool != Tool::Pen
        && let Some(canvas) = app.graphics_tools.canvas
    {
        craft::ui::canvas::ToolHost::new().switch_from(ctx, canvas, &mut app.graphics_tools.pen);
    }
    app.ui.tool = tool;
    // Shortcuts and commands can switch tools while the rail is hidden.
    let rail = &mut app.ui.tool_rail;
    if let Some(last_used) = craft::ui::rails::remembered(&rail.slots, &tool, &rail.last_used) {
        *rail.last_used = last_used;
    }
}

/// The tool of `app.ui.tool` among the graphics tools (Selection, Type, Vertical Type, Rectangle,
/// Ellipse, Pen) for the Program canvas `canvas`, holding this pass's layers; `None` for the other tools.
pub(crate) fn active_tool(app: &mut FilmcraftApp, canvas: egui::Id) -> Option<&mut dyn CanvasTool> {
    app.graphics_tools.canvas = Some(canvas);
    let tool = app.ui.tool;
    let scene = if matches!(tool, Tool::Selection | Tool::Type | Tool::VerticalType) { Scene::of(app) } else { Scene::default() };
    let tools = &mut app.graphics_tools;
    match tool {
        Tool::Selection => {
            tools.selection.scene = scene;
            Some(&mut tools.selection)
        }
        Tool::Type | Tool::VerticalType => {
            tools.text.scene = scene;
            tools.text.vertical = tool == Tool::VerticalType;
            Some(&mut tools.text)
        }
        Tool::Rectangle | Tool::Ellipse => {
            let kind = if tool == Tool::Ellipse { ShapeKind::Ellipse } else { ShapeKind::Rectangle };
            Some(tools.shape.options(ShapeDragOptions::new(kind)))
        }
        Tool::Pen => Some(&mut tools.pen),
        _ => None,
    }
}

/// Carries out what the graphics tools asked for this pass, after the Program canvas's tool host
/// ran. A switch away from the Pen ends its draft through `ToolHost::switch_from` at the one
/// tool-switch path (`select_tool`), which keeps a draft of three points or more, closed.
pub(crate) fn finish(app: &mut FilmcraftApp) {
    let actions = app.graphics_tools.take_actions();
    if actions.is_empty() {
        return;
    }
    let Some((doc, frame)) = program_doc(app) else { return };
    for action in actions {
        apply(app, doc, frame, action);
    }
}

/// What a tool asks the app to do, with points in document units.
enum Action {
    /// Run a `graphics.*` command (`run_actions`).
    Run(String, Value),
    /// End the text edit.
    EndEdit,
    /// Let go of the layers and the mask (`deselect_on_monitor`).
    Deselect,
    /// Edit a text layer's text with a selection, in characters.
    Edit { clip: u64, layer: usize, anchor: usize, caret: usize },
    /// Select the clip whose picture is under the point, and its Motion.
    SelectClipAt(Point),
    /// A new text layer at `at`: point text, or paragraph text in the box to `corner`.
    NewText { at: Point, corner: Option<Point>, vertical: bool },
    /// A new rectangle or ellipse filling `rect`.
    NewShape { ellipse: bool, rect: DocRect },
    /// A new closed path through `points`.
    NewPath(Vec<Point>),
}

fn apply(app: &mut FilmcraftApp, doc: Rect, frame: (u32, u32), action: Action) {
    match action {
        Action::Run(command, params) => run_actions(app, vec![(command, params)]),
        Action::EndEdit => super::session::end(app),
        Action::Deselect => deselect_on_monitor(app),
        Action::Edit { clip, layer, anchor, caret } => {
            app.ui.focused = crate::dock::PanelKind::Program;
            super::session::start(app, clip, layer, TextSelection::new(anchor, caret));
        }
        Action::SelectClipAt(at) => {
            // the clips' pictures are placed in sequence pixels
            let aspect = f64::from(doc.width()) / f64::from(frame.0.max(1));
            crate::panels::transform_handles::select_clip_at(app, Vec2::new(at.x / aspect, at.y));
        }
        Action::NewText { at, corner, vertical } => {
            super::session::end(app);
            let (command, params) = new_text_action(app, doc, frame, doc_pos(at), corner.map(doc_pos));
            // vertical text is always point text: a click, never a drawn box
            let command = if vertical { "graphics.newVerticalText#edit".into() } else { command };
            run_actions(app, vec![(command, params)]);
        }
        Action::NewShape { ellipse, rect } => {
            let (into, m) = canvas_target(app, doc, frame);
            let (a, b) = (to_canvas(&m, doc_pos(Point::new(rect.x0, rect.y0))), to_canvas(&m, doc_pos(Point::new(rect.x1, rect.y1))));
            let mut params = json!({
                "shape": if ellipse { "ellipse" } else { "rectangle" },
                "position": [(a.x + b.x) / 2.0, (a.y + b.y) / 2.0],
                "size": [(b.x - a.x).abs(), (b.y - a.y).abs()],
            });
            if let Some(clip) = into {
                params["clip"] = json!(clip.0);
            }
            run_actions(app, vec![("graphics.newShape".into(), params)]);
        }
        Action::NewPath(points) => {
            let (into, m) = canvas_target(app, doc, frame);
            let points: Vec<Vec2> = points.into_iter().map(|p| to_canvas(&m, doc_pos(p))).collect();
            let n = points.len().max(1) as f64;
            let (cx, cy) = (points.iter().map(|p| p.x).sum::<f64>() / n, points.iter().map(|p| p.y).sum::<f64>() / n);
            let mut params = json!({
                "shape": "path",
                "position": [cx, cy],
                "points": points.iter().map(|p| [p.x - cx, p.y - cy]).collect::<Vec<_>>(),
            });
            if let Some(clip) = into {
                params["clip"] = json!(clip.0);
            }
            run_actions(app, vec![("graphics.newShape".into(), params)]);
        }
    }
}

fn doc_pos(p: Point) -> Pos2 {
    pos2(p.x as f32, p.y as f32)
}

fn point(p: Pos2) -> Point {
    Point::new(f64::from(p.x), f64::from(p.y))
}

/// What the Selection and Type tools read of the document in a pass, in document units: the
/// visible layers, front-most first, and the selected layers of the selected graphic.
#[derive(Default)]
struct Scene {
    layers: Vec<LayerView>,
    clip: Option<ClipId>,
    selected: Vec<usize>,
}

impl Scene {
    fn of(app: &FilmcraftApp) -> Self {
        let Some((doc, frame)) = program_doc(app) else { return Self::default() };
        Scene { layers: visible_layers(app, doc, frame), clip: selected_graphic(app).map(|(c, _)| c), selected: app.session.state.graphic_layers.clone() }
    }

    /// The front-most layer (text layer, with `text`) under `at`, within 4 points of its box.
    fn at(&self, at: Point, cx: &ToolContext<'_>, text: bool) -> Option<&LayerView> {
        let pad = cx.space().map_or(0.0, |space| space.view.doc_len(4.0) as f32);
        self.layers.iter().filter(|v| !text || v.is_text()).find(|v| v.within(doc_pos(at), pad))
    }

    fn is_selected(&self, v: &LayerView) -> bool {
        Some(v.clip) == self.clip && self.selected.contains(&v.layer)
    }
}

/// The caret, in characters, a click at `at` puts into text layer `v`: where the click hits its
/// text, else the end.
fn caret_at(v: &LayerView, at: Point) -> usize {
    let Some(t) = text_of(&v.spec) else { return 0 };
    let byte = v.to_local(doc_pos(at)).map_or(t.text.len(), |(x, y)| text_layout(t).hit(x, y));
    t.text.char_indices().take_while(|(i, _)| *i < byte).count()
}

/// Select text layer `v` and edit its text from `anchor` to `caret`.
fn edit(actions: &mut Vec<Action>, v: &LayerView, anchor: usize, caret: usize) {
    actions.push(Action::Run("graphics.selectLayer".into(), json!({"clip": v.clip.0, "layers": [v.layer]})));
    actions.push(Action::Edit { clip: v.clip.0, layer: v.layer, anchor, caret });
}

/// The Selection tool: a click selects a layer (Shift adds or removes it, ⌘/Ctrl removes it) or,
/// on empty picture, lets go of the layers; a drag moves the pressed layer, or every selected
/// layer when it is one of them, snapping its bounds as the canvas snaps (⌘/Ctrl moves freely); a
/// double click edits a text layer with all its text selected, and on any other picture selects
/// that clip's Motion (S-M150).
#[derive(Default)]
struct SelectionTool {
    scene: Scene,
    press: Option<SelectPress>,
    actions: Vec<Action>,
}

/// A press of the Selection tool, from the press to its release.
struct SelectPress {
    at: Point,
    mods: Mods,
    clicks: u32,
    layer: Option<Pressed>,
    dragged: bool,
    /// How far the drag moves the layers, snapped.
    by: DocVec,
}

/// The layer a press went down on, and what a drag of it moves.
struct Pressed {
    clip: ClipId,
    layer: usize,
    selected: bool,
    /// The length of its text, in characters, for a text layer.
    text: Option<usize>,
    /// The layers a drag moves: the selected ones when the pressed one is among them.
    layers: Vec<usize>,
    quads: Vec<[Point; 4]>,
    bounds: DocRect,
    /// The graphic canvas → document mapping, which every layer of one graphic shares.
    canvas: Affine,
}

impl SelectionTool {
    fn pressed(&self, v: &LayerView, shift: bool) -> Pressed {
        let selected = self.scene.is_selected(v);
        let mut group: Vec<&LayerView> = if selected || (shift && Some(v.clip) == self.scene.clip) {
            self.scene.layers.iter().filter(|x| x.clip == v.clip && self.scene.selected.contains(&x.layer)).collect()
        } else {
            Vec::new()
        };
        // a Shift press on an unselected layer adds it to the selection a drag moves (#2186)
        if !selected {
            group.push(v);
        }
        let quads: Vec<[Point; 4]> = group.iter().map(|x| x.quad().map(point)).collect();
        let bounds = quads.iter().flatten().fold(None, |r: Option<DocRect>, p| Some(r.map_or(DocRect::from_points(*p, *p), |r| r.union_pt(*p))));
        Pressed {
            clip: v.clip,
            layer: v.layer,
            selected,
            text: text_of(&v.spec).map(|t| t.text.chars().count()),
            layers: group.iter().map(|x| x.layer).collect(),
            quads,
            bounds: bounds.unwrap_or(DocRect::ZERO),
            canvas: v.canvas_to_screen,
        }
    }
}

impl CanvasTool for SelectionTool {
    fn press(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) -> ToolAction {
        let Some(space) = cx.space() else { return ToolAction::Ignored };
        let at = space.view.to_doc(pointer.pos);
        let layer = self.scene.at(at, cx, false).map(|v| self.pressed(v, pointer.mods.shift));
        self.press = Some(SelectPress { at, mods: pointer.mods, clicks: pointer.clicks, layer, dragged: false, by: DocVec::ZERO });
        ToolAction::Claimed
    }

    fn drag(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) {
        let Some(space) = cx.space() else { return };
        let Some(press) = self.press.as_mut() else { return };
        let began = !press.dragged;
        press.dragged = true;
        let Some(layer) = press.layer.as_ref() else { return };
        if began {
            self.actions.push(Action::EndEdit);
            // Shift adds the pressed layer to the selection first, as Shift-click does (#2186)
            if !layer.selected {
                let mut layers = if press.mods.shift && Some(layer.clip) == self.scene.clip { self.scene.selected.clone() } else { Vec::new() };
                layers.push(layer.layer);
                self.actions.push(Action::Run("graphics.selectLayer".into(), json!({"clip": layer.clip.0, "layers": layers})));
            }
        }
        let by = space.view.to_doc(pointer.pos) - press.at;
        let snap = if cx.mods.cmd { DocVec::ZERO } else { cx.snap_rect(layer.bounds + by) };
        press.by = by + snap;
    }

    fn release(&mut self, _pointer: &ToolPointer, _cx: &mut ToolContext<'_>) {
        let Some(press) = self.press.take() else { return };
        if press.dragged {
            if let Some(layer) = press.layer
                && press.by != DocVec::ZERO
            {
                let delta = unscale(&layer.canvas, egui::vec2(press.by.x as f32, press.by.y as f32));
                let (command, params) = if layer.layers.len() > 1 {
                    // all the layers of one graphic share its canvas: one delta moves them all
                    ("graphics.moveLayers", json!({"clip": layer.clip.0, "layers": layer.layers, "delta": [delta.x, delta.y]}))
                } else {
                    // from where the layer is now: playback or an edit may have moved it since the press
                    let Some(now) = self.scene.layers.iter().find(|x| x.clip == layer.clip && x.layer == layer.layer) else { return };
                    let p = now.spec.transform.position;
                    ("graphics.set", json!({"clip": layer.clip.0, "layer": layer.layer, "props": {"position": [p.x + delta.x, p.y + delta.y]}}))
                };
                self.actions.push(Action::Run(command.into(), params));
            }
            return;
        }
        match press.layer {
            Some(layer) if press.clicks >= 2 && layer.text.is_some() => {
                // a double click selects all the text so typing replaces it, as in Premiere Pro
                let len = layer.text.unwrap_or(0);
                self.actions.push(Action::Run("graphics.selectLayer".into(), json!({"clip": layer.clip.0, "layers": [layer.layer]})));
                self.actions.push(Action::Edit { clip: layer.clip.0, layer: layer.layer, anchor: 0, caret: len });
            }
            _ if press.clicks >= 2 => self.actions.push(Action::SelectClipAt(press.at)),
            Some(layer) => {
                self.actions.push(Action::EndEdit);
                // Shift-click adds or removes a layer of the selected graphic, ⌘/Ctrl-click removes
                // it (#2186); a plain click selects only it
                let (shift, command) = (press.mods.shift, press.mods.cmd);
                let layers = if (shift || command) && Some(layer.clip) == self.scene.clip {
                    let mut kept: Vec<usize> = self.scene.selected.iter().copied().filter(|x| *x != layer.layer).collect();
                    if shift && !layer.selected {
                        kept.push(layer.layer);
                    }
                    kept
                } else {
                    vec![layer.layer]
                };
                self.actions.push(Action::Run("graphics.selectLayer".into(), json!({"clip": layer.clip.0, "layers": layers})));
            }
            None => self.actions.push(Action::Deselect),
        }
    }

    fn cancel(&mut self, _reason: CancelReason, _cx: &mut ToolContext<'_>) {
        self.press = None;
    }

    /// The moved layers' outlines while a move runs; the host paints the snap lines.
    fn paint(&self, draw: &Draw<'_>, cx: &ToolContext<'_>) {
        let (Some(space), Some(style)) = (cx.space(), cx.style()) else { return };
        let Some(press) = self.press.as_ref().filter(|press| press.dragged) else { return };
        let Some(layer) = &press.layer else { return };
        let line = style.color(style.tokens.color.overlay.ghost);
        for quad in &layer.quads {
            let points = quad.iter().map(|p| space.view.to_screen(*p + press.by)).collect();
            draw.stroke(&PaintShape::Polygon(points), StrokeWidth::Thin, line);
        }
    }

    fn cursor(&self, cx: &ToolContext<'_>) -> Cursor {
        let moving = self.press.as_ref().is_some_and(|press| press.dragged && press.layer.is_some());
        let over = cx.space().zip(cx.pointer).is_some_and(|(space, pointer)| self.scene.at(space.view.to_doc(pointer.pos), cx, false).is_some());
        Cursor::System(if moving || over { CursorIcon::Move } else { CursorIcon::Default })
    }

    fn command_form(&self) -> ToolPath {
        ToolPath::Command("graphics.set")
    }
}

/// The Type and Vertical Type tools: a click on a text layer puts the caret there; a click
/// elsewhere makes point text with a caret; a Type drag away from text draws the box of new
/// paragraph text, outlined in the bad tone while it is drawn.
#[derive(Default)]
struct TypeTool {
    vertical: bool,
    scene: Scene,
    press: Option<TypePress>,
    actions: Vec<Action>,
}

/// A press of the Type tool, from the press to its release.
struct TypePress {
    at: Point,
    on_text: bool,
    dragged: bool,
    /// The far corner of the box being drawn.
    corner: Option<Point>,
}

impl CanvasTool for TypeTool {
    fn press(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) -> ToolAction {
        let Some(space) = cx.space() else { return ToolAction::Ignored };
        let at = space.view.to_doc(pointer.pos);
        let on_text = self.scene.at(at, cx, true).is_some();
        self.press = Some(TypePress { at, on_text, dragged: false, corner: None });
        ToolAction::Claimed
    }

    fn drag(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) {
        let Some(space) = cx.space() else { return };
        let vertical = self.vertical;
        let Some(press) = self.press.as_mut() else { return };
        press.dragged = true;
        if !vertical && !press.on_text {
            press.corner = Some(space.view.to_doc(pointer.pos));
        }
    }

    fn release(&mut self, _pointer: &ToolPointer, cx: &mut ToolContext<'_>) {
        let Some(press) = self.press.take() else { return };
        if let Some(corner) = press.corner {
            self.actions.push(Action::EndEdit);
            self.actions.push(Action::NewText { at: press.at, corner: Some(corner), vertical: false });
            return;
        }
        if press.dragged {
            return;
        }
        match self.scene.at(press.at, cx, true) {
            Some(v) => {
                let caret = caret_at(v, press.at);
                edit(&mut self.actions, v, caret, caret);
            }
            None => self.actions.push(Action::NewText { at: press.at, corner: None, vertical: self.vertical }),
        }
    }

    fn cancel(&mut self, _reason: CancelReason, _cx: &mut ToolContext<'_>) {
        self.press = None;
    }

    /// The box of the paragraph text being drawn: the overlay line at its thin width, in the bad tone.
    fn paint(&self, draw: &Draw<'_>, cx: &ToolContext<'_>) {
        let (Some(space), Some(style)) = (cx.space(), cx.style()) else { return };
        let Some((at, corner)) = self.press.as_ref().and_then(|press| press.corner.map(|corner| (press.at, corner))) else { return };
        let corners = [at, Point::new(corner.x, at.y), corner, Point::new(at.x, corner.y)];
        let points = corners.iter().map(|p| space.view.to_screen(*p)).collect();
        draw.stroke(&PaintShape::Polygon(points), StrokeWidth::Thin, style.tone(Tone::Bad));
    }

    fn cursor(&self, _cx: &ToolContext<'_>) -> Cursor {
        Cursor::System(CursorIcon::Text)
    }

    fn command_form(&self) -> ToolPath {
        ToolPath::Command("graphics.newText")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_engine::Session;

    /// The Program Type tool carries the finished title's look to a new independent Graphic even
    /// after deselection and moving the playhead earlier in the sequence.
    #[test]
    fn blank_canvas_type_click_creates_a_separate_styled_graphic() {
        check_blank_canvas_title(20.0, Some(10.0));
    }

    #[test]
    fn blank_canvas_type_click_inherits_while_the_source_title_is_visible() {
        check_blank_canvas_title(0.0, None);
    }

    fn check_blank_canvas_title(start: f64, seek: Option<f64>) {
        let mut session = Session::default();
        session.execute("file.newSequence", json!({"name": "Titles", "width": 1920, "height": 1080, "video": 1, "audio": 1})).unwrap();
        let first =
            session.execute("graphics.newText", json!({"text": "Source", "time": filmcraft_time::Tick::from_seconds_f64(start).0, "seconds": 5})).unwrap();
        let source = ClipId(first["clip"].as_u64().unwrap());
        session.execute("graphics.set", json!({"clip": source.0, "props": {"font": "JetBrains Mono", "size": 156}})).unwrap();
        session.execute("edit.deselectAll", json!({})).unwrap();
        if let Some(seconds) = seek {
            session.execute("playhead.set", json!({"time": filmcraft_time::Tick::from_seconds_f64(seconds).0})).unwrap();
        }
        let mut app = FilmcraftApp::new(session, &egui::Context::default());

        apply(
            &mut app,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0)),
            (1920, 1080),
            Action::NewText { at: Point::new(800.0, 600.0), corner: None, vertical: false },
        );

        let fresh = app.session.state.selection.iter().copied().find(|clip| *clip != source).expect("the Type click selected a new Graphic");
        let item = app.session.active_sequence().unwrap().find_item(fresh).unwrap().1;
        let layer = item.effects.iter().find(|effect| effect.effect == filmcraft_project::graphic::TEXT_LAYER).unwrap();
        assert!(matches!(&layer.params["font"].value, filmcraft_project::ParamValue::Text(font) if font == "JetBrains Mono"));
        assert_eq!(layer.params["size"].value, filmcraft_project::ParamValue::Float(156.0));
        let item_count: usize = app.session.active_sequence().unwrap().video_tracks.iter().map(|track| track.items.len()).sum();
        assert_eq!(item_count, 2, "the click created a separate timeline Graphic");
        let original = app.session.execute("graphics.list", json!({"clip": source.0})).unwrap();
        assert_eq!(original["layers"].as_array().unwrap().len(), 1, "the source Graphic keeps its single layer");
    }
}
