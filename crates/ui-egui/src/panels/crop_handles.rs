//! Drag-to-crop on the Program monitor. While the Crop effect is the selected effect of a clip
//! under the playhead, the cut is drawn as a box on the picture with eight handles: dragging a
//! side handle moves that edge, a corner handle moves two edges, and dragging inside the box slides
//! the whole cut without changing its size. The cut is Crop's Left, Top, Right and Bottom (percent
//! of the clip), set through `effects.setParam` while the drag goes on; one drag is one undo step.
//! `clip.crop` (the Crop button in the Frame Size panel) adds the effect and selects it.
//!
//! Automation ids: `program.crop.box` and `program.crop.handle.<n>` (0–3 the corners TL, TR, BR,
//! BL; 4–7 the middles of the top, right, bottom and left edges).

use egui::{Color32, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, vec2};
use filmcraft_geom::{Affine, Vec2};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::graphics::{frame_to_screen, handle_points, unscale};
use crate::panels::transform_handles::{CORNER, EDGE, GRAB, Target, inside, resize_cursor, selected_effect, sp, within};

/// The `merge` key of a drag's changes: one undo step.
const MERGE: &str = "programCrop";
/// The least width and height (percent of the clip) a crop leaves.
const MIN_PERCENT: f64 = 1.0;

/// The cut on the monitor and the values it is drawn from.
#[derive(Clone, Copy, Debug)]
pub struct Crop {
    /// Clip pixels → screen.
    to_screen: Affine,
    /// The clip's size in pixels.
    size: (f64, f64),
    /// Left, top, right, bottom: percent of the clip.
    edges: [f64; 4],
    /// The whole clip's box on screen, and the cut's box (TL, TR, BR, BL).
    clip_quad: [Pos2; 4],
    quad: [Pos2; 4],
    handles: [Pos2; 8],
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    /// Handle `n` (see [`handle_points`]).
    Handle(usize),
    /// Slide the whole cut.
    Slide,
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    sel: Target,
    grab: Grab,
    start: Pos2,
    from: Crop,
}

/// The selected effect and its cut, while it is Crop of a selected clip under the playhead.
pub(super) fn selected_crop(app: &FilmcraftApp, pic: Rect, reach: Rect, frame: (u32, u32)) -> Option<(Target, Crop)> {
    let (sel, it, e, _) = selected_effect(app).filter(|s| s.3.id == "crop")?;
    let seq = app.session.active_sequence()?;
    let project = &app.session.project;
    let mt = it.effect_time_at(app.session.playhead());
    let size = filmcraft_render::source_size(project, it.item).unwrap_or(frame);
    // Crop cuts the clip's own pixels before Motion places them
    let to_screen = frame_to_screen(pic, frame).then_apply(&filmcraft_render::motion_matrix(seq, it, size, filmcraft_render::source_par(project, it.item), mt));
    let (w, h) = (f64::from(size.0), f64::from(size.1));
    let edges = ["left", "top", "right", "bottom"].map(|id| e.f64_at(id, mt).clamp(0.0, 100.0));
    let [l, t, r, b] = edges;
    let quad_of = |pts: [(f64, f64); 4]| pts.map(|(x, y)| sp(&to_screen, Vec2::new(x, y)));
    let clip_quad = quad_of([(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)]);
    let (x0, y0, x1, y1) = (w * l / 100.0, h * t / 100.0, w * (1.0 - r / 100.0), h * (1.0 - b / 100.0));
    let quad = quad_of([(x0, y0), (x1, y0), (x1, y1), (x0, y1)]);
    quad.iter()
        .chain(&clip_quad)
        .all(|p| p.x.is_finite() && p.y.is_finite())
        .then_some((sel, Crop { to_screen, size: (w, h), edges, clip_quad, quad, handles: within(handle_points(&quad), reach) }))
}

/// What a press at `p` takes hold of.
fn grab_at(c: &Crop, p: Pos2) -> Option<Grab> {
    if let Some(n) = c.handles.iter().position(|h| (*h - p).length() <= GRAB) {
        return Some(Grab::Handle(n));
    }
    inside(&c.quad, p).then_some(Grab::Slide)
}

/// The new Left, Top, Right, Bottom after dragging by `delta` (clip pixels) from `from`.
fn dragged(from: &Crop, grab: Grab, delta: Vec2) -> [f64; 4] {
    let [l, t, r, b] = from.edges;
    let (dx, dy) = (delta.x / from.size.0.max(1.0) * 100.0, delta.y / from.size.1.max(1.0) * 100.0);
    let room = MIN_PERCENT;
    match grab {
        Grab::Slide => {
            let sx = dx.clamp(-l, r);
            let sy = dy.clamp(-t, b);
            [l + sx, t + sy, r - sx, b - sy]
        }
        Grab::Handle(n) => {
            let (moves_l, moves_r) = (matches!(n, 0 | 3 | 7), matches!(n, 1 | 2 | 5));
            let (moves_t, moves_b) = (matches!(n, 0 | 1 | 4), matches!(n, 2 | 3 | 6));
            let nl = if moves_l { (l + dx).clamp(0.0, 100.0 - r - room) } else { l };
            let nr = if moves_r { (r - dx).clamp(0.0, 100.0 - nl - room) } else { r };
            let nt = if moves_t { (t + dy).clamp(0.0, 100.0 - b - room) } else { t };
            let nb = if moves_b { (b - dy).clamp(0.0, 100.0 - nt - room) } else { b };
            [nl, nt, nr, nb]
        }
    }
}

fn handle_name(n: usize) -> &'static str {
    match n {
        0 => tl!("Crop top left corner"),
        1 => tl!("Crop top right corner"),
        2 => tl!("Crop bottom right corner"),
        3 => tl!("Crop bottom left corner"),
        4 => tl!("Crop top edge"),
        5 => tl!("Crop right edge"),
        6 => tl!("Crop bottom edge"),
        _ => tl!("Crop left edge"),
    }
}

/// Draw the cut and its handles and turn drags into `effects.setParam` actions.
pub(super) fn overlay(app: &mut FilmcraftApp, ui: &mut egui::Ui, sel: Target, c: &Crop, actions: &mut Vec<(String, Value)>) {
    let t = app.tokens;
    let painter = ui.painter().clone();
    // the whole clip, faint, so the part that is cut away can be found and dragged back
    painter.add(egui::Shape::closed_line(c.clip_quad.to_vec(), Stroke::new(1.0, t.text_dim)));
    painter.add(egui::Shape::closed_line(c.quad.to_vec(), Stroke::new(1.5, t.accent)));
    let id = egui::Id::unique("program-crop");
    let drag_id = id.with("drag");
    let left = egui::PointerButton::Primary;
    let bounds = Rect::from_points(&c.quad);
    app.auto.add("program.crop.box", bounds, tl!("Crop"));
    let body = ui.interact(bounds, id.with("box"), Sense::drag());
    let mut resps = vec![(Grab::Slide, body)];
    let grab = vec2(GRAB, GRAB) * 2.0;
    for (n, p) in c.handles.iter().enumerate() {
        let hr = Rect::from_center_size(*p, if n < 4 { vec2(CORNER, CORNER) } else { vec2(EDGE, EDGE) } * 1.4);
        painter.rect_filled(hr, 0.0, Color32::WHITE);
        painter.rect_stroke(hr, 0.0, Stroke::new(1.0, t.accent), StrokeKind::Middle);
        app.auto.add(&format!("program.crop.handle.{n}"), Rect::from_center_size(*p, grab), handle_name(n));
        resps.push((Grab::Handle(n), ui.interact(Rect::from_center_size(*p, grab), id.with(n), Sense::drag())));
    }
    let mid = Rect::from_points(&c.quad).center();
    for (g, resp) in resps {
        let cursor = match g {
            Grab::Slide => CursorIcon::Move,
            Grab::Handle(n) => c.handles.get(n).map_or(CursorIcon::Move, |h| resize_cursor(*h - mid)),
        };
        if resp.drag_started_by(left) {
            let start = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()).unwrap_or_default();
            // a press inside the box that is not on a handle slides; handles are on top and win
            let hit = grab_at(c, start);
            if hit == Some(g) {
                ui.data_mut(|d| d.insert_temp(drag_id, Drag { sel, grab: g, start, from: *c }));
            }
        }
        let drag: Option<Drag> = ui.data(|d| d.get_temp(drag_id)).filter(|d: &Drag| d.sel == sel && d.grab == g);
        if let Some(d) = drag
            && resp.dragged_by(left)
        {
            if resp.drag_started_by(left) || resp.drag_delta() != egui::Vec2::ZERO {
                let cur = resp.interact_pointer_pos().unwrap_or(d.start);
                let now = dragged(&d.from, d.grab, unscale(&d.from.to_screen, cur - d.start));
                for ((name, v), old) in ["left", "top", "right", "bottom"].iter().zip(now).zip(d.from.edges) {
                    if v.is_finite() && (v - old).abs() > f64::EPSILON {
                        actions.push(("effects.setParam".into(), json!({"clip": sel.0.0, "effect": sel.1, "param": name, "value": v, "merge": MERGE})));
                    }
                }
            }
            ui.ctx().set_cursor_icon(cursor);
        } else if resp.hovered() && (g != Grab::Slide || resp.hover_pos().is_some_and(|p| grab_at(c, p) == Some(Grab::Slide))) {
            ui.ctx().set_cursor_icon(cursor);
        }
        if resp.drag_stopped() && drag.is_some() {
            ui.data_mut(|d| d.remove::<Drag>(drag_id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crop(edges: [f64; 4]) -> Crop {
        let z = Pos2::ZERO;
        Crop { to_screen: Affine::IDENTITY, size: (200.0, 100.0), edges, clip_quad: [z; 4], quad: [z; 4], handles: [z; 8] }
    }

    #[test]
    fn a_side_handle_moves_only_its_edge_and_keeps_room() {
        let c = crop([10.0, 0.0, 10.0, 0.0]);
        // the left edge (handle 7) 20 px in = 10 % of 200 px
        assert_eq!(dragged(&c, Grab::Handle(7), Vec2::new(20.0, 50.0)), [20.0, 0.0, 10.0, 0.0]);
        // dragged past the right edge: it stops with a little left, never inverting the cut
        let [l, _, r, _] = dragged(&c, Grab::Handle(7), Vec2::new(10_000.0, 0.0));
        assert!(l + r < 100.0 && l > 10.0);
        // the right edge (handle 5) moves with a drag to the left
        let [_, _, r, _] = dragged(&c, Grab::Handle(5), Vec2::new(-40.0, 0.0));
        assert!(r > 10.0);
    }

    #[test]
    fn a_corner_moves_two_edges_and_sliding_keeps_the_size() {
        let c = crop([10.0, 10.0, 10.0, 10.0]);
        let [l, t, r, b] = dragged(&c, Grab::Handle(0), Vec2::new(20.0, 10.0));
        assert!(l > 10.0 && t > 10.0 && r == 10.0 && b == 10.0);
        let [l, t, r, b] = dragged(&c, Grab::Slide, Vec2::new(10_000.0, -10_000.0));
        assert_eq!((l + r, t + b), (20.0, 20.0), "sliding never changes the cut's size");
        assert!(r == 0.0 && t == 0.0, "and stops at the clip's edge");
    }
}
