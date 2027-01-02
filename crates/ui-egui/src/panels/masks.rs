//! Effect masks in the UI: the mask rows of Effect Controls (create ellipse / rectangle / pen
//! masks, per-mask Path / Feather / Opacity / Expansion / Inverted / mode, mask tracking) and the
//! selected mask's controls on the Program canvas (vertices, Bézier handles, the whole mask, the
//! feather and expansion handles, the corner-roundness widgets; the pen draws a Bézier mask).
//!
//! Automation ids: `effectControls.<effect>.mask.{ellipse,rectangle,pen}`,
//! `effectControls.<effect>.mask<k>` (+ `.mode`, `.inverted`, `.track.{back,backFrame,fwdFrame,fwd}`,
//! `.trackMethod`, and the parameter rows `effectControls.<effect>.mask<k>.<param>.*`); on the
//! Program canvas the controls are keyed `program.mask`: `program.mask.vertex.<i>`, the feather
//! (`program.mask.offset.0`) and expansion (`program.mask.expansion.offset.0`) handles, and a widget per
//! roundable corner (`program.mask.widget.<i>`).

use filmcraft_geom::Vec2;
use filmcraft_project::{ClipId, EffectInstance, MaskPath, MaskVertex, TrackItem};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// The mask pen the Program canvas is drawing a mask with (`app.mask_pen`).
#[derive(Debug)]
pub(crate) struct MaskPen {
    clip: ClipId,
    effect: usize,
    tool: craft::draw::ui::pen::PenTool,
}

/// Arms the pen for a mask on an effect.
pub(crate) fn start_pen(app: &mut FilmcraftApp, clip: ClipId, effect: usize) {
    let mut tool = craft::draw::ui::pen::PenTool::new();
    tool.shape(craft::draw::ui::pen::PenShape::closed(3));
    // production's pen draws a line from the last vertex to the pointer: FilmCraft has no Path Options, so the rubber band
    // is always on
    let mut options = craft::draw::ui::pen::PathOptionsSettings::default();
    options.rubber_band = true;
    tool.path_options(options);
    app.mask_pen = Some(MaskPen { clip, effect, tool });
    app.ui.status = tl!("Click in the Program monitor to place mask points (drag for curves); click the first point or press Enter to close").into();
}

/// Clip pixels to Program document points where the render places them at `time` (Motion, and Auto Reframe's cover): square-pixel document coordinates
/// (frame width × pixel aspect, as `graphics::visible_layers` takes them). `None` without a frame, or while the
/// Motion collapses the clip, which then takes no edits.
fn clip_to_doc(app: &FilmcraftApp, item: &TrackItem, time: Tick) -> Option<craft::behavior::kurbo::Affine> {
    use crate::panels::{monitor::Which, monitor_view};
    use craft::behavior::kurbo::Affine;

    let frame = monitor_view::frame_size(app, Which::Program)?;
    let par = monitor_view::pixel_aspect(app, Which::Program);
    if !par.is_finite() || par <= 0.0 {
        return None;
    }
    let seq = app.session.active_sequence()?;
    let size = filmcraft_render::source_size(&app.session.project, item.item).unwrap_or(frame);
    let m = filmcraft_render::layer_matrix(&app.session.project, seq, item, size, filmcraft_render::source_par(&app.session.project, item.item), time);
    m.inverse()?;
    Some(Affine::scale_non_uniform(par, 1.0) * Affine::new([m.a, m.b, m.c, m.d, m.e, m.f]))
}

/// The clip as the pen's new mask leaves it: `masks.add` gives `effect` an Add mask, and once Auto
/// Reframe itself is masked the render no longer applies its cover, so the drawn path goes into
/// clip pixels through that placement.
fn with_new_mask(item: &TrackItem, effect: usize) -> TrackItem {
    let mut item = item.clone();
    if let Some(e) = item.effects.get_mut(effect) {
        e.masks.push(filmcraft_project::Mask::new("", MaskPath::rect(0.0, 0.0, 1.0, 1.0)));
    }
    item
}

fn point(v: Vec2) -> craft::behavior::kurbo::Point {
    craft::behavior::kurbo::Point::new(v.x, v.y)
}

/// The unit normals of the closed outline `points`: of the edge from each point to the next, and at each point across the
/// chord of its neighbours, outward.
fn normals(points: &[craft::behavior::kurbo::Point]) -> impl Fn(usize, usize) -> craft::behavior::kurbo::Vec2 {
    use craft::behavior::kurbo::Vec2;

    let n = points.len();
    let area: f64 = (0..n).map(|i| points[i].to_vec2().cross(points[(i + 1) % n].to_vec2())).sum();
    let sign = if area >= 0.0 { 1.0 } else { -1.0 };
    move |from, to| {
        let along = points[to] - points[from];
        let length = along.hypot();
        if length == 0.0 { Vec2::ZERO } else { Vec2::new(along.y, -along.x) * (sign / length) }
    }
}

/// The edge of the closed outline `points` moved outward by `by`, as the mask is drawn: each side at that distance, and
/// round where it turns about a corner.
fn contour(points: &[craft::behavior::kurbo::Point], by: f64) -> craft::behavior::kurbo::BezPath {
    use craft::behavior::kurbo::{BezPath, Vec2};

    /// The most an arc turns from one of its points to the next.
    const STEP: f64 = std::f64::consts::PI / 24.0;
    let n = points.len();
    let normal = normals(points);
    let mut out = Vec::new();
    for (i, &p) in points.iter().enumerate() {
        let (a, b) = (normal((i + n - 1) % n, i), normal(i, (i + 1) % n));
        let (along, turn) = (a.dot(b), a.cross(b));
        // the side of the corner the contour is on: the outer one is an arc about it
        let outer = turn * by * a.cross(points[i] - points[(i + n - 1) % n]).signum() > 0.0;
        if outer {
            let angle = turn.atan2(along);
            let steps = (angle.abs() / STEP).ceil().max(1.0);
            out.extend((0..=steps as usize).map(|k| {
                let (sin, cos) = (angle * k as f64 / steps).sin_cos();
                p + Vec2::new(a.x * cos - a.y * sin, a.x * sin + a.y * cos) * by
            }));
        } else if along > -0.9 {
            // where the two moved sides meet
            out.push(p + (a + b) * (by / (1.0 + along)));
        } else {
            out.push(p);
        }
    }
    let mut path = BezPath::new();
    for (i, &p) in out.iter().enumerate() {
        if i == 0 { path.move_to(p) } else { path.line_to(p) }
    }
    path.close_path();
    path
}

/// Three points an offset handle stands on as it does on the closed outline `points`, `by` further out. It takes the top
/// or bottom point of what it is given and the normal there: on a contour, those change with the distance, and a handle
/// being dragged would jump to another point or leave the pointer.
fn handle_base(points: &[craft::behavior::kurbo::Point], by: f64, top: bool) -> Option<[craft::behavior::kurbo::Point; 3]> {
    let n = points.len();
    let height = |&a: &usize, &b: &usize| points[a].y.total_cmp(&points[b].y);
    let at = if top { (0..n).min_by(height) } else { (0..n).max_by(height) }?;
    let (before, after) = ((at + n - 1) % n, (at + 1) % n);
    let normal = normals(points)(before, after);
    let (p, out) = (points[at], normal * by);
    // three points in a line have no outside: the neighbours go inward
    let flat = (points[before] - p).cross(points[after] - p).abs() < 1e-9;
    let back = if flat { out - normal } else { out };
    let (before, after) = (points[before] + back, points[after] + back);
    // of points at one height the first is taken as the top, the last as the bottom
    Some(if top { [p + out, after, before] } else { [after, before, p + out] })
}

/// The masks' controls on the Program canvas, after the picture and graphics controls. They work in clip
/// pixels through the clip's Motion, so a drag, an offset and a corner radius are the mask's own numbers.
pub(crate) fn canvas_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    use craft::behavior::EditEvent;
    use craft::draw::ui::corner::{CornerKind, CornerPoint, CornerTarget, CornerWidgets};
    use craft::draw::ui::offset::{OffsetHandle, OffsetHandles, OffsetMark, OffsetPlace};
    use craft::draw::ui::pen::{AnchorDelete, BezierHit, BezierOverlay, BezierTool, EditPath, EditSubpath, HandlesShown, Knot, PathSelection};
    use craft::ui::canvas_controls::SelectionOutline;
    use craft::ui::contract::{Bind, CanvasControl as _, CanvasLayer, Props as _, Show as _};
    use std::hash::{Hash, Hasher};

    // the pen wins: no mask is edited while one is drawn
    if app.mask_pen.is_some() {
        return;
    }
    let Some(sel) = app.session.state.selected_mask else { return };
    // the mask stays selected: its controls come back with its clip (#1341)
    if !app.session.state.selection.contains(&sel.clip) {
        return;
    }
    let ph = app.session.playhead();
    let Some(item) = app.session.active_sequence().and_then(|seq| seq.find_item(sel.clip)).map(|(_, item)| item.clone()) else { return };
    if ph < item.start || ph >= item.end() {
        return;
    }
    let Some(mask) = item.effects.get(sel.effect).and_then(|e| e.masks.get(sel.mask)) else { return };
    let mt = item.effect_time_at(ph);
    let Some(to_doc) = clip_to_doc(app, &item, mt) else { return };
    let path = mask.path_at(mt);
    let feather = mask.feather.f64_at(mt).max(0.0);
    let expansion = mask.expansion.f64_at(mt);
    // The selection names vertices by index: a path with another vertex count (an edit, an undo, a command) is
    // another path, and the selection goes.
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    (sel.clip.0, sel.effect, sel.mask, path.vertices.len()).hash(&mut hash);
    let key = hash.finish();
    if app.ui.mask_vertices.path != Some(key) {
        app.ui.mask_vertices = PathSelection::new(Some(key), Vec::new(), None);
    }
    let knots = path.vertices.iter().map(|v| Knot::new(point(v.p), point(v.p + v.t_in), point(v.p + v.t_out), !v.is_corner())).collect();
    let mut paths = vec![EditPath::new(key, vec![EditSubpath::new(knots, path.closed)]).copies(false)];
    let canvas_rect = ui.max_rect();
    let merge = format!("mask:{}:{}:{}", sel.clip.0, sel.effect, sel.mask);
    let target = json!({"clip": sel.clip.0, "effect": sel.effect, "mask": sel.mask});
    let mut out = BezierOverlay::new(tl!("Mask path"), Bind::bound(&mut paths), &app.ui.mask_vertices)
        .automation_key("program.mask")
        .object_transform(to_doc)
        .tool(BezierTool::Direct)
        .handles(HandlesShown::All)
        .body_drag(true)
        .anchor_tip(craft::ui::runtime::env::Label::from(if cfg!(target_os = "macos") {
            tl!("Drag: move · Alt-click: smooth/corner · Cmd-click: delete")
        } else {
            tl!("Drag: move · Alt-click: smooth/corner · Ctrl-click: delete")
        }))
        .show_at(ui, canvas_rect);
    if out.clicked_empty {
        crate::panels::graphics::deselect_on_monitor(app);
        return;
    }
    // Direct Selection owns the hit test and drags. Remember the part under the press so that a
    // small movement on release can't turn an insertion into a deletion or select another vertex.
    let press = ui.scope_id().with("mask-point-click");
    let (down, up, mods) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_released(), i.modifiers));
    type Press = (Option<BezierHit>, egui::Modifiers, bool);
    if down {
        ui.ctx().data_mut(|d| d.insert_temp::<Press>(press, (out.hover, mods, false)));
    }
    // The overlay starts a drag at its own slop, which is shorter than egui's click distance and has no
    // time limit: any edit the overlay raised during the press makes it a drag, whatever egui calls it.
    let dragged = !out.edit.events.is_empty();
    if dragged && !up {
        ui.ctx().data_mut(|d| {
            if let Some((hit, mods, _)) = d.get_temp::<Press>(press) {
                d.insert_temp::<Press>(press, (hit, mods, true));
            }
        });
    }
    if up
        && let Some((Some(hit), mods, was_dragged)) = ui.ctx().data_mut(|d| d.remove_temp::<Press>(press))
        && !was_dragged
        && !dragged
        && !mods.shift
        && mods.command != mods.alt
    {
        match hit {
            BezierHit::Segment { path, segment, t, .. } if path == key && mods.command => out.insert = Some((key, segment, t)),
            BezierHit::Anchor { path, knot, .. } if path == key && mods.command => out.delete = Some(AnchorDelete::new(key, vec![knot], true)),
            BezierHit::Anchor { path, knot, .. } if path == key && mods.alt => {
                out.select = Some(PathSelection::new(Some(key), vec![knot], None));
                let mut params = target.clone();
                params["vertex"] = json!(knot.knot);
                if let Err(err) = app.session.execute("masks.toggleVertexSmooth", params) {
                    app.ui.status = err.to_string();
                }
            }
            _ => {}
        }
    }
    if let Some(selection) = out.select {
        app.ui.mask_vertices = selection;
    }
    for event in out.edit.events {
        let event = event
            .map(|paths| paths.first().and_then(|p| p.subpaths.first()).map_or(Value::Null, |sub| filmcraft_engine::masks::path_to_json(&mask_path_of(sub))));
        let mut params = target.clone();
        params["path"] = event.value().filter(|v| !v.is_null()).cloned().unwrap_or_else(|| filmcraft_engine::masks::path_to_json(&path));
        if let Err(err) = crate::value_edit::run(app, &event, "masks.set", params, &merge) {
            app.ui.status = err;
        }
    }
    if let Some(delete) = out.delete {
        let mut indices: Vec<_> = delete.anchors.iter().filter(|k| k.subpath == 0).map(|k| k.knot).collect();
        indices.sort_unstable();
        indices.dedup();
        // one Delete of several anchors is one undo step
        let removed = app.session.edit_group(tl!("Delete Mask Vertices"), |session| {
            for index in indices.into_iter().rev() {
                let mut params = target.clone();
                params["vertex"] = json!(index);
                session.execute("masks.removeVertex", params)?;
            }
            Ok(())
        });
        if let Err(err) = removed {
            app.ui.status = err.to_string();
        }
    }
    if let Some((_, knot, t)) = out.insert {
        let mut params = target.clone();
        params["after"] = json!(knot.knot);
        params["split"] = json!(t);
        if let Err(err) = app.session.execute("masks.addVertex", params) {
            app.ui.status = err.to_string();
        }
    }
    // The feather and expansion handles after the path: a canvas member shown later stands above the earlier ones for
    // presses, whatever their hit levels, and at no feather the feather handle lies on the top vertex, where
    // production's drag moves the feather. They paint under the path's anchors and handles, as production draws them.
    if path.closed {
        let mut outline: Vec<_> = path.flatten(0.5).into_iter().map(point).collect();
        outline.dedup();
        if outline.len() > 1 && outline.first() == outline.last() {
            outline.pop();
        }
        // The feather handle sits half the feather outside the expansion contour and moves at twice the pointer. Each
        // handle is its own control on its own contour: a handle placed by its distance has another distance once its
        // drag changes the mask, which the control takes for a change by the app and ends the drag.
        let offsets = [
            ("program.mask", "feather", tl!("Feather"), feather, expansion + feather / 2.0, OffsetMark::Circle, OffsetPlace::Top),
            ("program.mask.expansion", "expansion", tl!("Expansion"), expansion, expansion, OffsetMark::Diamond, OffsetPlace::Bottom),
        ];
        let contours: Vec<_> = offsets.iter().filter(|o| o.4 != 0.0 && outline.len() > 2).map(|o| to_doc * contour(&outline, o.4)).collect();
        let _ = SelectionOutline::dashed(tl!("Mask offsets"), &contours).canvas_layer(CanvasLayer::UnderControls).show_at(ui, canvas_rect);
        for (key, param, name, value, distance, mark, place) in offsets {
            let Some(base) = handle_base(&outline, distance, place == OffsetPlace::Top) else { continue };
            let handle = OffsetHandle::new(0, name, value, 0.0, mark, place);
            let mut handles = vec![if param == "feather" { handle.rate(2.0).min(0.0) } else { handle }];
            let output = OffsetHandles::new(name, &base, Bind::bound(&mut handles))
                .automation_key(key)
                .object_transform(to_doc)
                .canvas_layer(CanvasLayer::UnderControls)
                .show_at(ui, canvas_rect);
            for event in output.edit.events {
                // Begin carries no value: the gesture starts from the mask's own number
                let mut params = target.clone();
                params[param] = json!(event.value().and_then(|handles| handles.first()).map_or(value, |h| h.value));
                if let Err(err) = crate::value_edit::run(app, &event, "masks.set", params, &merge) {
                    app.ui.status = err;
                }
            }
        }
    }
    let n = path.vertices.len();
    // One drag rounds every sharp corner by one radius, so one widget stands for them, at the top-left-most corner,
    // as production's roundness handle.
    let corners: Vec<_> = path
        .roundable_corners()
        .into_iter()
        .min_by(|a, b| {
            let (pa, pb) = (path.vertices[*a].p, path.vertices[*b].p);
            (pa.x + pa.y).total_cmp(&(pb.x + pb.y))
        })
        .map(|i| {
            CornerPoint::new(point(path.vertices[i].p), point(path.vertices[(i + n - 1) % n].p), point(path.vertices[(i + 1) % n].p), 0.0, CornerKind::Round)
        })
        .into_iter()
        .collect();
    if !corners.is_empty() {
        let mut targets = app.corner_drag.clone().unwrap_or_else(|| vec![CornerTarget::new(key, corners, false)]);
        let output = CornerWidgets::new(tl!("Mask roundness"), Bind::bound(&mut targets))
            .automation_key("program.mask")
            .object_transform(to_doc)
            .show_at(ui, canvas_rect);
        // `masks.roundCorners` turns each corner into a fillet, so the drag rounds the corners once, on release
        for event in output.edit.events {
            match &event {
                EditEvent::Begin { .. } => app.corner_drag = Some(targets.clone()),
                EditEvent::Update { value, .. } => app.corner_drag = Some(value.clone()),
                _ => app.corner_drag = None,
            }
            let event = event.map(|targets| targets.first().and_then(|t| t.corners.first()).map_or(0.0, |c| (c.radius * 10.0).round() / 10.0));
            // the gesture's undo mark (and its cancel) only: its Commit alone changes the mask
            crate::value_edit::track(app, &event);
            let EditEvent::Commit { after: radius, .. } = event else { continue };
            if radius <= 0.0 {
                continue;
            }
            let mut params = target.clone();
            params["radius"] = json!(radius);
            if let Err(err) = app.session.execute("masks.roundCorners", params) {
                app.ui.status = err.to_string();
            }
        }
    }
}

/// The pen tool while `app.mask_pen` is `Some`: the `ToolHost::run` candidate between the eyedropper and the graphics tools.
pub(crate) fn pen_tool(app: &mut FilmcraftApp) -> Option<&mut craft::draw::ui::pen::PenTool> {
    app.mask_pen.as_mut().map(|pen| &mut pen.tool)
}

/// While the armed pen has a point to take back, its Delete and Backspace win over the focused panel's own (the
/// Timeline's Clear), as production's take-back ran before the shortcuts (prod masks.rs:764); a focused text field
/// keeps them. Captured for the pen's canvas `canvas` after `ToolHost::run`, so the host hands them to the pen as its
/// claimed deletes; the capture lapses with the pen's claim.
pub(crate) fn pen_holds_deletes(app: &mut FilmcraftApp, ctx: &egui::Context, canvas: egui::Id) {
    use craft::keymap::{Chord, Key, Mods};
    use craft::ui::canvas::CanvasTool as _;

    let Some(pen) = app.mask_pen.as_ref() else { return };
    if !pen.tool.claims().deletes || ctx.text_edit_focused() {
        return;
    }
    for key in [Key::Delete, Key::Backspace] {
        craft::ui::runtime::keys::capture(ctx, canvas, Chord::new(Mods::NONE, key));
    }
}

/// Undo the last anchor of the pen in progress; false when there is none.
pub(crate) fn pen_undo(app: &mut FilmcraftApp) -> bool {
    app.mask_pen.as_mut().is_some_and(|pen| pen.tool.remove_last())
}

/// Disarm the pen and discard its unfinished draft.
pub(crate) fn end_pen(app: &mut FilmcraftApp) {
    app.mask_pen = None;
}

/// Converts absolute Bézier handles to the mask's relative tangent vectors.
pub(crate) fn mask_path_of(path: &craft::draw::ui::pen::EditSubpath) -> MaskPath {
    MaskPath {
        vertices: path
            .knots
            .iter()
            .map(|k| MaskVertex {
                p: Vec2::new(k.anchor.x, k.anchor.y),
                t_in: Vec2::new(k.in_ctrl.x - k.anchor.x, k.in_ctrl.y - k.anchor.y),
                t_out: Vec2::new(k.out_ctrl.x - k.anchor.x, k.out_ctrl.y - k.anchor.y),
            })
            .collect(),
        closed: path.closed,
    }
}

/// Applies the pen's events of this canvas pass; the host calls it after `ToolHost::run`. A draft that ends
/// closed (a press on its first anchor, or Enter or Escape with enough anchors) becomes a Bézier mask in one undo
/// step; any end disarms the pen, as does the clip going.
pub(crate) fn pen_events(app: &mut FilmcraftApp) {
    use craft::behavior::EditEvent;
    use craft::draw::ui::pen::PenEvent;

    let Some(pen) = app.mask_pen.as_mut() else { return };
    let (clip, effect) = (pen.clip, pen.effect);
    let events = pen.tool.take_events();
    let Some(item) = app.session.active_sequence().and_then(|seq| seq.find_item(clip)).map(|(_, item)| item.clone()) else {
        app.mask_pen = None;
        return;
    };
    let mut committed = None;
    for event in events {
        match event {
            PenEvent::Edit(EditEvent::Commit { after, .. }) => committed = Some(after),
            PenEvent::Finished(_) => {
                app.mask_pen = None;
                let Some(drawn) = committed.take().filter(|path| path.closed) else { continue };
                // the pen draws in document points; the mask keeps clip pixels
                let time = crate::panels::effect_controls::effect_time_now(&item, app.session.playhead(), app.session.sequence_rate());
                let Some(to_clip) = clip_to_doc(app, &with_new_mask(&item, effect), time).map(|to_doc| to_doc.inverse()) else {
                    app.ui.status = tl!("The mask could not be placed on the clip").into();
                    continue;
                };
                let mut path = mask_path_of(&drawn);
                for vertex in &mut path.vertices {
                    let clip_point = |p: Vec2| {
                        let p = to_clip * point(p);
                        Vec2::new(p.x, p.y)
                    };
                    let anchor = clip_point(vertex.p);
                    vertex.t_in = clip_point(vertex.p + vertex.t_in) - anchor;
                    vertex.t_out = clip_point(vertex.p + vertex.t_out) - anchor;
                    vertex.p = anchor;
                }
                let params = json!({"clip": clip.0, "effect": effect, "shape": "bezier", "path": filmcraft_engine::masks::path_to_json(&path)});
                match app.session.execute("masks.add", params) {
                    Ok(_) => app.ui.status.clear(),
                    Err(error) => app.ui.status = error.to_string(),
                }
            }
            _ => {}
        }
    }
}

/// Whether an effect instance takes masks (video effects and Opacity; not Motion or graphic layers).
pub fn maskable(e: &EffectInstance) -> bool {
    let Some(d) = e.def() else { return false };
    d.kind == filmcraft_project::EffectKind::Video && (!d.intrinsic || e.effect == "opacity") && !filmcraft_project::graphic::is_layer(e)
}

/// Adds the mask creation, group and parameter rows of an effect.
pub(crate) fn mask_rows(
    app: &mut FilmcraftApp,
    b: &mut crate::panels::effect_controls::rows::RowsBuild,
    clip: ClipId,
    it: &TrackItem,
    idx: usize,
    e: &EffectInstance,
    mt: Tick,
) {
    use crate::panels::effect_controls::{
        ParamAt,
        keys::LaneKeys,
        rows::{self, RowContent},
    };
    use craft::behavior::IconId;
    use craft::timeline::ui::{PropertyRowInfo, RowKind};
    use craft::ui::primitives::IconSpec;

    let tools = RowContent::MaskTools { effect: idx };
    b.infos.push(PropertyRowInfo::new(rows::row_key(clip, &tools), RowKind::Plain, "").depth(1));
    b.content.push(tools);
    b.lanes.push(LaneKeys::default());
    for (k, mask) in e.masks.iter().enumerate() {
        let open = !app.ui.collapsed_fx.contains(&format!("mask:{}:{idx}:{k}", clip.0));
        let selected = app.session.state.selected_mask == Some(filmcraft_engine::masks::MaskSel { clip, effect: idx, mask: k });
        let path = mask.path_at(mt);
        let glyph = if path.vertices.iter().all(|v| v.is_corner()) {
            "rectangle"
        } else if path.len() == 4 {
            "circle"
        } else {
            "pen_tool"
        };
        let content = RowContent::MaskGroup { effect: idx, mask: k };
        b.infos.push(
            PropertyRowInfo::new(rows::row_key(clip, &content), RowKind::group(open, None, Some(IconSpec::svg(IconId::new(glyph))), false), mask.name.clone())
                .depth(1)
                .selected(selected)
                .automation_key(format!("effectControls.{}.mask{k}", e.effect)),
        );
        b.content.push(content);
        b.lanes.push(LaneKeys::default());
        if !open {
            continue;
        }
        for pd in filmcraft_project::mask::mask_param_defs() {
            rows::param_row(app, b, ParamAt { clip, it, idx, e, mask: Some(k), pd }, mt);
        }
        let content = RowContent::MaskInverted { effect: idx, mask: k };
        b.infos.push(PropertyRowInfo::new(rows::row_key(clip, &content), RowKind::Plain, tl!("Inverted")).depth(1));
        b.content.push(content);
        b.lanes.push(LaneKeys::default());
    }
}

/// Shows a mask-specific row cell in the Effect Controls collection.
pub(crate) fn mask_cell(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, content: &crate::panels::effect_controls::rows::RowContent) {
    use crate::panels::effect_controls::rows::RowContent;
    use craft::behavior::IconId;
    use craft::ui::buttons::{IconButton, ToggleButton};
    use craft::ui::choice::Checkbox;
    use craft::ui::contract::{Bind, Entry, LabelKind, Props as _, Show as _, ShowContainer as _, SideLabel};
    use craft::ui::form::Field;
    use craft::ui::layout_components::Row;
    use craft::ui::pickers::Select;
    use craft::ui::primitives::IconSpec;

    let idx = match content {
        RowContent::MaskTools { effect } | RowContent::MaskGroup { effect, .. } | RowContent::MaskInverted { effect, .. } => *effect,
        _ => return,
    };
    let Some(effect) = app.session.active_sequence().and_then(|s| s.find_item(clip)).and_then(|(_, it)| it.effects.get(idx)).cloned() else { return };
    let base = format!("effectControls.{}", effect.effect);
    match content {
        RowContent::MaskTools { .. } => {
            Row::new().show(ui, |ui, _| {
                for (glyph, shape, label) in [("circle", "ellipse", tl!("Create ellipse mask")), ("rectangle", "rectangle", tl!("Create rectangle mask"))] {
                    if IconButton::new(IconId::new(glyph))
                        .label(label.to_string())
                        .tooltip(label)
                        .automation_key(format!("{base}.mask.{shape}"))
                        .show(ui)
                        .clicks
                        > 0
                        && let Err(err) = app.session.execute("masks.add", json!({"clip": clip.0, "effect": idx, "shape": shape}))
                    {
                        app.ui.status = err.to_string();
                    }
                }
                let on = app.mask_pen.as_ref().is_some_and(|pen| pen.clip == clip && pen.effect == idx);
                let button = ToggleButton::new(tl!("Free draw mask"), Bind::given(on))
                    .icon(IconSpec::svg(IconId::new("pen_tool")))
                    .icon_only()
                    .automation_key(format!("{base}.mask.pen"))
                    .show(ui);
                if button.value().is_some() {
                    if on {
                        end_pen(app);
                    } else {
                        start_pen(app, clip, idx);
                    }
                }
            });
        }
        RowContent::MaskGroup { mask, .. } => {
            let Some(m) = effect.masks.get(*mask) else { return };
            let current = filmcraft_project::MaskMode::ALL.iter().position(|mode| *mode == m.mode).unwrap_or_default() as u32;
            let entries: Vec<_> =
                filmcraft_project::MaskMode::ALL.iter().enumerate().map(|(i, mode)| Entry::new(i as u32, crate::i18n::t(mode.label()).to_owned())).collect();
            let select = Select::new(tl!("Mask mode"), Bind::given(current), &entries)
                .look(craft::ui::pickers::SelectLook::Fitted)
                .sizing(craft::ui::contract::Sizing::Content)
                // A small box, as production's, that stands inside the property row.
                .size(craft::theme::ControlSize::Sm)
                .automation_key(format!("{base}.mask{mask}.mode"));
            for event in select.show(ui).events {
                if let Some(mode) = event.value().and_then(|i| filmcraft_project::MaskMode::ALL.get(*i as usize))
                    && let Err(err) = app.session.execute("masks.set", json!({"clip": clip.0, "effect": idx, "mask": mask, "mode": mode.label()}))
                {
                    app.ui.status = err.to_string();
                }
            }
        }
        RowContent::MaskInverted { mask, .. } => {
            let Some(m) = effect.masks.get(*mask) else { return };
            let shown = Field::new(tl!("Inverted"))
                .side(SideLabel::new().kind(LabelKind::Hidden))
                .sizing(craft::ui::contract::Sizing::Content)
                .show(ui, |ui, _| Checkbox::new(Bind::given(m.inverted)).automation_key(format!("{base}.mask{mask}.inverted")).show(ui));
            if let Some(shown) = shown.inner {
                for event in shown.events {
                    if let Some(value) = event.value()
                        && let Err(err) = app.session.execute("masks.set", json!({"clip": clip.0, "effect": idx, "mask": mask, "inverted": value}))
                    {
                        app.ui.status = err.to_string();
                    }
                }
            }
        }
        _ => {}
    }
}

/// The Mask Path row's value area: mask tracking (backward continuously / one frame, forward one
/// frame / continuously; clicking while a track runs stops it) and the tracking-method menu.
pub fn path_value(app: &mut FilmcraftApp, ui: &mut egui::Ui, clip: ClipId, effect: usize, mask: Option<usize>) {
    use craft::behavior::IconId;
    use craft::theme::ControlSize;
    use craft::ui::buttons::{IconButton, ToggleButton};
    use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Trigger};
    use craft::ui::display::{Shade, Text};
    use craft::ui::menu::{Menu, MenuItem};
    use craft::ui::primitives::IconSpec;

    let Some(k) = mask else { return };
    let Some(it) = app.session.active_sequence().and_then(|q| q.find_item(clip)).map(|(_, i)| i.clone()) else { return };
    let Some(e) = it.effects.get(effect) else { return };
    let Some(m) = e.masks.get(k) else { return };
    let base = format!("effectControls.{}.mask{k}", e.effect);
    let target = filmcraft_engine::masks::MaskSel { clip, effect, mask: k };
    let running = app.session.mask_jobs.iter().find(|j| j.target == target).map(|j| j.job);
    // The buttons take the small size of the row's own buttons (its stopwatch, navigator and reset), as production's
    // compact track buttons, so the row keeps room for its name.
    for (icon, dir, frames, id, tip) in [
        ("track_mask_backward", "backward", None, "back", tl!("Track selected mask backward")),
        ("track_mask_backward_frame", "backward", Some(1), "backFrame", tl!("Track selected mask backward 1 frame")),
        ("track_mask_forward_frame", "forward", Some(1), "fwdFrame", tl!("Track selected mask forward 1 frame")),
        ("track_mask_forward", "forward", None, "fwd", tl!("Track selected mask forward")),
    ] {
        let key = format!("{base}.track.{id}");
        let clicked = if running.is_some() {
            ToggleButton::new(tl!("Stop tracking"), Bind::given(true))
                .icon(IconSpec::svg(IconId::new(icon)))
                .icon_only()
                .size(ControlSize::Sm)
                .automation_key(key)
                .show(ui)
                .value()
                .is_some()
        } else {
            IconButton::new(IconId::new(icon)).label(tip.to_string()).tooltip(tip).size(ControlSize::Sm).automation_key(key).show(ui).clicks > 0
        };
        if clicked {
            let result = if let Some(job) = running {
                app.session.execute("jobs.cancel", json!({"job": job}))
            } else {
                let mut p = json!({"clip": clip.0, "effect": effect, "mask": k, "direction": dir});
                if let Some(n) = frames {
                    p["frames"] = json!(n);
                }
                match app.session.execute("masks.select", json!({"clip": clip.0, "effect": effect, "mask": k})) {
                    Ok(_) => app.session.execute("masks.track", p),
                    Err(e) => Err(e),
                }
            };
            if let Err(e) = result {
                app.ui.status = e.to_string();
            }
        }
    }
    let method = IconButton::new(IconId::new("wrench"))
        .label(tl!("Tracking method"))
        .tooltip(tlf!("Tracking method: {method}", method = crate::i18n::t(m.track_method.label())))
        .size(ControlSize::Sm)
        .automation_key(format!("{base}.trackMethod"))
        .show(ui);
    let mut picked = None;
    Menu::new(tl!("Tracking method")).values().opened_by(&method.response, Trigger::Click).show(ui, |ui, _| {
        for tm in filmcraft_project::TrackMethod::ALL {
            let label = craft::keymap::mnemonic::literal(crate::i18n::t(tm.label()));
            if MenuItem::new(label).entry_checked(tm == m.track_method).show(ui).ran {
                picked = Some(tm);
            }
        }
    });
    if let Some(tm) = picked
        && let Err(e) = app.session.execute("masks.set", json!({"clip": clip.0, "effect": effect, "mask": k, "trackMethod": tm.label()}))
    {
        app.ui.status = e.to_string();
    }
    if let Some(job) = running
        && let Some(j) = app.session.jobs.iter().find(|j| j.id == job)
    {
        let d = j.progress.done.load(std::sync::atomic::Ordering::Relaxed);
        let n = j.progress.total.load(std::sync::atomic::Ordering::Relaxed);
        Text::new(format!("{d}/{n}")).shade(Shade::Muted).show(ui);
        // the job's counters change off the UI thread; nothing else wakes the frame to show them
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::{contour, with_new_mask};
    use craft::behavior::kurbo::{ParamCurve, ParamCurveNearest, Point, Shape};
    use filmcraft_geom::Vec2;
    use filmcraft_project::{ItemKind, Label, Mask, MaskPath, Project, SequenceSettings, TrackKind, find_effect};
    use filmcraft_time::{FrameRate, Tick, TimeRange};

    /// The renderer adds the expansion to the distance from the outline: the contour drawn for it is that far from it
    /// everywhere, at the corners too, either way round.
    #[test]
    fn a_mask_contour_is_everywhere_at_its_distance() {
        let mut outline = [(0.0, 0.0), (100.0, 0.0), (140.0, 60.0), (0.0, 60.0)].map(Point::from);
        for by in [20.0, -20.0] {
            outline.reverse();
            let sides: Vec<_> = (0..4).map(|i| craft::behavior::kurbo::Line::new(outline[i], outline[(i + 1) % 4])).collect();
            let drawn = contour(&outline, by);
            for at in drawn.segments().flat_map(|side| [side.eval(0.0), side.eval(0.5)]) {
                let distance = sides.iter().map(|side| side.nearest(at, 1e-9).distance_sq.sqrt()).fold(f64::INFINITY, f64::min);
                assert!((distance - by.abs()).abs() < 0.1, "{by}: {at:?} is {distance} away");
            }
            assert_eq!(drawn.area().abs() > 6_000.0, by > 0.0);
        }
    }

    #[test]
    fn the_pen_draws_a_first_mask_on_auto_reframe_where_it_shows() {
        // A 64 x 36 clip in a 36 x 64 sequence with Auto Reframe on the sequence's aspect: the
        // render covers the frame with it until Auto Reframe gets a mask. A vertex the pen puts on
        // Auto Reframe's first mask must show where it was drawn once the mask is there.
        let r = FrameRate::FPS_24;
        let mut p = Project::new("pen");
        let clip = p.add_item("c", Label::Iris, ItemKind::Graphic { width: 64, height: 36, rate: r }, None);
        let seq = p.new_sequence("s", SequenceSettings { width: 36, height: 64, frame_rate: r, ..Default::default() }, 1, 0, None);
        let Some(mut item) = p.make_track_item(clip, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r) else {
            panic!("no track item")
        };
        let reframe = item.effects.len();
        item.effects.push(find_effect("auto_reframe").expect("auto_reframe").instance());
        let s = p.sequence(seq).expect("sequence");
        let to_doc = |it| filmcraft_render::layer_matrix(&p, s, it, (64, 36), None, Tick::ZERO);
        let drawn = Vec2::new(26.0, 24.0);
        let pen = with_new_mask(&item, reframe);
        let Some(to_clip) = to_doc(&pen).inverse() else { panic!("no inverse") };
        let vertex = to_clip.apply(drawn);
        let mut masked = item.clone();
        masked.effects[reframe].masks.push(Mask::new("Mask (1)", MaskPath::rect(vertex.x, vertex.y, 1.0, 1.0)));
        let shown = to_doc(&masked).apply(vertex);
        assert!((shown.x - drawn.x).abs() < 1e-6 && (shown.y - drawn.y).abs() < 1e-6, "drawn at {drawn:?}, shown at {shown:?}");
    }
}
