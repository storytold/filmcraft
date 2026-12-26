use craft::behavior::geometry::{BoxAllow, BoxPart, BoxRules, BoxState, ScaleOrigin, ScaleRule};
use craft::behavior::kurbo::{BezPath, Point, Rect as DocRect};
use craft::draw::ui::corner::{CornerKind, CornerPoint, CornerTarget, CornerWidgets};
use craft::draw::ui::transform::{OverflowMark, TransformBox, TransformReach};
use craft::theme::variant::Tone;
use craft::ui::canvas::{CanvasBody as _, canvas_space};
use craft::ui::canvas_controls::SelectionOutline;
use craft::ui::contract::{Bind, BodyCx, Props as _, Show as _};
use craft::ui::runtime::env::Env;

use super::canvas::{canvas_target, screen_scale, sp, to_canvas, visible_layers};
use super::handles::{is_paragraph, props_for};
use super::layer_identity::layer_display_name_view;
use super::text_of;
use super::{FilmcraftApp, LayerContent, LayerView, Pos2, Rect, Tool, Value, json, pos2, selected_graphic, text_layout};
use crate::panels::monitor::Which;
use crate::panels::monitor_view;

/// `graphics.newText` for the Type tool: point text at `at`, or paragraph text in the box from
/// `at` to `corner`.
pub(super) fn new_text_action(app: &FilmcraftApp, pic: Rect, frame: (u32, u32), at: Pos2, corner: Option<Pos2>) -> (String, Value) {
    let (into, m) = canvas_target(app, pic, frame);
    let a = to_canvas(&m, at);
    let size = 100.0 * frame.1 as f64 / 1080.0;
    let mut prm = json!({"text": "", "position": [a.x, a.y], "size": size.round()});
    if let Some(b) = corner.map(|c| to_canvas(&m, c)) {
        let (w, h) = ((b.x - a.x).abs(), (b.y - a.y).abs());
        // a box too small to hold a letter was meant as a click
        if w >= 4.0 && h >= 4.0 {
            prm["position"] = json!([a.x.min(b.x), a.y.min(b.y)]);
            prm["box"] = json!([w, h]);
        }
    }
    if let Some(cl) = into {
        prm["clip"] = json!(cl.0);
    }
    ("graphics.newText#edit".into(), prm)
}

/// The Program canvas's document: the picture at its display aspect in square document units
/// (the sequence width times the pixel aspect, by the height), and the sequence frame size.
/// `visible_layers` and `canvas_target` over this rectangle map layers into document units.
pub(super) fn program_doc(app: &FilmcraftApp) -> Option<(Rect, (u32, u32))> {
    let frame = monitor_view::frame_size(app, Which::Program)?;
    let aspect = monitor_view::pixel_aspect(app, Which::Program);
    if !aspect.is_finite() || aspect <= 0.0 {
        return None;
    }
    Some((Rect::from_min_max(pos2(0.0, 0.0), pos2((f64::from(frame.0) * aspect) as f32, frame.1 as f32)), frame))
}

/// A click on the Program monitor's empty space (the picture's, or around it): end the text edit
/// and let go of the selected graphic layers and mask (#683).
pub(crate) fn deselect_on_monitor(app: &mut FilmcraftApp) {
    super::session::end(app);
    app.session.state.graphic_layers.clear();
    if app.session.state.selected_mask.is_some()
        && let Err(e) = app.session.execute("masks.select", json!({"none": true}))
    {
        app.ui.status = e.to_string();
    }
}

/// The graphics controls of the Program canvas, shown in its body after the picture: a display
/// framework display part for every visible layer without a box, and while a graphics tool is active a transform box (and a
/// rectangle's corner widget) on each selected layer of the selected graphic, or the red outline
/// of the layer whose text is being typed into. The boxes take presses with the Selection and Type
/// tools; with the shape and pen tools they only show.
pub(crate) fn canvas_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, body: &mut BodyCx<'_>) {
    let Some((doc, frame)) = program_doc(app) else { return };
    let Some(space) = canvas_space(&Env::of(ui).view()) else { return };
    let tool = app.ui.tool;
    let shown = matches!(tool, Tool::Selection | Tool::Type | Tool::VerticalType | Tool::Rectangle | Tool::Ellipse | Tool::Pen);
    let reach = if matches!(tool, Tool::Selection | Tool::Type | Tool::VerticalType) { TransformReach::Box } else { TransformReach::Shown };
    let views = visible_layers(app, doc, frame);
    let sel_clip = selected_graphic(app).map(|(c, _)| c);
    let sel_layers = app.session.state.graphic_layers.clone();
    let typed = app.ui.gfx_edit.as_ref().map(|e| (e.clip, e.layer));
    let rect = ui.max_rect();
    for v in &views {
        let key = format!("program.layer.{}.{}", v.clip.0, v.layer);
        let name = layer_display_name_view(app, v);
        let quad = v.quad().map(|p| space.view.to_screen(point(p)));
        let has_box = shown && Some(v.clip) == sel_clip && typed != Some((v.clip.0, v.layer)) && sel_layers.contains(&v.layer);
        // A layer with a transform box is that part itself (same key); the others are display parts.
        if !has_box {
            body.display_part(key.clone(), Rect::from_points(&quad));
        }
        if !shown || Some(v.clip) != sel_clip {
            continue;
        }
        let layer = SelectedLayer { view: v, key, name, reach, rect };
        if typed == Some((v.clip.0, v.layer)) {
            layer.show_typed(ui);
        } else if sel_layers.contains(&v.layer) {
            layer.show_box(app, ui);
            layer.show_corners(app, ui);
        }
    }
}

/// A layer of the selected graphic with its controls on the canvas body `rect`.
struct SelectedLayer<'a> {
    /// The layer, mapped into document units.
    view: &'a LayerView,
    key: String,
    name: String,
    reach: TransformReach,
    rect: Rect,
}

impl SelectedLayer<'_> {
    /// The undo merge key of the layer's edits.
    fn merge_key(&self) -> String {
        format!("graphics:{}:{}", self.view.clip.0, self.view.layer)
    }

    /// The layer being typed into: its box outlined in the bad tone, no handles.
    fn show_typed(&self, ui: &mut egui::Ui) {
        let quad = self.view.quad().map(point);
        let mut path = BezPath::new();
        path.move_to(quad[0]);
        for p in &quad[1..] {
            path.line_to(*p);
        }
        path.close_path();
        let paths = [path];
        let _ = SelectionOutline::solid(self.name.clone(), &paths).color(Tone::Bad).show_at(ui, self.rect);
    }

    /// The layer's transform box, its drags carried out as `graphics.set` (one undo step each).
    /// Point text scales about its anchor point (the box's reference point), a paragraph box
    /// resizes freely down to half its font size, shapes and paths stretch; nothing rotates, skews
    /// or distorts. A press inside the box is the tool's (a move, a selection, a caret).
    fn show_box(&self, app: &mut FilmcraftApp, ui: &mut egui::Ui) {
        let v = self.view;
        let quad = v.quad().map(point);
        let anchor = point(sp(&v.to_screen, v.spec.transform.anchor.x as f32, v.spec.transform.anchor.y as f32));
        let built = BoxState::new(quad, anchor);
        // While a drag runs, the widget compares the box it gave back (its corners and its
        // reference point, which scales with the box) with the box the layer now shows. The layer
        // keeps its anchor point on its spot, so its reference point differs from the proposal:
        // hand the proposal back while the corners are the proposal's, or the drag reads as the app
        // changing the box and is cancelled after its first update.
        let kept_id = egui::Id::unique(("graphics-box-proposal", &self.key));
        let kept: Option<BoxState> = ui.ctx().data(|d| d.get_temp(kept_id));
        let same = |a: Point, b: Point| (a.x - b.x).abs() < 1e-2 && (a.y - b.y).abs() < 1e-2;
        let shown = match kept {
            Some(k) if k.quad.iter().zip(&built.quad).all(|(a, b)| same(*a, *b)) => k,
            _ => built,
        };
        let mut state = shown;
        // document units per layer pixel
        let unit = f64::from(screen_scale(&v.to_screen));
        let paragraph = text_of(&v.spec).filter(|t| is_paragraph(t));
        let rules = match (text_of(&v.spec), paragraph) {
            (_, Some(t)) => BoxRules::default().with_scale(ScaleRule::Free).with_aspect_linked(false).with_min_side(f64::from(t.size * 0.5).max(1.0) * unit),
            (Some(_), None) => BoxRules::default().with_scale(ScaleRule::Proportional).with_scale_origin(ScaleOrigin::Reference),
            (None, None) => BoxRules::default().with_scale(ScaleRule::Free).with_min_side(unit),
        }
        .with_allow(BoxAllow::new(false, false, false));
        // The box's own node (the layer's key) is the layer's rectangle on screen, as for a layer
        // without a box, with a few points around it: a grab a quarter of the way in must stay off the edge handles.
        let box_rect = match canvas_space(&Env::of(ui).view()) {
            Some(space) => {
                let mut screen = Rect::NOTHING;
                for p in quad {
                    screen.extend_with(space.view.to_screen(p));
                }
                screen.expand(4.0).intersect(self.rect.expand(4.0))
            }
            None => self.rect,
        };
        let output = TransformBox::new(self.name.clone(), Bind::bound(&mut state), DocRect::from_points(quad[0], quad[2]), 0.0)
            .automation_key(self.key.clone())
            .rules(rules)
            .inside_moves(false)
            .session_arrows(false)
            .session_commit(false)
            .overflow(paragraph.is_some_and(|t| text_layout(t).overflow))
            .overflow_mark(OverflowMark::Alert)
            .reach(self.reach)
            .show_at(ui, box_rect);
        let merge = self.merge_key();
        // A press on the reference point that never moved is a click on the layer: the box takes
        // that press, so the selection the tool would make is made here (Shift or ⌘/Ctrl takes the
        // layer out of the selection, a plain click selects only it).
        if matches!(output.clicked, Some((BoxPart::Pivot, _))) {
            let mods = ui.input(|i| i.modifiers);
            let layers: Vec<usize> =
                if mods.shift || mods.command { app.session.state.graphic_layers.iter().copied().filter(|x| *x != v.layer).collect() } else { vec![v.layer] };
            run_actions(app, vec![("graphics.selectLayer".into(), json!({"clip": v.clip.0, "layers": layers}))]);
        }
        for event in output.edit.events {
            let after = event.value().copied().unwrap_or(shown);
            let params = json!({"clip": v.clip.0, "layer": v.layer, "props": props_for(v, &shown, &after)});
            match &event {
                craft::behavior::EditEvent::Begin { .. } | craft::behavior::EditEvent::Update { .. } => {
                    ui.ctx().data_mut(|d| d.insert_temp(kept_id, after));
                }
                craft::behavior::EditEvent::Commit { .. } | craft::behavior::EditEvent::Cancel { .. } => {
                    ui.ctx().data_mut(|d| d.remove::<BoxState>(kept_id));
                }
                _ => {}
            }
            if let Err(e) = crate::value_edit::run(app, &event.map(|_| ()), "graphics.set", params, &merge) {
                app.ui.status = e;
            }
        }
    }

    /// A rectangle's corner widget: one radius for all four corners, at most half the shorter
    /// side and never below 0, carried out as `graphics.set {corner_radius}`.
    fn show_corners(&self, app: &mut FilmcraftApp, ui: &mut egui::Ui) {
        let v = self.view;
        let LayerContent::Shape(shape) = &v.spec.content else { return };
        if shape.shape != 0 {
            return;
        }
        let unit = f64::from(screen_scale(&v.to_screen)).max(1e-9);
        let half = (f64::from(shape.size.0.min(shape.size.1)) / 2.0).max(0.0);
        let radius = f64::from(shape.corner_radius).clamp(0.0, half);
        let quad = v.quad().map(point);
        // The radius the widget proposed last, while the engine holds its f32 rounding: the widget
        // compares its bound value with its own proposal, and a rebuilt radius differing in the
        // last bits would read as the app changing the value under the drag.
        let kept_id = egui::Id::unique(("graphics-corner-radius", &self.key));
        let kept: Option<(f32, f64)> = ui.ctx().data(|d| d.get_temp(kept_id));
        let shown_radius = match kept {
            Some((stored, screen)) if stored == shape.corner_radius => screen,
            _ => radius * unit,
        };
        let corners = (0..4).map(|i| CornerPoint::new(quad[i], quad[(i + 3) % 4], quad[(i + 1) % 4], shown_radius, CornerKind::Round)).collect();
        let mut targets = vec![CornerTarget::new(0, corners, false)];
        let output = CornerWidgets::new(tl!("Corner radius"), Bind::bound(&mut targets))
            .automation_key(format!("{}.corner", self.key))
            .reach(self.reach)
            .show_at(ui, self.rect);
        let merge = self.merge_key();
        for event in output.edit.events {
            let proposed = event.value().and_then(|t| t.first()).and_then(|t| t.corners.first()).map(|c| c.radius);
            let after = proposed.map_or(radius, |r| (r / unit).clamp(0.0, half));
            // The proposal is kept only while the drag runs: after it the handles follow the radius at the view's
            // scale again, so a zoom or a resized monitor moves them with the picture.
            match (&event, proposed) {
                (craft::behavior::EditEvent::Commit { .. } | craft::behavior::EditEvent::Cancel { .. }, _) => {
                    ui.ctx().data_mut(|d| d.remove::<(f32, f64)>(kept_id));
                }
                (_, Some(screen)) => {
                    ui.ctx().data_mut(|d| d.insert_temp(kept_id, (after as f32, screen)));
                }
                _ => {}
            }
            let params = json!({"clip": v.clip.0, "layer": v.layer, "props": {"corner_radius": after}});
            if let Err(e) = crate::value_edit::run(app, &event.map(|_| ()), "graphics.set", params, &merge) {
                app.ui.status = e;
            }
        }
    }
}

fn point(p: Pos2) -> Point {
    Point::new(f64::from(p.x), f64::from(p.y))
}

/// Run the canvas tools' accepted `graphics.*` commands in order; `#edit` opens the text edit on
/// the layer the command created or selected.
pub(super) fn run_actions(app: &mut FilmcraftApp, actions: Vec<(String, Value)>) {
    for (cmd, p) in actions {
        let (cmd, then_edit) = match cmd.strip_suffix("#edit") {
            Some(c) => (c.to_string(), true),
            None => (cmd, false),
        };
        let before = app.session.undo_mark();
        match app.session.execute(&cmd, p) {
            Ok(r) => {
                if then_edit && let (Some(c), Some(l)) = (r["clip"].as_u64(), r["layer"].as_u64()) {
                    app.ui.focused = crate::dock::PanelKind::Program;
                    super::session::start(app, c, l as usize, craft::text::ui::editor::TextSelection::caret_at(0));
                    let made = app.session.undo_mark();
                    let produced = std::sync::Arc::downgrade(&app.session.project);
                    if let Some(edit) = &mut app.ui.gfx_edit {
                        edit.created = Some(crate::state::MadeLayer { before, made, after: made, produced });
                    }
                }
            }
            Err(e) => app.ui.status = e.to_string(),
        }
    }
}
