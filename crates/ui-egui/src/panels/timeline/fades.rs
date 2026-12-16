//! Quick clip-corner fade handles on the Timeline (#4535).
//!
//! Each wide-enough video or audio clip gets top-left (Fade In) and top-right (Fade Out) corner
//! handles computed from one shared layout helper (`handle_rects`) used for both painting and
//! pointer/automation hit-testing. When fade-in and fade-out meet in the middle of a clip, the two
//! handle rects separate side-by-side around the meeting point so both remain independently
//! targetable.
//!
//! Automation ids: `timeline.clip.<id>.fadeIn`, `timeline.clip.<id>.fadeOut`, and
//! `timeline.fadeMenu.{linear,smooth,equalPower,remove}`.

use craft::timeline::ui::{TimeAxis, TimelineRow};
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::{ContentPainterCx, StrokeWidth};
use egui::{Color32, Event, PointerButton, Pos2, Rect, Shape, Stroke, pos2};
use filmcraft_project::{ClipFades, ClipId, FadeCurve, ItemId, Sequence, TrackItem};
use filmcraft_time::Tick;
use serde_json::json;

use crate::FilmcraftApp;
use crate::state::Tool;

const MIN_CLIP_W: f32 = 20.0;
const MIN_CLIP_H: f32 = 14.0;
const HANDLE_W: f32 = 10.0;
const HANDLE_H: f32 = 7.0;
const HALF: f32 = HANDLE_W * 0.5;
const CURVE_SAMPLES: usize = 16;
const DOUBLE_CLICK_S: f64 = 0.4;

/// Shared handle rectangles for a clip's fade-in (left) and fade-out (right) corner handles.
/// Returns `None` when the clip is too small to host corner handles.
/// When the two handles would overlap (for example when `fade_in + fade_out == clip_duration`),
/// they separate side-by-side around their meeting point so both stay independently targetable.
pub(super) fn handle_rects(body: Rect, fades: ClipFades, clip_duration: Tick) -> Option<(Rect, Rect)> {
    if body.width() < MIN_CLIP_W || body.height() < MIN_CLIP_H || clip_duration <= Tick::ZERO {
        return None;
    }
    let in_frac = (fades.fade_in.0 as f64 / clip_duration.0 as f64).clamp(0.0, 1.0) as f32;
    let out_frac = (fades.fade_out.0 as f64 / clip_duration.0 as f64).clamp(0.0, 1.0) as f32;
    let raw_in_x = body.min.x + body.width() * in_frac;
    let raw_out_x = body.max.x - body.width() * out_frac;
    let mut in_cx = (raw_in_x + if fades.fade_in <= Tick::ZERO { HALF } else { 0.0 }).clamp(body.min.x + HALF, body.max.x - HALF);
    let mut out_cx = (raw_out_x - if fades.fade_out <= Tick::ZERO { HALF } else { 0.0 }).clamp(body.min.x + HALF, body.max.x - HALF);
    if in_cx + HALF > out_cx - HALF {
        let mid = ((raw_in_x + raw_out_x) * 0.5).clamp(body.min.x + HANDLE_W, body.max.x - HANDLE_W);
        in_cx = mid - HALF;
        out_cx = mid + HALF;
    }
    let y0 = body.min.y;
    let y1 = (body.min.y + HANDLE_H).min(body.max.y);
    let in_rect = Rect::from_min_max(pos2(in_cx - HALF, y0), pos2(in_cx + HALF, y1));
    let out_rect = Rect::from_min_max(pos2(out_cx - HALF, y0), pos2(out_cx + HALF, y1));
    Some((in_rect, out_rect))
}

/// Paint the clip's fade-in / fade-out curve shading and corner handles inside `body`.
pub(super) fn paint(cx: &ContentPainterCx<'_>, body: Rect, visible: Rect, it: &TrackItem, highlight: bool) {
    let Some((in_rect, out_rect)) = handle_rects(body, it.fades, it.duration) else { return };
    let sx = cx.style_cx();
    let tokens = &sx.tokens;
    let line_col = sx.color(tokens.color.overlay.line).egui();
    let handle_fill = sx.color(tokens.color.overlay.handle_fill).egui();
    let active_col = sx.color(tokens.color.status.warn.solid).egui();
    let curve_stroke = Stroke::new(cx.stroke_width(StrokeWidth::Thin), line_col);
    let shade = Color32::from_black_alpha(72);

    if it.fades.fade_in > Tick::ZERO && it.duration > Tick::ZERO {
        let frac = (it.fades.fade_in.0 as f64 / it.duration.0 as f64).clamp(0.0, 1.0) as f32;
        let x0 = body.min.x;
        let x1 = (body.min.x + body.width() * frac).min(body.max.x);
        if x1 > x0 + 0.5 {
            let mut pts = Vec::with_capacity(CURVE_SAMPLES + 1);
            for i in 0..=CURVE_SAMPLES {
                let p = i as f64 / CURVE_SAMPLES as f64;
                let x = x0 + (x1 - x0) * p as f32;
                let y = body.max.y - body.height() * it.fades.in_curve.eval(p) as f32;
                pts.push(pos2(x, y));
            }
            let mut poly = Vec::with_capacity(pts.len() + 1);
            poly.push(pos2(x0, body.min.y));
            poly.extend_from_slice(&pts);
            cx.clipped(visible, |cx| {
                cx.painter.add(Shape::convex_polygon(poly, shade, Stroke::NONE));
                cx.painter.add(Shape::line(pts, curve_stroke));
            });
        }
    }

    if it.fades.fade_out > Tick::ZERO && it.duration > Tick::ZERO {
        let frac = (it.fades.fade_out.0 as f64 / it.duration.0 as f64).clamp(0.0, 1.0) as f32;
        let x0 = (body.max.x - body.width() * frac).max(body.min.x);
        let x1 = body.max.x;
        if x1 > x0 + 0.5 {
            let mut pts = Vec::with_capacity(CURVE_SAMPLES + 1);
            for i in 0..=CURVE_SAMPLES {
                let p = i as f64 / CURVE_SAMPLES as f64;
                let x = x0 + (x1 - x0) * p as f32;
                let y = body.max.y - body.height() * it.fades.out_curve.eval(1.0 - p) as f32;
                pts.push(pos2(x, y));
            }
            let mut poly = Vec::with_capacity(pts.len() + 1);
            poly.push(pos2(x1, body.min.y));
            poly.extend(pts.iter().copied().rev());
            cx.clipped(visible, |cx| {
                cx.painter.add(Shape::convex_polygon(poly, shade, Stroke::NONE));
                cx.painter.add(Shape::line(pts, curve_stroke));
            });
        }
    }

    let draw_handle = |r: Rect, active: bool| {
        if !active && !highlight {
            return;
        }
        let c = r.center();
        let rad = if active { 3.5 } else { 2.8 };
        let fill = if active { active_col } else { handle_fill };
        cx.clipped(visible, |cx| {
            cx.painter.circle_filled(c, rad, fill);
            cx.painter.circle_stroke(c, rad, Stroke::new(cx.stroke_width(StrokeWidth::Thin), line_col));
        });
    };
    draw_handle(in_rect, it.fades.fade_in > Tick::ZERO);
    draw_handle(out_rect, it.fades.fade_out > Tick::ZERO);
}

#[derive(Clone, Copy)]
struct HandleHit {
    clip: ClipId,
    fade_in: bool,
    rect: Rect,
    lane_left: f32,
    initial_fade: Tick,
    clip_duration: Tick,
}

#[derive(Clone, Copy)]
struct ActiveDrag {
    clip: ClipId,
    fade_in: bool,
    lane_left: f32,
    press_tick: Tick,
    initial_fade: Tick,
    clip_duration: Tick,
    first_sent: bool,
}

#[derive(Clone, Copy)]
enum PendingAction {
    Drag { clip: ClipId, fade_in: bool, duration: Tick, begin: bool },
    Clear { clip: ClipId, fade_in: bool },
    OpenMenu { clip: ClipId, fade_in: bool, rect: Rect },
}

/// Pre-Timeline pointer interceptor for clip-corner fade handles, mirroring `HeaderWheel` in
/// `timeline.rs` so dragging or right-clicking a corner handle never starts a clip trim or move.
#[derive(Default)]
pub(crate) struct FadeHandles {
    last: Option<(egui::ViewportId, u64, egui::LayerId, ItemId)>,
    axis: Option<TimeAxis>,
    enabled: bool,
    handles: Vec<HandleHit>,
    pointer: Option<Pos2>,
    drag: Option<ActiveDrag>,
    last_click: Option<(ClipId, bool, f64)>,
    pending: Vec<PendingAction>,
    open_menu: Option<(ClipId, bool, Rect)>,
}

impl egui::Plugin for FadeHandles {
    fn debug_name(&self) -> &'static str {
        "filmcraft.timeline.fade_handles"
    }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx();
        let Some((viewport, frame, layer, _)) = self.last else { return };
        if viewport != ctx.viewport_id() {
            return;
        }
        if ctx.cumulative_frame_nr() > frame + 1 || !self.enabled {
            self.drag = None;
            self.pending.clear();
            return;
        }
        let Some(axis) = self.axis else { return };
        let now_s = ctx.input(|i| i.time);
        let mut pointer = self.pointer;
        let mut events = ctx.input_mut(|i| std::mem::take(&mut i.raw.events));
        events.retain(|event| match event {
            Event::PointerMoved(p) => {
                pointer = Some(*p);
                if let Some(drag) = self.drag.as_mut() {
                    let cur_tick = axis.tick_at(p.x, drag.lane_left);
                    let delta = cur_tick - drag.press_tick;
                    if delta != Tick::ZERO {
                        self.last_click = None;
                        let target = if drag.fade_in { drag.initial_fade + delta } else { drag.initial_fade - delta };
                        let target = target.clamp(Tick::ZERO, drag.clip_duration);
                        let begin = !drag.first_sent;
                        drag.first_sent = true;
                        self.pending.push(PendingAction::Drag { clip: drag.clip, fade_in: drag.fade_in, duration: target, begin });
                    }
                    return false;
                }
                true
            }
            Event::PointerGone => {
                pointer = None;
                true
            }
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers } if modifiers.is_none() => {
                pointer = Some(*pos);
                if ctx.layer_id_at(*pos) != Some(layer) {
                    return true;
                }
                let Some(hit) = self.handles.iter().copied().find(|h| h.rect.contains(*pos)) else {
                    return true;
                };
                if let Some((lc, li, lt)) = self.last_click
                    && lc == hit.clip
                    && li == hit.fade_in
                    && (now_s - lt) <= DOUBLE_CLICK_S
                {
                    self.last_click = None;
                    self.drag = None;
                    self.pending.push(PendingAction::Clear { clip: hit.clip, fade_in: hit.fade_in });
                    return false;
                }
                self.last_click = Some((hit.clip, hit.fade_in, now_s));
                let press_tick = axis.tick_at(pos.x, hit.lane_left);
                self.drag = Some(ActiveDrag {
                    clip: hit.clip,
                    fade_in: hit.fade_in,
                    lane_left: hit.lane_left,
                    press_tick,
                    initial_fade: hit.initial_fade,
                    clip_duration: hit.clip_duration,
                    first_sent: false,
                });
                false
            }
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, .. } => {
                pointer = Some(*pos);
                if let Some(mut drag) = self.drag.take() {
                    let cur_tick = axis.tick_at(pos.x, drag.lane_left);
                    let delta = cur_tick - drag.press_tick;
                    if delta != Tick::ZERO || drag.first_sent {
                        let target = if drag.fade_in { drag.initial_fade + delta } else { drag.initial_fade - delta };
                        let target = target.clamp(Tick::ZERO, drag.clip_duration);
                        let begin = !drag.first_sent;
                        drag.first_sent = true;
                        self.pending.push(PendingAction::Drag { clip: drag.clip, fade_in: drag.fade_in, duration: target, begin });
                    }
                    return false;
                }
                true
            }
            Event::PointerButton { pos, button: PointerButton::Secondary, pressed: true, .. } => {
                pointer = Some(*pos);
                if ctx.layer_id_at(*pos) != Some(layer) {
                    return true;
                }
                if let Some(hit) = self.handles.iter().copied().find(|h| h.rect.contains(*pos)) {
                    self.pending.push(PendingAction::OpenMenu { clip: hit.clip, fade_in: hit.fade_in, rect: hit.rect });
                    return false;
                }
                true
            }
            _ => true,
        });
        self.pointer = pointer;
        ctx.input_mut(|i| i.raw.events = events);
    }
}

/// Apply any fade edits captured before `Timeline::show_at`, publish current handle hit rects
/// and AccessKit nodes for automation/screen-readers, and render the active fade context menu.
/// Never holds the `FadeHandles` plugin mutex across commands or widget rendering.
pub(super) fn after_timeline(app: &mut FilmcraftApp, ui: &mut egui::Ui, timeline_rect: Rect, seq_id: ItemId, seq: &Sequence) {
    let ctx = ui.ctx().clone();
    let plugin = ctx.plugin_or_default::<FadeHandles>();
    let (pending, mut open_menu) = {
        let mut guard = plugin.lock();
        let pending = if guard.last.is_some_and(|(v, _, _, id)| v == ctx.viewport_id() && id == seq_id) {
            std::mem::take(&mut guard.pending)
        } else {
            guard.pending.clear();
            Vec::new()
        };
        (pending, guard.open_menu)
    };

    for action in pending {
        match action {
            PendingAction::Drag { clip, fade_in, duration, begin } => {
                let edge = if fade_in { "in" } else { "out" };
                if let Err(e) =
                    app.session.execute("clip.setFade", json!({"clip": clip.0, "edge": edge, "duration": duration.0, "merge": true, "begin": begin}))
                {
                    app.ui.status = e.to_string();
                }
            }
            PendingAction::Clear { clip, fade_in } => {
                let edge = if fade_in { "in" } else { "out" };
                if let Err(e) = app.session.execute("clip.setFade", json!({"clip": clip.0, "edge": edge, "duration": 0})) {
                    app.ui.status = e.to_string();
                }
            }
            PendingAction::OpenMenu { clip, fade_in, rect } => {
                open_menu = Some((clip, fade_in, rect));
            }
        }
    }

    // Rebuild handle hit rects from the sequence after any edit above so painting, hit testing,
    // and AccessKit automation keys share one exact geometry.
    let mut handles = Vec::new();
    let Some(axis) = app.tl.axis else {
        let mut guard = plugin.lock();
        guard.handles.clear();
        guard.last = None;
        guard.axis = None;
        guard.open_menu = None;
        return;
    };
    let clip_rect = timeline_rect.intersect(ui.clip_rect());
    let unlocked_selection = app.ui.tool == Tool::Selection;
    let current_seq = app.session.project.sequence(seq_id).unwrap_or(seq);
    let rows: Vec<TimelineRow> = app.tl.rows.clone();
    for row in &rows {
        let Some(tr) = current_seq.track(filmcraft_project::TrackId(row.track.0)) else { continue };
        if tr.locked {
            continue;
        }
        let row_vis = row.visible.intersect(clip_rect);
        if !row_vis.is_positive() {
            continue;
        }
        for it in &tr.items {
            let x0 = axis.x_of(it.start, row.lane_left);
            let x1 = axis.x_of(it.end(), row.lane_left);
            if x1 < row.lane_left || x0 > row_vis.max.x {
                continue;
            }
            let body = Rect::from_min_max(pos2(x0, row.rect.min.y), pos2(x1, row.rect.max.y));
            let Some((in_rect, out_rect)) = handle_rects(body, it.fades, it.duration) else { continue };
            for (fade_in, hrect, initial_fade) in [(true, in_rect, it.fades.fade_in), (false, out_rect, it.fades.fade_out)] {
                let vis_h = hrect.intersect(row_vis);
                if !vis_h.is_positive() {
                    continue;
                }
                handles.push(HandleHit { clip: it.id, fade_in, rect: vis_h, lane_left: row.lane_left, initial_fade, clip_duration: it.duration });
                let key = if fade_in { format!("timeline.clip.{}.fadeIn", it.id.0) } else { format!("timeline.clip.{}.fadeOut", it.id.0) };
                let label = if fade_in { tl!("Fade In Handle") } else { tl!("Fade Out Handle") };
                let node_id = ui.scope_id().with(("fade-handle", &key));
                ctx.accesskit_node_builder(node_id, |b| {
                    b.set_role(egui::accesskit::Role::Button);
                    b.set_author_id(key.clone());
                    b.set_label(label.to_owned());
                    b.set_bounds(egui::accesskit::Rect {
                        x0: f64::from(vis_h.min.x),
                        y0: f64::from(vis_h.min.y),
                        x1: f64::from(vis_h.max.x),
                        y1: f64::from(vis_h.max.y),
                    });
                    b.add_action(egui::accesskit::Action::Click);
                    b.add_action(egui::accesskit::Action::ShowContextMenu);
                });
                let access_open = ctx.input(|i| {
                    i.events.iter().any(|e| {
                        matches!(
                            e,
                            egui::Event::AccessKitActionRequest(r)
                                if r.target_node == node_id.accesskit_id()
                                    && matches!(r.action, egui::accesskit::Action::Click | egui::accesskit::Action::ShowContextMenu)
                        )
                    })
                });
                if access_open {
                    open_menu = Some((it.id, fade_in, vis_h));
                }
            }
        }
    }

    if let Some((clip, fade_in, anchor_rect)) = open_menu {
        let cur_fades = app.session.active_sequence().and_then(|q| q.find_item(clip)).map(|(_, it)| it.fades);
        if let Some(fades) = cur_fades {
            let edge = if fade_in { "in" } else { "out" };
            let cur_curve = if fade_in { fades.in_curve } else { fades.out_curve };
            let cur_dur = if fade_in { fades.fade_in } else { fades.fade_out };
            let mut open = true;
            let opener = ui.interact(anchor_rect, ui.scope_id().with(("fade-menu-opener", clip.0, fade_in)), egui::Sense::hover());
            let shown = Menu::context(tl!("Fade"), &opener).anchor(Anchor::Rect(anchor_rect)).open(Bind::bound(&mut open)).show(ui, |ui, _| {
                for (label, key, curve) in [
                    (tl!("Linear"), "linear", FadeCurve::Linear),
                    (tl!("Smooth"), "smooth", FadeCurve::Smooth),
                    (tl!("Equal Power"), "equalPower", FadeCurve::EqualPower),
                ] {
                    if MenuItem::new(label).automation_key(format!("timeline.fadeMenu.{key}")).check(cur_curve == curve).show(ui).ran
                        && let Err(e) = app.session.execute("clip.setFade", json!({"clip": clip.0, "edge": edge, "curve": curve.name()}))
                    {
                        app.ui.status = e.to_string();
                    }
                }
                if cur_dur > Tick::ZERO {
                    Divider::horizontal().show(ui);
                    if MenuItem::new(tl!("Remove Fade")).automation_key("timeline.fadeMenu.remove").show(ui).ran
                        && let Err(e) = app.session.execute("clip.setFade", json!({"clip": clip.0, "edge": edge, "duration": 0}))
                    {
                        app.ui.status = e.to_string();
                    }
                }
            });
            if shown.output.closed.is_some() || !open {
                open_menu = None;
            }
        } else {
            open_menu = None;
        }
    }

    if let Some(ptr) = ctx.pointer_hover_pos()
        && unlocked_selection
        && handles.iter().any(|h| h.rect.contains(ptr))
    {
        ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }

    let mut guard = plugin.lock();
    guard.handles = handles;
    guard.open_menu = open_menu;
    guard.last = Some((ctx.viewport_id(), ctx.cumulative_frame_nr(), ui.layer_id(), seq_id));
    guard.axis = Some(axis);
    guard.enabled = unlocked_selection;
}

/// Duration tooltip shown while dragging or hovering a clip-corner fade handle.
pub(super) fn active_tip(ctx: &egui::Context, seq: &Sequence) -> Option<String> {
    let plugin = ctx.plugin_or_default::<FadeHandles>();
    let guard = plugin.lock();
    if !guard.enabled {
        return None;
    }
    let (clip, fade_in) = if let Some(drag) = guard.drag {
        (drag.clip, drag.fade_in)
    } else if let Some(ptr) = guard.pointer
        && let Some(hit) = guard.handles.iter().find(|h| h.rect.contains(ptr))
    {
        (hit.clip, hit.fade_in)
    } else {
        return None;
    };
    let (_, it) = seq.find_item(clip)?;
    let dur = if fade_in { it.fades.fade_in } else { it.fades.fade_out };
    let label = if fade_in { tl!("Fade In") } else { tl!("Fade Out") };
    Some(format!("{label}: {:.2}s", dur.seconds()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeting_fade_handles_stay_disjoint_and_independently_targetable() {
        let body = Rect::from_min_max(pos2(100.0, 20.0), pos2(300.0, 60.0));
        let dur = Tick::from_seconds_f64(2.0);
        let half = Tick::from_seconds_f64(1.0);
        let fades = ClipFades { fade_in: half, fade_out: half, in_curve: FadeCurve::Linear, out_curve: FadeCurve::Linear };
        let (in_r, out_r) = handle_rects(body, fades, dur).expect("wide enough clip");
        assert!(in_r.max.x <= out_r.min.x, "in handle {in_r:?} and out handle {out_r:?} must not overlap");
        assert!(body.contains_rect(in_r) && body.contains_rect(out_r), "both handles stay inside clip");
    }
}
