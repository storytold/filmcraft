//! Motion path: the route a selected clip's Motion > Position takes from its first keyframe to its
//! last, drawn over the Program monitor (#448).
//!
//! Supports both **Linear** straight segments and **Spatial Bezier** curved segments:
//! - Dragging a keyframe square moves that Position keyframe in sequence pixels (1 undo step).
//! - Clicking a keyframe square seeks the playhead to that keyframe.
//! - Right-clicking a keyframe square switches between Linear and Spatial Bezier (or resets
//!   handles).
//! - When a keyframe uses Spatial Bezier, draggable incoming/outgoing tangent handles appear so
//!   you can bend the path directly over the video (hold Option/Alt while dragging to break handle
//!   symmetry).

use crate::FilmcraftApp;
use crate::theme::Tokens;
use egui::{Align2, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};
use filmcraft_project::keyframe::eval_spatial_segment;
use filmcraft_project::{ClipId, Interpolation, Keyframe, SpatialInterpolation};
use filmcraft_time::Tick;
use serde_json::{Value, json};

/// Keyframes past this many are ignored, so a hostile project cannot make the overlay allocate.
const MAX_KEYFRAMES: usize = 512;
/// Samples per curved Spatial Bezier leg.
const CURVE_SAMPLES: usize = 24;
/// Legs longer than this many screen points are drawn as one solid line: a dotted line makes a
/// shape per few points, so a huge Position value would build millions of them.
const MAX_DOTTED_LEN: f32 = 20_000.0;
/// Amber accent for Spatial Bezier tangent stems and handles.
const HANDLE_AMBER: Color32 = Color32::from_rgb(0xf5, 0xa6, 0x23);

/// Sequence-pixel point → screen point on the monitor picture `pic`.
fn to_screen(pic: Rect, frame: (u32, u32), x: f64, y: f64) -> Option<Pos2> {
    let (w, h) = (f64::from(frame.0), f64::from(frame.1));
    if w < 1.0 || h < 1.0 || !x.is_finite() || !y.is_finite() {
        return None;
    }
    let p = pos2(pic.min.x + (x / w) as f32 * pic.width(), pic.min.y + (y / h) as f32 * pic.height());
    (p.x.is_finite() && p.y.is_finite()).then_some(p)
}

/// Screen point on `pic` → sequence-pixel point.
fn to_sequence(pic: Rect, frame: (u32, u32), p: Pos2) -> Option<(f64, f64)> {
    let (w, h) = (f64::from(frame.0), f64::from(frame.1));
    if w < 1.0 || h < 1.0 || pic.width() < 1.0 || pic.height() < 1.0 || !p.x.is_finite() || !p.y.is_finite() {
        return None;
    }
    let x = f64::from((p.x - pic.min.x) / pic.width()) * w;
    let y = f64::from((p.y - pic.min.y) / pic.height()) * h;
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

/// The shapes of one leg `a`→`b`: dotted, or a single line segment when the leg is too long (or
/// its length is not a number) to dot.
fn leg_shapes(a: Pos2, b: Pos2, colour: Color32, width: f32) -> Vec<egui::Shape> {
    let len = (b - a).length();
    if len.is_nan() || len > MAX_DOTTED_LEN {
        return vec![egui::Shape::line_segment([a, b], Stroke::new(width, colour))];
    }
    egui::Shape::dotted_line(&[a, b], colour, 5.0, width)
}

/// Unit direction of travel along the leg `a`→`b`, or `None` when the leg is too short for an arrow.
/// A reversed clip evaluates its effects backwards in media time, so it travels `b`→`a`.
fn travel_dir(a: Pos2, b: Pos2, reverse: bool) -> Option<Vec2> {
    let d = if reverse { a - b } else { b - a };
    let len = d.length();
    (len.is_finite() && len >= 24.0).then(|| d / len)
}

struct PathItem {
    clip: ClipId,
    reverse: bool,
    keyframes: Vec<(Keyframe, Tick)>,
    now: filmcraft_geom::Vec2,
}

fn collect_paths(app: &FilmcraftApp) -> Vec<PathItem> {
    let Some(seq) = app.session.active_sequence() else { return Vec::new() };
    let ph = app.session.playhead();
    let mut out = Vec::new();
    for clip in &app.session.state.selection {
        let Some((_, it)) = seq.find_item(*clip) else { continue };
        if ph < it.start || ph >= it.end() {
            continue;
        }
        let Some(motion) = it.effect("motion").filter(|m| m.enabled) else { continue };
        let Some(param) = motion.param("position").filter(|p| p.keyframes.len() >= 2) else { continue };
        let keyframes: Vec<(Keyframe, Tick)> =
            param.keyframes.iter().take(MAX_KEYFRAMES).map(|k| (k.clone(), super::effect_controls::timeline_time_of(it, k.time))).collect();
        let now = motion.vec2_at("position", it.effect_time_at(ph));
        out.push(PathItem { clip: *clip, reverse: it.reverse, keyframes, now });
    }
    out
}

fn paint_direction_arrow(painter: &egui::Painter, mid: Pos2, dir: Vec2, stroke: Stroke) {
    let side = vec2(-dir.y, dir.x) * 4.0;
    painter.line_segment([mid - dir * 6.0 + side, mid + dir * 3.0], stroke);
    painter.line_segment([mid - dir * 6.0 - side, mid + dir * 3.0], stroke);
}

fn paint_leg(painter: &egui::Painter, pic: Rect, frame: (u32, u32), a: &Keyframe, b: &Keyframe, reverse: bool, t: &Tokens) {
    let (Some(va), Some(vb)) = (a.value.as_vec2(), b.value.as_vec2()) else { return };
    let (Some(pa), Some(pb)) = (to_screen(pic, frame, va.x, va.y), to_screen(pic, frame, vb.x, vb.y)) else { return };
    let stroke = Stroke::new(1.5, t.accent);
    if a.interp == Interpolation::Hold {
        painter.extend(leg_shapes(pa, pb, t.accent.gamma_multiply(0.35), 0.8));
        return;
    }
    let curved = a.spatial == SpatialInterpolation::Bezier || b.spatial == SpatialInterpolation::Bezier;
    if !curved {
        painter.extend(leg_shapes(pa, pb, t.accent, 1.2));
        if let Some(n) = travel_dir(pa, pb, reverse) {
            paint_direction_arrow(painter, pa.lerp(pb, 0.5), n, stroke);
        }
        return;
    }
    let mut pts = Vec::with_capacity(CURVE_SAMPLES + 1);
    for i in 0..=CURVE_SAMPLES {
        let s = i as f64 / CURVE_SAMPLES as f64;
        if let Some(v) = eval_spatial_segment(a, b, s)
            && let Some(sp) = to_screen(pic, frame, v.x, v.y)
        {
            pts.push(sp);
        }
    }
    if pts.len() < 2 {
        return;
    }
    let total_len: f32 = pts.windows(2).map(|w| (w[1] - w[0]).length()).sum();
    if total_len.is_finite() && total_len <= MAX_DOTTED_LEN {
        painter.extend(egui::Shape::dotted_line(&pts, t.accent, 5.0, 1.3));
    } else {
        painter.add(egui::Shape::line(pts.clone(), Stroke::new(1.3, t.accent)));
    }
    if total_len >= 24.0 {
        let mid_i = pts.len() / 2;
        if let (Some(p0), Some(p1)) = (pts.get(mid_i.saturating_sub(1)), pts.get(mid_i + 1)) {
            let d = if reverse { *p0 - *p1 } else { *p1 - *p0 };
            let len = d.length();
            if len.is_finite() && len > 1e-3 {
                paint_direction_arrow(painter, pts[mid_i], d / len, stroke);
            }
        }
    }
}

struct HandleCtx<'a> {
    pic: Rect,
    frame: (u32, u32),
    clip: ClipId,
    key: &'a Keyframe,
    base: filmcraft_geom::Vec2,
    anchor: Pos2,
}

/// Draw and interact with a single Spatial Bezier tangent handle (`in` or `out`) of keyframe `k`.
fn interact_tangent_handle(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    hc: &HandleCtx<'_>,
    is_out: bool,
    has_other: bool,
    actions: &mut Vec<(String, Value)>,
) {
    let k = hc.key;
    let offset = if is_out { k.spatial_out } else { k.spatial_in }.unwrap_or(filmcraft_geom::Vec2::new(0.0, 0.0));
    let Some(hp) = to_screen(hc.pic, hc.frame, hc.base.x + offset.x, hc.base.y + offset.y) else { return };
    painter.line_segment([hc.anchor, hp], Stroke::new(1.15, HANDLE_AMBER.gamma_multiply(0.8)));
    let hit = Rect::from_center_size(hp, vec2(12.0, 12.0));
    let side = if is_out { "out" } else { "in" };
    let resp = ui.interact(hit, egui::Id::unique(("mp-handle", hc.clip.0, k.time.0, side)), Sense::drag()).on_hover_cursor(CursorIcon::Grab);
    let r = if resp.hovered() || resp.dragged() { 5.0 } else { 4.2 };
    painter.circle_filled(hp, r, HANDLE_AMBER);
    if resp.hovered() || resp.dragged() {
        painter.circle_stroke(hp, r + 1.0, Stroke::new(1.0, Color32::WHITE));
    }
    app.auto.add(&format!("program.motionPath.{}.keyframe.{}.{side}", hc.clip.0, k.time.0), hit, "spatial bezier handle");
    if resp.dragged_by(egui::PointerButton::Primary)
        && let Some(ptr) = resp.interact_pointer_pos()
        && let Some((sx, sy)) = to_sequence(hc.pic, hc.frame, ptr)
    {
        let dx = sx - hc.base.x;
        let dy = sy - hc.base.y;
        let field = if is_out { "spatialOut" } else { "spatialIn" };
        let mut params = json!({
            "clip": hc.clip.0,
            "effect": "motion",
            "param": "position",
            "mediaTime": k.time.0,
            field: [dx, dy],
            "merge": true,
            "begin": resp.drag_started_by(egui::PointerButton::Primary),
        });
        // Keep opposite handle smoothly collinear unless Alt is held to break the corner.
        let break_sym = ui.input(|i| i.modifiers.alt);
        if has_other && !break_sym {
            let other_field = if is_out { "spatialIn" } else { "spatialOut" };
            let other_existing = if is_out { k.spatial_in } else { k.spatial_out }.unwrap_or(filmcraft_geom::Vec2::new(0.0, 0.0));
            let other_len = (other_existing.x * other_existing.x + other_existing.y * other_existing.y).sqrt();
            let this_len = (dx * dx + dy * dy).sqrt();
            if this_len > 1e-3 {
                let scale = if other_len > 1e-3 { other_len / this_len } else { 1.0 };
                params[other_field] = json!([-dx * scale, -dy * scale]);
            }
        }
        actions.push(("effects.setKeyframe".into(), params));
    }
}

pub fn monitor_overlay(app: &mut FilmcraftApp, ui: &mut egui::Ui, pic: Rect, frame: (u32, u32)) {
    let paths = collect_paths(app);
    if paths.is_empty() {
        return;
    }
    let t = app.tokens;
    let painter = ui.painter().with_clip_rect(pic.expand(16.0));
    let stroke = Stroke::new(1.5, t.accent);
    let mut actions: Vec<(String, Value)> = Vec::new();
    let mut keys: Vec<(Rect, String)> = Vec::new();

    for path in &paths {
        let len = path.keyframes.len();
        for pair in path.keyframes.windows(2) {
            paint_leg(&painter, pic, frame, &pair[0].0, &pair[1].0, path.reverse, &t);
        }
        for (idx, (k, tl_time)) in path.keyframes.iter().enumerate() {
            let Some(v) = k.value.as_vec2() else { continue };
            let Some(sp) = to_screen(pic, frame, v.x, v.y) else { continue };
            if k.spatial == SpatialInterpolation::Bezier {
                let has_in = idx > 0;
                let has_out = idx + 1 < len;
                let hc = HandleCtx { pic, frame, clip: path.clip, key: k, base: v, anchor: sp };
                if has_in {
                    interact_tangent_handle(app, ui, &painter, &hc, false, has_out, &mut actions);
                }
                if has_out {
                    interact_tangent_handle(app, ui, &painter, &hc, true, has_in, &mut actions);
                }
            }
            let draw_r = Rect::from_center_size(sp, vec2(8.0, 8.0));
            let hit_r = Rect::from_center_size(sp, vec2(14.0, 14.0));
            let resp = ui.interact(hit_r, egui::Id::unique(("mp-kf", path.clip.0, k.time.0)), Sense::click_and_drag()).on_hover_cursor(CursorIcon::Move);
            let fill = if resp.dragged() {
                HANDLE_AMBER
            } else if k.spatial == SpatialInterpolation::Bezier {
                Color32::from_rgb(0xff, 0xf3, 0xd1)
            } else {
                Color32::WHITE
            };
            let border = if resp.hovered() || resp.dragged() { Stroke::new(2.0, HANDLE_AMBER) } else { stroke };
            painter.rect_filled(draw_r, 0.0, fill);
            painter.rect_stroke(draw_r, 0.0, border, StrokeKind::Middle);
            keys.push((draw_r, format!("program.motionPath.{}.keyframe.{}", path.clip.0, k.time.0)));

            if resp.clicked_by(egui::PointerButton::Primary) {
                actions.push(("playhead.set".into(), json!({"time": tl_time.0})));
            }
            if resp.dragged_by(egui::PointerButton::Primary)
                && let Some(ptr) = resp.interact_pointer_pos()
                && let Some((nx, ny)) = to_sequence(pic, frame, ptr)
            {
                actions.push((
                    "effects.setKeyframe".into(),
                    json!({
                        "clip": path.clip.0,
                        "effect": "motion",
                        "param": "position",
                        "mediaTime": k.time.0,
                        "value": [nx, ny],
                        "merge": true,
                        "begin": resp.drag_started_by(egui::PointerButton::Primary),
                    }),
                ));
                painter.text(sp + vec2(10.0, -10.0), Align2::LEFT_BOTTOM, format!("{nx:.0}, {ny:.0}"), Tokens::mono(10.5), HANDLE_AMBER);
            }
            resp.context_menu(|ui| {
                let lin = crate::menus::checked_entry(ui, tl!("Spatial: Linear"), true, Some(k.spatial == SpatialInterpolation::Linear));
                app.auto.add("program.motionPath.menu.linear", lin.rect, "Spatial: Linear");
                if lin.clicked() {
                    actions.push((
                        "effects.setKeyframe".into(),
                        json!({"clip": path.clip.0, "effect": "motion", "param": "position", "mediaTime": k.time.0, "spatial": "linear"}),
                    ));
                    ui.close();
                }
                let bez = crate::menus::checked_entry(ui, tl!("Spatial: Bezier"), true, Some(k.spatial == SpatialInterpolation::Bezier));
                app.auto.add("program.motionPath.menu.bezier", bez.rect, "Spatial: Bezier");
                if bez.clicked() {
                    actions.push((
                        "effects.setKeyframe".into(),
                        json!({"clip": path.clip.0, "effect": "motion", "param": "position", "mediaTime": k.time.0, "spatial": "bezier"}),
                    ));
                    ui.close();
                }
                if k.spatial == SpatialInterpolation::Bezier {
                    ui.separator();
                    let rst = crate::menus::checked_entry(ui, tl!("Reset Spatial Handles"), true, None);
                    app.auto.add("program.motionPath.menu.reset", rst.rect, "Reset Spatial Handles");
                    if rst.clicked() {
                        actions.push((
                            "effects.setKeyframe".into(),
                            json!({"clip": path.clip.0, "effect": "motion", "param": "position", "mediaTime": k.time.0, "resetSpatial": true}),
                        ));
                        ui.close();
                    }
                }
            });
        }
        if let Some(p) = to_screen(pic, frame, path.now.x, path.now.y) {
            painter.circle_filled(p, 3.5, t.accent);
            painter.circle_stroke(p, 3.5, Stroke::new(1.0, Color32::WHITE));
        }
    }
    for (r, id) in keys {
        app.auto.add(&id, r, "motion path keyframe");
    }
    for (cmd, params) in actions {
        if let Err(e) = app.session.execute(&cmd, params) {
            app.ui.status = e.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_sequence_pixels_onto_the_picture() {
        let pic = Rect::from_min_max(pos2(10.0, 20.0), pos2(110.0, 70.0));
        assert_eq!(to_screen(pic, (1920, 1080), 960.0, 540.0), Some(pos2(60.0, 45.0)));
        assert_eq!(to_sequence(pic, (1920, 1080), pos2(60.0, 45.0)), Some((960.0, 540.0)));
    }

    #[test]
    fn arrows_follow_playback_direction_and_flip_for_reversed_clips() {
        let (a, b) = (pos2(0.0, 0.0), pos2(100.0, 0.0));
        assert_eq!(travel_dir(a, b, false), Some(vec2(1.0, 0.0)));
        assert_eq!(travel_dir(a, b, true), Some(vec2(-1.0, 0.0)));
        assert_eq!(travel_dir(a, pos2(10.0, 0.0), true), None);
    }

    #[test]
    fn hostile_numbers_draw_nothing_instead_of_panicking() {
        let pic = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 50.0));
        assert_eq!(to_screen(pic, (0, 0), 1.0, 1.0), None);
        assert_eq!(to_screen(pic, (1920, 1080), f64::NAN, 1.0), None);
        assert_eq!(to_screen(pic, (1920, 1080), 1.0, f64::INFINITY), None);
        assert_eq!(to_sequence(pic, (0, 0), pos2(50.0, 25.0)), None);
    }

    #[test]
    fn a_huge_position_does_not_build_millions_of_shapes() {
        let pic = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 50.0));
        let b = to_screen(pic, (1920, 1080), 1e9, 1e9).expect("finite");
        assert!(leg_shapes(pos2(0.0, 0.0), b, Color32::WHITE, 1.2).len() <= 1);
        assert_eq!(to_screen(pic, (1920, 1080), 1e300, 0.0), None);
        assert!(leg_shapes(pos2(0.0, 0.0), pos2(f32::INFINITY, 0.0), Color32::WHITE, 1.2).len() <= 1);
    }
}
