//! Motion path: the route a selected clip's Motion ▸ Position takes from its first keyframe to its
//! last, painted on the Program picture and editable directly on the canvas (#448).
//!
//! Keyframes are squares with a direction arrow on each leg, and the position at the playhead is a
//! dot. Drag a keyframe square to reposition it (one undo step per drag); right-click a keyframe
//! to switch between Linear and Spatial Bezier modes, reset spatial handles, or delete the
//! keyframe. In Spatial Bezier mode, drag the circular tangent handles to curve the path (hold Alt
//! while dragging to break handle symmetry).
//!
//! Automation ids: `program.motionPath.<clip>.keyframe.<media ticks>` for each keyframe square,
//! plus `.in` / `.out` for active Spatial Bezier tangent handles, and
//! `program.motionPath.menu.{linear,bezier,reset,delete}` for the keyframe context menu.

use craft::behavior::{CanvasView, kurbo::Point};
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::{ContentPainterCx, StrokeWidth};
use egui::{Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, vec2};
use filmcraft_geom::Vec2 as GeomVec2;
use filmcraft_project::{Interpolation, Keyframe, ParamValue, SpatialInterpolation, TrackItem, keyframe::eval_spatial_segment};
use filmcraft_time::Tick;
use serde_json::json;

use crate::FilmcraftApp;

/// Keyframes past this many are ignored, so a hostile project cannot make the overlay allocate.
const MAX_KEYFRAMES: usize = 512;
/// Legs longer than this many screen points are drawn as one solid line: a dotted line makes a
/// segment per few points, so a huge Position value would build millions of them.
const MAX_DOTTED_LEN: f32 = 20_000.0;
/// The dotted line's pattern, in screen points: a dot this long every `DOT_SPACING`. With
/// `MAX_DOTTED_LEN` it bounds the segments of one leg.
const DOT_LEN: f32 = 1.2;
const DOT_SPACING: f32 = 5.0;
/// The shortest leg, in screen points, that gets a direction arrow.
const ARROW_MIN_LEG: f32 = 24.0;
/// How opaque a Hold leg is.
const HOLD_FADE: f32 = 0.35;
/// How far past the picture the path still shows, in screen points: a keyframe at the frame's edge
/// keeps its whole square.
const PICTURE_MARGIN: f32 = 8.0;
/// Number of polyline subdivisions per Spatial Bezier leg.
const BEZIER_SAMPLES: usize = 24;
/// Hit target minimum size in screen points for keyframe squares and tangent handles.
const HIT_MIN_SIDE: f32 = 14.0;

#[derive(Clone, Copy)]
struct KeyPoint {
    pos: Point,
    interp: Interpolation,
    spatial: SpatialInterpolation,
    spatial_in: Option<GeomVec2>,
    spatial_out: Option<GeomVec2>,
    /// Keyframe time in clip media ticks.
    time: i64,
    /// Timeline time where this keyframe plays, for click-to-seek (`None` when outside the clip).
    tl_time: Option<i64>,
}

/// One selected clip's path, in sequence pixels.
struct ClipPath {
    clip: u64,
    points: Vec<KeyPoint>,
    now: Point,
    reverse: bool,
}

/// The Position paths of the selected clips under the playhead, in sequence pixels.
pub(crate) struct MotionPath {
    clips: Vec<ClipPath>,
    frame: (u32, u32),
    /// The sequence's pixel aspect: the Program canvas's document is in square units, `par` times as wide.
    par: f64,
}

fn timeline_time_of(it: &TrackItem, m: Tick) -> Tick {
    let offset = if it.reverse { it.source_out() - m - Tick(1) } else { m - it.source_in };
    it.start + Tick((offset.0 as f64 / it.speed.abs().max(1e-6)).round() as i64)
}

/// The paths of the selected clips under the playhead whose Motion Position has keyframes; `None`
/// when there are none.
pub(crate) fn path(app: &FilmcraftApp) -> Option<MotionPath> {
    let seq = app.session.active_sequence()?;
    let ph = app.session.playhead();
    let mut clips = Vec::new();
    for clip in &app.session.state.selection {
        let Some((_, it)) = seq.find_item(*clip) else { continue };
        if ph < it.start || ph >= it.end() {
            continue;
        }
        let Some(motion) = it.effect("motion").filter(|m| m.enabled) else { continue };
        let Some(param) = motion.param("position").filter(|p| p.keyframes.len() >= 2) else { continue };
        let finite = |v: GeomVec2| v.x.is_finite() && v.y.is_finite();
        let points = param
            .keyframes
            .iter()
            .take(MAX_KEYFRAMES)
            .filter_map(|k| {
                let v = k.value.as_vec2()?;
                let tl = timeline_time_of(it, k.time);
                finite(v).then_some(KeyPoint {
                    pos: Point::new(v.x, v.y),
                    interp: k.interp,
                    spatial: k.spatial,
                    spatial_in: k.spatial_in.filter(|t| finite(*t)),
                    spatial_out: k.spatial_out.filter(|t| finite(*t)),
                    time: k.time.0,
                    tl_time: (tl >= it.start && tl < it.end()).then_some(tl.0),
                })
            })
            .collect();
        let now = motion.vec2_at("position", it.effect_time_at(ph));
        clips.push(ClipPath { clip: clip.0, points, now: Point::new(now.x, now.y), reverse: it.reverse });
    }
    let par = crate::panels::monitor_view::pixel_aspect(app, crate::panels::monitor::Which::Program);
    let par = if par.is_finite() && par > 0.0 { par } else { 1.0 };
    (!clips.is_empty()).then_some(MotionPath { clips, frame: (seq.settings.width, seq.settings.height), par })
}

/// The dots of the leg `a`→`b` on screen, as short segments; one solid segment when the leg is too
/// long (or its length is not a number) to dot, and none when an end is not a number.
pub(crate) fn leg_segments(a: Pos2, b: Pos2) -> Vec<(Pos2, Pos2)> {
    if !a.is_finite() || !b.is_finite() {
        return Vec::new();
    }
    let len = (b - a).length();
    if !len.is_finite() || len > MAX_DOTTED_LEN {
        return vec![(a, b)];
    }
    if len <= 0.0 {
        return Vec::new();
    }
    let dir = (b - a) / len;
    let mut segments = Vec::new();
    let mut at = 0.0;
    while at < len {
        segments.push((a + dir * at, a + dir * (at + DOT_LEN).min(len)));
        at += DOT_SPACING;
    }
    segments
}

/// Unit direction of travel along the leg `a`→`b`, or `None` when the leg is too short for an arrow.
/// A reversed clip evaluates its effects backwards in media time, so it travels `b`→`a`.
fn travel_dir(a: Pos2, b: Pos2, reverse: bool) -> Option<Vec2> {
    let d = if reverse { a - b } else { b - a };
    let len = d.length();
    (len.is_finite() && len >= ARROW_MIN_LEG).then(|| d / len)
}

fn as_keyframe(kp: &KeyPoint) -> Keyframe {
    let mut k = Keyframe::new(Tick(kp.time), ParamValue::Vec2(GeomVec2::new(kp.pos.x, kp.pos.y)));
    k.interp = kp.interp;
    k.spatial = kp.spatial;
    k.spatial_in = kp.spatial_in;
    k.spatial_out = kp.spatial_out;
    k
}

fn draw_dotted_polyline(painter: &egui::Painter, pts: &[Pos2], stroke: Stroke) {
    if pts.len() < 2 {
        return;
    }
    let mut total = 0.0_f32;
    for seg in pts.windows(2) {
        let len = (seg[1] - seg[0]).length();
        if !len.is_finite() {
            return;
        }
        total += len;
        if total > MAX_DOTTED_LEN {
            for s in pts.windows(2) {
                painter.line_segment([s[0], s[1]], stroke);
            }
            return;
        }
    }
    let mut carry = 0.0_f32;
    for seg in pts.windows(2) {
        let d = seg[1] - seg[0];
        let len = d.length();
        if len <= 0.0 {
            continue;
        }
        let dir = d / len;
        let mut at = carry;
        while at < len {
            painter.line_segment([seg[0] + dir * at, seg[0] + dir * (at + DOT_LEN).min(len)], stroke);
            at += DOT_SPACING;
        }
        carry = (at - len).rem_euclid(DOT_SPACING);
    }
}

impl MotionPath {
    /// The screen point of sequence pixel `p`: through the pixel aspect into the canvas's square units, then `view`.
    fn to_screen(&self, view: &CanvasView, p: Point) -> Pos2 {
        view.to_screen(Point::new(p.x * self.par, p.y))
    }

    /// The sequence pixel corresponding to screen position `s` through `view`.
    fn to_sequence(&self, view: &CanvasView, s: Pos2) -> Option<GeomVec2> {
        if !s.is_finite() || !self.par.is_finite() || self.par <= 0.0 {
            return None;
        }
        let doc = view.to_doc(s);
        (doc.x.is_finite() && doc.y.is_finite()).then_some(GeomVec2::new(doc.x / self.par, doc.y))
    }

    fn picture_clip(&self, view: &CanvasView) -> Option<Rect> {
        if self.frame.0 == 0 || self.frame.1 == 0 {
            return None;
        }
        let (w, h) = (f64::from(self.frame.0), f64::from(self.frame.1));
        let corners = [Point::new(0.0, 0.0), Point::new(w, 0.0), Point::new(w, h), Point::new(0.0, h)].map(|p| self.to_screen(view, p));
        corners.iter().all(|p| p.is_finite()).then(|| Rect::from_points(&corners).expand(PICTURE_MARGIN))
    }

    /// Paints the paths through `view`, inside the picture's paint and so under the canvas
    /// controls.
    pub(crate) fn paint(&self, cx: &ContentPainterCx<'_>, view: &CanvasView) {
        let Some(clip_rect) = self.picture_clip(view) else { return };
        cx.clipped(clip_rect, |cx| self.paint_clipped(cx, view));
    }

    fn paint_clipped(&self, cx: &ContentPainterCx<'_>, view: &CanvasView) {
        let style = cx.style_cx();
        let overlay = &style.tokens.color.overlay;
        let (line, fill) = (style.color(overlay.line).egui(), style.color(overlay.handle_fill).egui());
        let handle_accent = style.color(style.tokens.color.status.warn.solid).egui();
        let side = style.tokens.size.handle.sm;
        let (leg, mark) = (Stroke::new(cx.stroke_width(StrokeWidth::Medium), line), Stroke::new(cx.stroke_width(StrokeWidth::Thin), line));
        let arm_stroke = Stroke::new(cx.stroke_width(StrokeWidth::Thin), handle_accent);
        for clip in &self.clips {
            let screen_pts: Vec<(Pos2, &KeyPoint)> = clip
                .points
                .iter()
                .filter_map(|kp| {
                    let s = self.to_screen(view, kp.pos);
                    s.is_finite().then_some((s, kp))
                })
                .collect();
            for pair in screen_pts.windows(2) {
                let [(a_scr, a_kp), (b_scr, b_kp)] = pair else { continue };
                if a_kp.interp == Interpolation::Hold {
                    cx.faded(HOLD_FADE, |cx| {
                        for (from, to) in leg_segments(*a_scr, *b_scr) {
                            cx.painter.line_segment([from, to], mark);
                        }
                    });
                    continue;
                }
                if a_kp.spatial == SpatialInterpolation::Bezier || b_kp.spatial == SpatialInterpolation::Bezier {
                    let (ka, kb) = (as_keyframe(a_kp), as_keyframe(b_kp));
                    let mut poly = Vec::with_capacity(BEZIER_SAMPLES + 1);
                    for step in 0..=BEZIER_SAMPLES {
                        let s = step as f64 / BEZIER_SAMPLES as f64;
                        let pt = eval_spatial_segment(&ka, &kb, s)
                            .unwrap_or(GeomVec2::new(a_kp.pos.x + (b_kp.pos.x - a_kp.pos.x) * s, a_kp.pos.y + (b_kp.pos.y - a_kp.pos.y) * s));
                        let scr = self.to_screen(view, Point::new(pt.x, pt.y));
                        if scr.is_finite() {
                            poly.push(scr);
                        }
                    }
                    draw_dotted_polyline(&cx.painter, &poly, leg);
                    if poly.len() >= 3 {
                        let m = poly.len() / 2;
                        let chord = (poly[poly.len() - 1] - poly[0]).length();
                        let tangent = if clip.reverse { poly[m - 1] - poly[m + 1] } else { poly[m + 1] - poly[m - 1] };
                        let tlen = tangent.length();
                        if chord >= ARROW_MIN_LEG && tlen.is_finite() && tlen > 1e-3 {
                            let n = tangent / tlen;
                            let (mid, half) = (poly[m], side / 2.0);
                            let across = vec2(-n.y, n.x) * half;
                            cx.painter.line_segment([mid - n * half + across, mid + n * half], leg);
                            cx.painter.line_segment([mid - n * half - across, mid + n * half], leg);
                        }
                    }
                } else {
                    for (from, to) in leg_segments(*a_scr, *b_scr) {
                        cx.painter.line_segment([from, to], leg);
                    }
                    if let Some(n) = travel_dir(*a_scr, *b_scr, clip.reverse) {
                        let (mid, half) = (a_scr.lerp(*b_scr, 0.5), side / 2.0);
                        let across = vec2(-n.y, n.x) * half;
                        cx.painter.line_segment([mid - n * half + across, mid + n * half], leg);
                        cx.painter.line_segment([mid - n * half - across, mid + n * half], leg);
                    }
                }
            }
            let n_pts = screen_pts.len();
            for (idx, (p, kp)) in screen_pts.iter().enumerate() {
                if kp.spatial == SpatialInterpolation::Bezier {
                    let r = (side * 0.55).max(3.5);
                    let in_active = idx > 0 && clip.points[idx - 1].interp != Interpolation::Hold;
                    let out_active = idx + 1 < n_pts && kp.interp != Interpolation::Hold;
                    if in_active && let Some(ti) = kp.spatial_in {
                        let h = self.to_screen(view, Point::new(kp.pos.x + ti.x, kp.pos.y + ti.y));
                        if h.is_finite() {
                            cx.painter.line_segment([*p, h], arm_stroke);
                            cx.painter.circle_filled(h, r, handle_accent);
                            cx.painter.circle_stroke(h, r, Stroke::new(cx.stroke_width(StrokeWidth::Thin), fill));
                        }
                    }
                    if out_active && let Some(to) = kp.spatial_out {
                        let h = self.to_screen(view, Point::new(kp.pos.x + to.x, kp.pos.y + to.y));
                        if h.is_finite() {
                            cx.painter.line_segment([*p, h], arm_stroke);
                            cx.painter.circle_filled(h, r, handle_accent);
                            cx.painter.circle_stroke(h, r, Stroke::new(cx.stroke_width(StrokeWidth::Thin), fill));
                        }
                    }
                }
                let square = Rect::from_center_size(*p, vec2(side, side));
                cx.painter.rect_filled(square, 0.0, fill);
                cx.painter.rect_stroke(square, 0.0, leg, StrokeKind::Middle);
            }
            let now = self.to_screen(view, clip.now);
            if now.is_finite() {
                cx.painter.circle_filled(now, side / 2.0, line);
                cx.painter.circle_stroke(now, side / 2.0, Stroke::new(cx.stroke_width(StrokeWidth::Thin), fill));
            }
        }
    }

    /// Registers interactive keyframe squares, Spatial Bezier tangent handles, and context menus
    /// on the Program canvas. When `interactive` is false (e.g. while the Hand tool or mask pen is
    /// active), automation regions are still published without capturing pointer drags.
    pub(crate) fn canvas_controls(&self, app: &mut FilmcraftApp, ui: &mut egui::Ui, view: &CanvasView, interactive: bool) {
        let Some(clip_rect) = self.picture_clip(view) else { return };
        let side = HIT_MIN_SIDE;
        let mut actions: Vec<(&'static str, serde_json::Value)> = Vec::new();

        for clip in &self.clips {
            let n_pts = clip.points.len();
            for (idx, kp) in clip.points.iter().enumerate() {
                let p = self.to_screen(view, kp.pos);
                if !p.is_finite() {
                    continue;
                }
                let base_id = format!("program.motionPath.{}.keyframe.{}", clip.clip, kp.time);

                // Spatial Bezier tangent handles (in / out) are interacted with first so handles
                // close to a keyframe remain grabbable.
                let in_active = idx > 0 && clip.points[idx - 1].interp != Interpolation::Hold;
                let out_active = idx + 1 < n_pts && kp.interp != Interpolation::Hold;
                if kp.spatial == SpatialInterpolation::Bezier {
                    for (is_out, show, tangent) in [(false, in_active, kp.spatial_in), (true, out_active, kp.spatial_out)] {
                        let Some(t_off) = tangent.filter(|_| show) else { continue };
                        let h_scr = self.to_screen(view, Point::new(kp.pos.x + t_off.x, kp.pos.y + t_off.y));
                        let suffix = if is_out { "out" } else { "in" };
                        let handle_id = format!("{base_id}.{suffix}");
                        let egui_id = ui.scope_id().with(&handle_id);
                        let active_drag = interactive && ui.ctx().is_being_dragged(egui_id);
                        if !h_scr.is_finite() || (!clip_rect.contains(h_scr) && !active_drag) {
                            continue;
                        }
                        let hit = Rect::from_center_size(h_scr, vec2(side, side));
                        if !interactive {
                            crate::automation::access_region(ui, &handle_id, hit, "motion path tangent handle");
                            continue;
                        }
                        let resp = ui.interact(hit, egui_id, Sense::drag());
                        ui.ctx().accesskit_node_builder(resp.id, |builder| {
                            builder.set_role(egui::accesskit::Role::Button);
                            builder.set_author_id(handle_id.clone());
                            builder.set_label(tl!("Motion Path Tangent Handle").to_owned());
                        });
                        if resp.hovered() || resp.dragged() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                        }
                        let off_id = egui_id.with("grab_offset");
                        if resp.drag_started() {
                            let origin = ui.ctx().input(|i| i.pointer.press_origin().or_else(|| i.pointer.interact_pos()));
                            let grab_offset = origin.map_or(Vec2::ZERO, |o| h_scr - o);
                            ui.ctx().data_mut(|d| d.insert_temp(off_id, grab_offset));
                        }
                        if (resp.dragged() || resp.drag_stopped())
                            && let Some(ptr) = resp.interact_pointer_pos()
                        {
                            let grab_offset = ui.ctx().data(|d| d.get_temp::<Vec2>(off_id)).unwrap_or(Vec2::ZERO);
                            if let Some(seq_pt) = self.to_sequence(view, ptr + grab_offset) {
                                let off = GeomVec2::new(seq_pt.x - kp.pos.x, seq_pt.y - kp.pos.y);
                                let alt = ui.input(|i| i.modifiers.alt);
                                let mut params = json!({
                                    "clip": clip.clip,
                                    "effect": "motion",
                                    "param": "position",
                                    "mediaTime": kp.time,
                                    "merge": true,
                                    "begin": resp.drag_started(),
                                });
                                if is_out {
                                    params["spatialOut"] = json!([off.x, off.y]);
                                    if !alt && in_active {
                                        params["spatialIn"] = json!([-off.x, -off.y]);
                                    }
                                } else {
                                    params["spatialIn"] = json!([off.x, off.y]);
                                    if !alt && out_active {
                                        params["spatialOut"] = json!([-off.x, -off.y]);
                                    }
                                }
                                actions.push(("effects.setKeyframe", params));
                            }
                        }
                        if !resp.dragged() {
                            ui.ctx().data_mut(|d| d.remove::<Vec2>(off_id));
                        }
                    }
                }

                let hit = Rect::from_center_size(p, vec2(side, side));
                let egui_id = ui.scope_id().with(&base_id);
                let active_drag = interactive && ui.ctx().is_being_dragged(egui_id);
                if !interactive || (!clip_rect.contains(p) && !active_drag) {
                    crate::automation::access_region(ui, &base_id, hit, "motion path keyframe");
                    continue;
                }
                let resp = ui.interact(hit, egui_id, Sense::click_and_drag());
                ui.ctx().accesskit_node_builder(resp.id, |builder| {
                    builder.set_role(egui::accesskit::Role::Button);
                    builder.set_author_id(base_id.clone());
                    builder.set_label(tl!("Motion Path Keyframe").to_owned());
                    builder.add_action(egui::accesskit::Action::Click);
                    builder.add_action(egui::accesskit::Action::ShowContextMenu);
                });
                if resp.hovered() || resp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
                }
                let off_id = egui_id.with("grab_offset");
                if resp.drag_started() {
                    let origin = ui.ctx().input(|i| i.pointer.press_origin().or_else(|| i.pointer.interact_pos()));
                    let grab_offset = origin.map_or(Vec2::ZERO, |o| p - o);
                    ui.ctx().data_mut(|d| d.insert_temp(off_id, grab_offset));
                }
                if (resp.dragged() || resp.drag_stopped())
                    && let Some(ptr) = resp.interact_pointer_pos()
                {
                    let grab_offset = ui.ctx().data(|d| d.get_temp::<Vec2>(off_id)).unwrap_or(Vec2::ZERO);
                    if let Some(seq_pt) = self.to_sequence(view, ptr + grab_offset) {
                        actions.push((
                            "effects.setKeyframe",
                            json!({
                                "clip": clip.clip,
                                "effect": "motion",
                                "param": "position",
                                "mediaTime": kp.time,
                                "value": [seq_pt.x, seq_pt.y],
                                "merge": true,
                                "begin": resp.drag_started(),
                            }),
                        ));
                    }
                }
                if !resp.dragged() {
                    ui.ctx().data_mut(|d| d.remove::<Vec2>(off_id));
                }
                if resp.clicked()
                    && let Some(tl_time) = kp.tl_time
                {
                    actions.push(("playhead.set", json!({"time": tl_time})));
                }
                let base_params = json!({
                    "clip": clip.clip,
                    "effect": "motion",
                    "param": "position",
                    "mediaTime": kp.time,
                });
                let menu_id = egui_id.with("ctx_menu");
                let access_ctx = ui.ctx().input(|i| {
                    i.events.iter().any(|e| {
                        matches!(
                            e,
                            egui::Event::AccessKitActionRequest(r)
                                if r.target_node == resp.id.accesskit_id() && r.action == egui::accesskit::Action::ShowContextMenu
                        )
                    })
                });
                let mut open = ui.ctx().data(|d| d.get_temp::<bool>(menu_id)).unwrap_or(false);
                if resp.secondary_clicked() || access_ctx {
                    open = true;
                }
                if open {
                    ui.push_id(&base_id, |ui| {
                        let shown =
                            Menu::context(tl!("Motion Path Keyframe"), &resp).anchor(Anchor::Rect(hit)).open(Bind::bound(&mut open)).show(ui, |ui, _| {
                                if MenuItem::new(tl!("Spatial: Linear"))
                                    .automation_key("program.motionPath.menu.linear")
                                    .check(kp.spatial == SpatialInterpolation::Linear)
                                    .show(ui)
                                    .ran
                                {
                                    let mut p = base_params.clone();
                                    p["spatial"] = json!("linear");
                                    actions.push(("effects.setKeyframe", p));
                                }
                                if MenuItem::new(tl!("Spatial: Bezier"))
                                    .automation_key("program.motionPath.menu.bezier")
                                    .check(kp.spatial == SpatialInterpolation::Bezier)
                                    .show(ui)
                                    .ran
                                {
                                    let mut p = base_params.clone();
                                    p["spatial"] = json!("bezier");
                                    actions.push(("effects.setKeyframe", p));
                                }
                                if kp.spatial == SpatialInterpolation::Bezier
                                    && MenuItem::new(tl!("Reset Spatial Handles")).automation_key("program.motionPath.menu.reset").show(ui).ran
                                {
                                    let mut p = base_params.clone();
                                    p["resetSpatial"] = json!(true);
                                    actions.push(("effects.setKeyframe", p));
                                }
                                Divider::horizontal().show(ui);
                                if MenuItem::new(tl!("Delete Keyframe")).automation_key("program.motionPath.menu.delete").show(ui).ran {
                                    actions.push(("effects.deleteKeyframe", base_params.clone()));
                                }
                            });
                        if shown.output.closed.is_some() {
                            open = false;
                        }
                    });
                }
                ui.ctx().data_mut(|d| {
                    if open {
                        d.insert_temp(menu_id, true);
                    } else {
                        d.remove::<bool>(menu_id);
                    }
                });
            }
        }

        for (cmd, params) in actions {
            match app.session.execute(cmd, params) {
                Ok(_) if cmd == "playhead.set" => app.reanchor_playback(app.now()),
                Ok(_) => {}
                Err(e) => app.ui.status = e.to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    #[test]
    fn arrows_follow_playback_direction_and_flip_for_reversed_clips() {
        let (a, b) = (pos2(0.0, 0.0), pos2(100.0, 0.0));
        assert_eq!(travel_dir(a, b, false), Some(vec2(1.0, 0.0)));
        assert_eq!(travel_dir(a, b, true), Some(vec2(-1.0, 0.0)));
        assert_eq!(travel_dir(a, pos2(10.0, 0.0), true), None);
    }

    #[test]
    fn hostile_numbers_draw_nothing_instead_of_panicking() {
        assert!(leg_segments(pos2(f32::NAN, 0.0), Pos2::ZERO).is_empty());
        assert!(leg_segments(Pos2::ZERO, pos2(f32::INFINITY, 0.0)).is_empty());
    }

    #[test]
    fn a_huge_position_does_not_build_millions_of_shapes() {
        assert!(leg_segments(Pos2::ZERO, pos2(1e9, 1e9)).len() <= 1);
        assert!(leg_segments(Pos2::ZERO, pos2(MAX_DOTTED_LEN, 0.0)).len() as f32 <= MAX_DOTTED_LEN / DOT_SPACING + 1.0);
    }
}
