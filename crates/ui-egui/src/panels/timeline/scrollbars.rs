use super::layout::{min_pps, timeline_extent};
use super::{Drag, FilmcraftApp, Rect, Sense, Stroke, Tokens, pos2, vec2};
use crate::widgets::ZoomThumbPart;

/// The narrowest the zoom scroll bar's thumb gets: room for its two handles and a part between
/// them to grab.
const MIN_THUMB_W: f32 = 34.0;

/// Where the zoom scroll bar's thumb is: (left edge, width, seconds of scroll per point of thumb
/// travel). The thumb is as wide as the share of the Timeline in view (never narrower than
/// [`MIN_THUMB_W`]) and its travel covers the whole scroll range, so it reaches both ends of the
/// bar and moves with the pointer when dragged.
fn zoom_thumb(bar: Rect, seq_seconds: f64, scroll: f64, pps: f64) -> (f32, f32, f64) {
    let vis = bar.width() as f64 / pps.max(1e-9);
    let total = timeline_extent(seq_seconds).max(vis);
    let w = ((vis / total) as f32 * bar.width()).clamp(MIN_THUMB_W.min(bar.width()), bar.width());
    let travel = (bar.width() - w).max(0.0);
    let range = (total - vis).max(0.0);
    let at = if range > 0.0 { (scroll / range).clamp(0.0, 1.0) as f32 * travel } else { 0.0 };
    (bar.min.x + at, w, if travel > 0.5 { range / travel as f64 } else { 0.0 })
}

/// Draw the zoom scroll bar: the thumb reflects the visible range, a press beside it centres the thumb under the pointer, and the thumb and track are
/// registered for automation.
pub(super) fn zoom_scrollbar(app: &mut FilmcraftApp, ui: &mut egui::Ui, bar: Rect, seq_seconds: f64, t: &Tokens) {
    let p = ui.painter();
    p.rect_filled(bar, bar.height() / 2.0, t.separator);
    let v = &mut app.ui.timeline;
    let vis = bar.width() as f64 / v.pps;
    let total = timeline_extent(seq_seconds).max(vis);
    let (left, w, per_point) = zoom_thumb(bar, seq_seconds, v.scroll, v.pps);
    let thumb = Rect::from_min_max(pos2(left, bar.min.y), pos2(left + w, bar.max.y));
    let hover = ui.rect_contains_pointer(thumb);
    p.rect_filled(thumb, thumb.height() / 2.0, if hover { t.scroll_thumb_hover } else { t.scroll_thumb });
    for x in [thumb.min.x + thumb.height() / 2.0, thumb.max.x - thumb.height() / 2.0] {
        p.circle_filled(pos2(x, thumb.center().y), 4.5, t.panel_bg);
        p.circle_stroke(pos2(x, thumb.center().y), 4.5, Stroke::new(1.5, t.icon_active));
    }
    app.auto.add("timeline.zoomBar", thumb, "zoom scroll bar");
    app.auto.add("timeline.zoomBar.track", bar, "zoom scroll bar track");
    let resp = ui.interact(bar, egui::Id::unique("tl-zoombar"), Sense::click_and_drag());
    let range = (total - vis).max(0.0);
    // a press beside the thumb brings the thumb's middle under the pointer (and a drag goes on
    // from there)
    let jump = |v: &mut crate::state::TimelineView, x: f32| {
        if per_point > 0.0 {
            v.target_scroll = ((x - bar.min.x - w / 2.0) as f64 * per_point).clamp(0.0, range);
            v.scroll = v.target_scroll;
        }
    };
    if resp.clicked()
        && let Some(pos) = resp.interact_pointer_pos().filter(|pos| !thumb.contains(*pos))
    {
        jump(&mut app.ui.timeline, pos.x);
    }
    // (a drag is known to be one only after the pointer has moved: what was grabbed is what was
    // under the pointer when the button went down)
    if resp.drag_started_by(egui::PointerButton::Primary)
        && let Some(pos) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
    {
        let part = ZoomThumbPart::at(thumb, pos);
        if part == ZoomThumbPart::Beside {
            jump(&mut app.ui.timeline, pos.x);
        }
        let mode = match part {
            ZoomThumbPart::Left => 1,
            ZoomThumbPart::Right => 2,
            ZoomThumbPart::Beside | ZoomThumbPart::Middle => 0,
        };
        app.tl.drag = Some(Drag::ZoomBar { grab: pos.x, start: app.ui.timeline.target_scroll, start_pps: app.ui.timeline.target_pps, mode });
    }
    if matches!(app.tl.drag, Some(Drag::ZoomBar { .. }))
        && crate::framework::escape_pressed(ui.ctx())
        && let Some(Drag::ZoomBar { start, start_pps, .. }) = app.tl.drag.take()
    {
        let v = &mut app.ui.timeline;
        v.target_scroll = start;
        v.scroll = start;
        v.target_pps = start_pps;
        v.pps = start_pps;
    }
    if let Some(Drag::ZoomBar { grab, start, mode, .. }) = app.tl.drag.clone()
        && resp.dragged()
    {
        let v = &mut app.ui.timeline;
        match mode {
            // the thumb's middle: scroll, the thumb staying under the pointer
            0 => {
                if let Some(pos) = resp.interact_pointer_pos() {
                    v.target_scroll = (start + (pos.x - grab) as f64 * per_point).clamp(0.0, range);
                    v.scroll = v.target_scroll;
                }
            }
            // a handle: zoom, the other end of the view staying where it is
            _ => {
                let dx = resp.drag_delta().x as f64 / bar.width().max(1.0) as f64 * total;
                let floor = min_pps(seq_seconds, bar.width());
                if mode == 1 {
                    let end = v.scroll + vis;
                    let ns = (v.scroll + dx).clamp(0.0, (end - 0.05).max(0.0));
                    v.pps = (bar.width() as f64 / (end - ns).max(0.05)).clamp(floor, 24_000.0);
                    v.scroll = ns;
                    v.target_scroll = ns;
                } else {
                    let ne = (v.scroll + vis + dx).max(v.scroll + 0.05);
                    v.pps = (bar.width() as f64 / (ne - v.scroll)).clamp(floor, 24_000.0);
                }
                v.target_pps = v.pps;
            }
        }
    }
    if resp.drag_stopped() {
        app.tl.drag = None;
    }
    crate::widgets::zoom_thumb_cursor(ui, &resp, thumb, matches!(app.tl.drag, Some(Drag::ZoomBar { mode: 1 | 2, .. })));
}

pub(super) fn vertical_scrollbar(ui: &mut egui::Ui, bar: Rect, value: &mut f32, max: f32, invert: bool, t: &Tokens, id: &str) {
    if max <= 0.5 || bar.height() < 20.0 {
        return;
    }
    let p = ui.painter();
    let frac_vis = bar.height() / (bar.height() + max);
    let h = (bar.height() * frac_vis).max(18.0);
    let pos = if invert { 1.0 - *value / max } else { *value / max };
    let y = bar.min.y + (bar.height() - h) * pos;
    let track = bar.shrink2(vec2(2.0, 0.0));
    let thumb = Rect::from_min_size(pos2(track.min.x, y), vec2(track.width(), h));
    p.rect_filled(track, track.width() / 2.0, t.separator);
    let hover = ui.rect_contains_pointer(thumb);
    p.rect_filled(thumb, thumb.width() / 2.0, if hover { t.scroll_thumb_hover } else { t.scroll_thumb });
    let resp = ui.interact(bar, egui::Id::unique(("tl-vs", id)), Sense::drag());
    if resp.dragged() {
        let d = resp.drag_delta().y / (bar.height() - h).max(1.0) * max;
        *value = (*value + if invert { -d } else { d }).clamp(0.0, max);
    }
}

/// Shift both video and audio track heights by `delta` px, preserving relative differences.
pub(super) fn scale_all_tracks_by(app: &mut FilmcraftApp, delta: f32) {
    let v = &mut app.ui.timeline;
    v.video_track_h = (v.video_track_h + delta).clamp(22.0, 220.0);
    v.audio_track_h = (v.audio_track_h + delta).clamp(22.0, 220.0);
}

/// Set both video and audio track heights uniformly to `height` px.
pub(super) fn set_all_track_heights(app: &mut FilmcraftApp, height: f32) {
    let h = height.clamp(22.0, 220.0);
    let v = &mut app.ui.timeline;
    v.video_track_h = h;
    v.audio_track_h = h;
}

/// Compact footer control in the bottom-left header gutter: `All  − [slider] +  =`
/// so users can smoothly resize all tracks together while keeping per-edge dragging intact.
pub(super) fn all_tracks_height_bar(app: &mut FilmcraftApp, ui: &mut egui::Ui, bar: Rect, t: &Tokens) {
    if bar.width() < 110.0 || bar.height() < 10.0 {
        return;
    }
    let cy = bar.center().y;
    let btn_h = (bar.height() - 2.0).clamp(11.0, 14.0);
    let mut x = bar.min.x + 2.0;

    let label_r = Rect::from_min_size(pos2(x, cy - btn_h * 0.5), vec2(22.0, btn_h));
    ui.painter().text(label_r.left_center(), egui::Align2::LEFT_CENTER, "All", Tokens::ui(10.0), t.text_dim);
    x += 23.0;

    let paint_btn = |ui: &mut egui::Ui, r: Rect, id_salt: &str, glyph: &str, tip: &str| -> bool {
        let resp = ui.interact(r, ui.make_persistent_id(id_salt), Sense::click()).on_hover_text(tip);
        let fill = if resp.hovered() { t.hover } else { t.separator };
        ui.painter().rect_filled(r, 2.0, fill);
        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, glyph, Tokens::ui(10.5), t.text);
        resp.clicked()
    };

    let minus_r = Rect::from_min_size(pos2(x, cy - btn_h * 0.5), vec2(15.0, btn_h));
    app.auto.add("timeline.trackHeight.minus", minus_r, "Shrink all tracks");
    if paint_btn(ui, minus_r, "tl-th-minus", "−", "Shrink all tracks") {
        scale_all_tracks_by(app, -8.0);
    }
    x += 18.0;

    let eq_w = 18.0;
    let plus_w = 15.0;
    let slider_w = (bar.max.x - x - plus_w - eq_w - 8.0).max(32.0);
    let slider_r = Rect::from_min_size(pos2(x, cy - btn_h * 0.5), vec2(slider_w, btn_h));
    let (min_h, max_h) = (22.0_f32, 160.0_f32);
    let cur_avg = ((app.ui.timeline.video_track_h + app.ui.timeline.audio_track_h) * 0.5).clamp(min_h, max_h);
    let frac = ((cur_avg - min_h) / (max_h - min_h)).clamp(0.0, 1.0);
    let rail = Rect::from_center_size(slider_r.center(), vec2(slider_w, 3.0));
    ui.painter().rect_filled(rail, 1.5, t.separator);
    let filled = Rect::from_min_max(rail.min, pos2(rail.min.x + rail.width() * frac, rail.max.y));
    ui.painter().rect_filled(filled, 1.5, egui::Color32::from_rgb(0xfb, 0xbf, 0x24));
    let knob_x = rail.min.x + rail.width() * frac;
    let sresp = ui
        .interact(slider_r, ui.make_persistent_id("tl-th-slider"), Sense::click_and_drag())
        .on_hover_text("Drag to resize all tracks together (Shift+Drag on any track edge also scales all)");
    let knob_col = if sresp.hovered() || sresp.dragged() { egui::Color32::from_rgb(0xfb, 0xbf, 0x24) } else { t.text };
    ui.painter().circle_filled(pos2(knob_x, cy), 4.5, knob_col);
    ui.painter().circle_stroke(pos2(knob_x, cy), 4.5, Stroke::new(1.0, egui::Color32::from_rgb(18, 18, 20)));
    app.auto.add("timeline.trackHeight.slider", slider_r, "All tracks height");
    if (sresp.clicked() || sresp.dragged())
        && let Some(pos) = sresp.interact_pointer_pos()
    {
        let u = ((pos.x - rail.min.x) / rail.width().max(1.0)).clamp(0.0, 1.0);
        set_all_track_heights(app, min_h + u * (max_h - min_h));
    }
    x += slider_w + 3.0;

    let plus_r = Rect::from_min_size(pos2(x, cy - btn_h * 0.5), vec2(plus_w, btn_h));
    app.auto.add("timeline.trackHeight.plus", plus_r, "Grow all tracks");
    if paint_btn(ui, plus_r, "tl-th-plus", "+", "Grow all tracks") {
        scale_all_tracks_by(app, 8.0);
    }
    x += plus_w + 3.0;

    let eq_r = Rect::from_min_size(pos2(x, cy - btn_h * 0.5), vec2(eq_w, btn_h));
    app.auto.add("timeline.trackHeight.equalize", eq_r, "Equalize all track heights");
    if paint_btn(ui, eq_r, "tl-th-eq", "=", "Equalize all track heights") {
        let target = ((app.ui.timeline.video_track_h + app.ui.timeline.audio_track_h) * 0.5).clamp(22.0, 220.0);
        set_all_track_heights(app, target);
    }
}
