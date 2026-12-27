//! On-screen transform handles on the Program canvas (#639). Selecting Motion in Effect Controls
//! (its header or one of its properties), or double-clicking a clip's picture in the Program
//! monitor, shows a transform box around the clip's picture with eight handles and the anchor
//! point. The Transform effect gets the same box for its own properties while it is the selected
//! effect.
//!
//! Dragging inside the box changes Position. A handle changes Scale about the anchor point; with
//! Uniform Scale off a side handle changes only the width and a top or bottom handle only the
//! height. Dragging outside the box changes Rotation. The anchor point moves without moving the
//! picture: Position changes by the same amount. The values go through `effects.setParam` at the
//! playhead while the drag goes on, as dragging them in Effect Controls does, so a property with
//! its stopwatch on gets a keyframe there, and one drag is one undo step.
//!
//! Corner Pin gets a distort box over its four corners while it is the selected effect (#776):
//! dragging a corner moves that corner, and dragging inside moves all four, through
//! `effects.setParam` in the same way.
//!
//! Automation keys: the boxes' parts under `program.transform` and `program.cornerPin`.

use craft::behavior::geometry::{BoxAllow, BoxHandles, BoxPart, BoxRules, BoxState, ScaleOrigin, TransformMode};
use craft::behavior::kurbo::{Point, Rect as DocRect};
use craft::behavior::{Anchor9, EditEvent};
use craft::draw::ui::transform::{ApplyBy, HandlePlacement, RotateZone, TransformBox};
use craft::ui::contract::{Bind, Props as _, Show as _};
use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::{ClipId, EffectDef, EffectInstance, TrackItem};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::graphics::unscale;
use crate::state::Tool;

/// The `merge` key of a drag's changes: one undo step, whichever parameters the drag changes.
const MERGE: &str = "programTransform";
/// The same for a Corner Pin corner.
const PIN_MERGE: &str = "programCornerPin";
/// Corner Pin's corners, in the order of the box's (TL, TR, BR, BL).
const PIN_CORNERS: [&str; 4] = ["upper_left", "upper_right", "lower_right", "lower_left"];

/// The selected effect's box and the values it is drawn from, in document units (sequence pixels).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Placement {
    /// Where the effect's Position is measured → document: the sequence frame for Motion, the clip
    /// (through Motion) for Transform.
    outer: Affine,
    /// Clip pixels → document.
    to_doc: Affine,
    /// The clip's own size in pixels.
    size: (u32, u32),
    /// The picture's box: TL, TR, BR, BL.
    quad: [Vec2; 4],
    anchor_at: Vec2,
    position: Vec2,
    anchor: Vec2,
    /// Scale (Motion) or Scale Height (Transform), and Scale Width, in percent.
    height: f64,
    width: f64,
    rotation: f64,
    uniform: bool,
}

impl Placement {
    /// The box as the canvas control holds it: the picture's corners, the anchor point as its
    /// reference point.
    fn state(&self) -> BoxState {
        BoxState::new(self.quad.map(doc_point), doc_point(self.anchor_at))
    }
}

/// A clip and the index of one of its effects.
pub(crate) type Target = (ClipId, usize);

/// Scale's parameter: Motion's `scale` is the height when Uniform Scale is off.
fn height_param(effect: &str) -> &'static str {
    if effect == "transform" { "scale_height" } else { "scale" }
}

fn doc_point(v: Vec2) -> Point {
    Point::new(v.x, v.y)
}

/// The rect of a clip `size` pixels large, before Motion places it.
/// The sequence frame the monitor's canvas shows, in document units: past it the monitor draws nothing, so the boxes'
/// handles stay inside it, as production's did. Outside a canvas, the whole plane.
fn shown_frame(ui: &egui::Ui) -> DocRect {
    let size = craft::ui::canvas::canvas_space(&craft::ui::runtime::env::Env::of(ui).view()).and_then(|space| space.document());
    size.map_or(DocRect::new(f64::MIN, f64::MIN, f64::MAX, f64::MAX), |size| DocRect::from_origin_size((0.0, 0.0), size))
}

fn clip_rect(size: (u32, u32)) -> DocRect {
    DocRect::new(0.0, 0.0, f64::from(size.0), f64::from(size.1))
}

/// A document offset in the units `m` maps to the document.
fn offset_through(m: &Affine, d: craft::behavior::kurbo::Vec2) -> Vec2 {
    unscale(m, egui::vec2(d.x as f32, d.y as f32))
}

/// Sequence pixels → the Program canvas's document, which is in square units: a sequence with non-square pixels is
/// its pixel aspect times as wide there. The identity for square pixels.
fn canvas_square(app: &FilmcraftApp) -> Affine {
    let par = crate::panels::monitor_view::pixel_aspect(app, crate::panels::monitor::Which::Program);
    Affine::scale(if par.is_finite() && par > 0.0 { par } else { 1.0 }, 1.0)
}

/// The box of effect `e` (Motion or Transform) of clip `it` at media time `mt`, in Program canvas document units.
fn placement(app: &FilmcraftApp, it: &TrackItem, e: &EffectInstance, mt: Tick, frame: (u32, u32)) -> Option<Placement> {
    let seq = app.session.active_sequence()?;
    let project = &app.session.project;
    let size = filmcraft_render::source_size(project, it.item).unwrap_or(frame);
    let square = canvas_square(app);
    let motion = filmcraft_render::motion_matrix(seq, it, size, filmcraft_render::source_par(project, it.item), mt);
    // "auto" points (NaN) are where the render puts them
    let point = |id: &str, auto: Vec2| {
        let v = e.param(id).map_or(auto, |p| p.vec2_at(mt));
        Vec2::new(if v.x.is_nan() { auto.x } else { v.x }, if v.y.is_nan() { auto.y } else { v.y })
    };
    let centre = Vec2::new(f64::from(size.0) / 2.0, f64::from(size.1) / 2.0);
    let uniform = e.param("uniform_scale").and_then(|p| p.value.as_bool()).unwrap_or(true);
    let (height, width, rotation) = (e.f64_at(height_param(&e.effect), mt), e.f64_at("scale_width", mt), e.f64_at("rotation", mt));
    let (outer, to_doc, position, anchor) = if e.effect == "transform" {
        let (anchor, position) = (point("anchor", centre), point("position", centre));
        let (sh, sw) = (height / 100.0, if uniform { height } else { width } / 100.0);
        // as the render places it (`filmcraft_render::gpufx`, "transform")
        let axis = e.f64_at("skew_axis", mt);
        let shear = Affine { c: e.f64_at("skew", mt).to_radians().tan(), ..Affine::IDENTITY };
        let skew = Affine::rotate_deg(axis).then_apply(&shear).then_apply(&Affine::rotate_deg(-axis));
        let own = Affine::translate(position.x, position.y)
            .then_apply(&Affine::rotate_deg(rotation))
            .then_apply(&skew)
            .then_apply(&Affine::scale(sw, sh))
            .then_apply(&Affine::translate(-anchor.x, -anchor.y));
        let outer = square.then_apply(&motion);
        (outer, outer.then_apply(&own), position, anchor)
    } else {
        let frame_centre = Vec2::new(f64::from(seq.settings.width) / 2.0, f64::from(seq.settings.height) / 2.0);
        (square, square.then_apply(&motion), point("position", frame_centre), point("anchor", centre))
    };
    let (w, h) = (f64::from(size.0), f64::from(size.1));
    let quad = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| to_doc.apply(Vec2::new(x, y)));
    let anchor_at = to_doc.apply(anchor);
    quad.iter().chain([&anchor_at]).all(|p| p.x.is_finite() && p.y.is_finite()).then_some(Placement {
        outer,
        to_doc,
        size,
        quad,
        anchor_at,
        position,
        anchor,
        height,
        width,
        rotation,
        uniform,
    })
}

/// The selected effect (its clip and index), its clip and its definition, while it is an enabled
/// effect of a selected clip under the playhead.
fn selected_effect(app: &FilmcraftApp) -> Option<(Target, &TrackItem, &EffectInstance, &'static EffectDef)> {
    let sel = app.session.state.selected_effect.as_ref()?;
    if !app.session.state.selection.contains(&sel.clip) {
        return None;
    }
    let seq = app.session.active_sequence()?;
    let (_, it) = seq.find_item(sel.clip)?;
    if !it.range().contains(app.session.playhead()) {
        return None;
    }
    let index = sel.index(&it.effects)?;
    let e = it.effects.get(index).filter(|e| e.enabled)?;
    Some(((sel.clip, index), it, e, e.def()?))
}

/// The selected effect (its clip and index) and its box in document units, while it is Motion or
/// Transform of a selected clip under the playhead.
pub(crate) fn selected_placement(app: &FilmcraftApp, frame: (u32, u32)) -> Option<(Target, &'static EffectDef, Placement)> {
    let (sel, it, e, def) = selected_effect(app).filter(|s| s.3.id == "motion" || s.3.id == "transform")?;
    let pl = placement(app, it, e, it.effect_time_at(app.session.playhead()), frame)?;
    Some((sel, def, pl))
}

/// The selected effect's box (or Corner Pin's corners) on the Program canvas, while the Selection
/// tool is on and neither the mask pen nor the eyedropper holds the canvas.
pub(crate) fn canvas_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, frame: (u32, u32)) {
    if app.ui.tool != Tool::Selection || app.mask_pen.is_some() || crate::panels::eyedropper::tool(app).is_some() {
        return;
    }
    let room = ui.max_rect();
    if let Some((sel, def, pl)) = selected_placement(app, frame) {
        motion_box(app, ui, room, sel, def, pl);
    }
    if let Some((sel, pins)) = selected_pins(app, frame) {
        pin_box(app, ui, room, sel, pins);
    }
}

/// The Motion or Transform box of `sel`: its drags set the effect's parameters, a click outside
/// lets go of it and a double click inside selects the Motion of the clip under the pointer.
fn motion_box(app: &mut FilmcraftApp, ui: &mut egui::Ui, room: egui::Rect, sel: Target, def: &'static EffectDef, pl: Placement) {
    let state = pl.state();
    // no skew or distort gesture: Transform's skew is drawn, not dragged
    let rules = BoxRules::default().with_scale_origin(ScaleOrigin::Reference).with_aspect_linked(pl.uniform).with_allow(BoxAllow::new(true, false, false));
    let label = if def.id == "transform" { tl!("Transform") } else { tl!("Motion") };
    let out = TransformBox::new(label, Bind::given(state), clip_rect(pl.size), 0.0)
        .automation_key("program.transform")
        .rules(rules)
        .reference_point(true)
        .handle_placement(HandlePlacement::InView)
        .handle_bounds(shown_frame(ui))
        .press_data(pl)
        .show_at(ui, room);
    // every pass of a drag maps the box's travel from the press onto the values at the press
    let start = out.press_state.unwrap_or(state);
    let from = out.press_data::<Placement>().unwrap_or(pl);
    let part = out.held.or(out.picked).unwrap_or(BoxPart::Inside);
    let target = json!({"clip": sel.0.0, "effect": sel.1});
    for event in out.edit.events {
        if matches!(event, EditEvent::Commit { .. } | EditEvent::Cancel { .. }) {
            crate::value_edit::track(app, &event);
            continue;
        }
        let now = event.value().copied().unwrap_or(start);
        let changes = changes_for(&from, def.id, part, &start, &now, out.turn);
        run_changes(app, event.map(|_| ()), &target, changes, MERGE);
    }
    match out.apply {
        Some(ApplyBy::ClickOutside { at, .. }) => {
            execute(app, "effects.select", json!({"none": true}));
            // A frame can hold the click's release and the second press of a double click. The box has that press too,
            // so the picture under it is selected here. A press at another place is no double click.
            let near = ui.ctx().options(|options| options.input_options.max_click_dist);
            let pressed_again = ui.input(|input| {
                let mut buttons = input.events.iter().filter_map(|event| match event {
                    egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed, pos, .. } => Some((*pressed, *pos)),
                    _ => None,
                });
                matches!((buttons.next_back(), buttons.next_back()), (Some((true, second)), Some((false, first))) if second.distance(first) <= near)
            });
            if pressed_again
                && app.ui.gfx_edit.is_none()
                && let Some(to_pixels) = canvas_square(app).inverse()
            {
                select_clip_at(app, to_pixels.apply(Vec2::new(at.x, at.y)));
            }
            // The box drew this pass before it let go: the pass runs again without it, so a press in the next frame (the
            // second click of a double click) reaches the picture under it, not the box's last shapes.
            ui.ctx().request_discard("the transform box let go");
        }
        Some(ApplyBy::DoubleClick) => {
            if app.ui.gfx_edit.is_none()
                && let Some((_, at)) = out.clicked
                && let Some(to_pixels) = canvas_square(app).inverse()
            {
                // the click is in document units; the clips are found in sequence pixels
                select_clip_at(app, to_pixels.apply(Vec2::new(at.x, at.y)));
            }
        }
        _ => {}
    }
}

/// The parameter values the box `now`, dragged by `part` from `start` (the box at the press, with
/// `pl` its values), stands for. `turn` is the rotation summed since the drag began.
fn changes_for(pl: &Placement, effect: &str, part: BoxPart, start: &BoxState, now: &BoxState, turn: Option<f64>) -> Vec<(&'static str, Value)> {
    // the ranges Effect Controls' fields take
    let point = |v: Vec2| (v.x.is_finite() && v.y.is_finite()).then(|| json!([v.x.clamp(-100_000.0, 100_000.0), v.y.clamp(-100_000.0, 100_000.0)]));
    let number = |v: f64, max: f64| v.is_finite().then(|| json!(v.clamp(-max, max)));
    let scale = |v: f64| v.is_finite().then(|| json!(v.clamp(0.0, 10_000.0)));
    let moved = now.pivot - start.pivot;
    let out = match part {
        BoxPart::Inside => vec![("position", point(pl.position + offset_through(&pl.outer, moved)))],
        BoxPart::Pivot => {
            vec![("anchor", point(pl.anchor + offset_through(&pl.to_doc, moved))), ("position", point(pl.position + offset_through(&pl.outer, moved)))]
        }
        BoxPart::Corner(_) | BoxPart::Edge(_) => {
            // the sides' lengths against the press: the box scales about the anchor point
            let ratio = |a: usize, b: usize| {
                let was = (start.quad[b] - start.quad[a]).hypot();
                if was > 1e-9 { (now.quad[b] - now.quad[a]).hypot() / was } else { 1.0 }
            };
            let (fx, fy) = (ratio(0, 1), ratio(0, 3));
            let (height, width) = (height_param(effect), "scale_width");
            match part {
                BoxPart::Edge(1 | 3) if pl.uniform => vec![(height, scale(pl.height * fx))],
                _ if pl.uniform => vec![(height, scale(pl.height * fy))],
                BoxPart::Edge(0 | 2) => vec![(height, scale(pl.height * fy))],
                BoxPart::Edge(_) => vec![(width, scale(pl.width * fx))],
                _ => vec![(height, scale(pl.height * fy)), (width, scale(pl.width * fx))],
            }
        }
        _ => vec![("rotation", number(pl.rotation + turn.unwrap_or(0.0), 36_000.0))],
    };
    out.into_iter().filter_map(|(param, v)| Some((param, v?))).collect()
}

/// Runs `changes` (parameter and value) on `target` as the edit `event`: the event goes with the
/// first change and the others join its gesture as updates, so a drag is one undo step under
/// `merge`. A `Set` (an arrow key) is no gesture, so each of its changes is a step of its own.
fn run_changes(app: &mut FilmcraftApp, event: EditEvent<()>, target: &Value, changes: Vec<(&'static str, Value)>, merge: &str) {
    let id = event.id();
    let mut first = Some(event.clone());
    for (param, value) in changes {
        let mut params = target.clone();
        params["param"] = json!(param);
        params["value"] = value;
        let step = match (first.take(), id) {
            (Some(step), _) => step,
            (None, Some(id)) => EditEvent::update(id, ()),
            (None, None) => event.clone(),
        };
        if let Err(err) = crate::value_edit::run(app, &step, "effects.setParam", params, merge) {
            app.ui.status = err;
            return;
        }
    }
}

/// Runs a command that is not a value edit, with an error on the status line.
fn execute(app: &mut FilmcraftApp, command: &str, params: Value) {
    if let Err(err) = app.session.execute(command, params) {
        app.ui.status = err.to_string();
    }
}

/// Selects the topmost clip whose picture is under the document point `doc` and its Motion, as a
/// double click on the Program picture does; false when there is none.
pub(crate) fn select_clip_at(app: &mut FilmcraftApp, doc: Vec2) -> bool {
    let Some(clip) = clip_under(app, doc) else { return false };
    if !app.session.state.selection.contains(&clip)
        && let Err(err) = app.session.execute("timeline.select", json!({"clips": [clip.0]}))
    {
        app.ui.status = err.to_string();
        return false;
    }
    execute(app, "effects.select", json!({"clip": clip.0, "effect": "motion"}));
    true
}

/// Corner Pin's four corners and the values they are drawn from.
#[derive(Clone, Copy, Debug)]
struct Pins {
    /// Clip pixels (where Corner Pin's points are measured) → document.
    to_doc: Affine,
    /// The clip's own size in pixels.
    size: (u32, u32),
    /// The corners in clip pixels, in the order of [`PIN_CORNERS`].
    points: [Vec2; 4],
    /// Where they are in the document.
    at: [Vec2; 4],
}

/// The selected Corner Pin's corners, in Program canvas document units.
fn selected_pins(app: &FilmcraftApp, frame: (u32, u32)) -> Option<(Target, Pins)> {
    let (sel, it, e, _) = selected_effect(app).filter(|s| s.3.id == "corner_pin")?;
    let seq = app.session.active_sequence()?;
    let project = &app.session.project;
    let mt = it.effect_time_at(app.session.playhead());
    let size = filmcraft_render::source_size(project, it.item).unwrap_or(frame);
    // Corner Pin warps the clip's own pixels before Motion places them (`filmcraft_render::vfx::corner_pin`)
    let to_doc = canvas_square(app).then_apply(&filmcraft_render::layer_matrix(project, seq, it, size, filmcraft_render::source_par(project, it.item), mt));
    let (w, h) = (f64::from(size.0), f64::from(size.1));
    let points = PIN_CORNERS.map(|id| {
        let v = e.param(id).map_or(Vec2::new(f64::NAN, f64::NAN), |p| p.vec2_at(mt));
        // "auto" points (NaN) are the clip's corners, where the render puts them
        let (fx, fy) = filmcraft_project::effect::auto_point("corner_pin", id).unwrap_or((0.5, 0.5));
        Vec2::new(if v.x.is_nan() { w * fx } else { v.x }, if v.y.is_nan() { h * fy } else { v.y })
    });
    let at = points.map(|p| to_doc.apply(p));
    at.iter().all(|p| p.x.is_finite() && p.y.is_finite()).then_some((sel, Pins { to_doc, size, points, at }))
}

/// Corner Pin's distort box: a corner moves its pin, the inside moves all four. Outside the box the
/// canvas's tool keeps the pointer.
fn pin_box(app: &mut FilmcraftApp, ui: &mut egui::Ui, room: egui::Rect, sel: Target, pins: Pins) {
    let quad = pins.at.map(doc_point);
    // The reference point is the box's own centre, as the box carries it while a corner distorts the box: a given state
    // other than the one the box emitted cancels its drag.
    let centre = BoxState::new(quad, quad[0]).point_at(Anchor9::Centre);
    let state = BoxState::new(quad, centre);
    let rules = BoxRules::in_mode(TransformMode::Distort).with_handles(BoxHandles::Corners);
    let out = TransformBox::new(tl!("Corner Pin"), Bind::given(state), clip_rect(pins.size), 0.0)
        .automation_key("program.cornerPin")
        .rules(rules)
        .reference_point(false)
        .rotate_zone(RotateZone::Band)
        .handle_placement(HandlePlacement::InView)
        .handle_bounds(shown_frame(ui))
        .press_data(pins)
        .show_at(ui, room);
    let start = out.press_state.unwrap_or(state);
    let from = out.press_data::<Pins>().unwrap_or(pins);
    let part = out.held.or(out.picked).unwrap_or(BoxPart::Inside);
    let target = json!({"clip": sel.0.0, "effect": sel.1});
    for event in out.edit.events {
        if matches!(event, EditEvent::Commit { .. } | EditEvent::Cancel { .. }) {
            crate::value_edit::track(app, &event);
            continue;
        }
        let now = event.value().copied().unwrap_or(start);
        let changes = pin_changes(&from, part, &start, &now);
        run_changes(app, event.map(|_| ()), &target, changes, PIN_MERGE);
    }
}

/// The corners `part` drags (one corner, or all four from inside) as clip-pixel values: the box's
/// travel from `start` taken back through the press-time Motion. The other corners are left as
/// they are, "auto" points included.
fn pin_changes(pins: &Pins, part: BoxPart, start: &BoxState, now: &BoxState) -> Vec<(&'static str, Value)> {
    let corners = match part {
        BoxPart::Corner(k) => vec![usize::from(k % 4)],
        BoxPart::Inside => vec![0, 1, 2, 3],
        _ => Vec::new(),
    };
    corners
        .into_iter()
        .filter_map(|k| {
            let v = pins.points[k] + offset_through(&pins.to_doc, now.quad[k] - start.quad[k]);
            // the range Effect Controls' fields take
            (v.x.is_finite() && v.y.is_finite()).then(|| (PIN_CORNERS[k], json!([v.x.clamp(-100_000.0, 100_000.0), v.y.clamp(-100_000.0, 100_000.0)])))
        })
        .collect()
}

/// The top-most clip at the playhead whose picture is under the document point `p`.
fn clip_under(app: &FilmcraftApp, p: Vec2) -> Option<ClipId> {
    let seq = app.session.active_sequence()?;
    let t = app.session.playhead();
    let frame = (seq.settings.width, seq.settings.height);
    let project = &app.session.project;
    seq.video_tracks.iter().rev().filter(|tr| tr.enabled).filter_map(|tr| tr.item_at(t)).filter(|it| it.enabled).find_map(|it| {
        let size = filmcraft_render::source_size(project, it.item).unwrap_or(frame);
        let m = filmcraft_render::layer_matrix(project, seq, it, size, filmcraft_render::source_par(project, it.item), it.effect_time_at(t));
        let at = m.inverse()?.apply(p);
        (at.x >= 0.0 && at.y >= 0.0 && at.x <= f64::from(size.0) && at.y <= f64::from(size.1)).then_some(it.id)
    })
}
