//! Attaches FilmCraft's zoom bar and track-height sliders to the framework Timeline: their bands are reserved around
//! the widget's rect, the shown view is clamped to the zoom limits, and the sliders' Controls actions (wheel, zoom
//! keys, track-height keys) are applied to the app's view each pass.

use super::scrollbars::{self, Tokens, geometry};
use super::{FilmcraftApp, Rect, pos2};
use craft::timeline::ui::TimelineRow;
use filmcraft_project::Sequence;

/// The height of the toolbar and the ruler above the track panes, as the old Timeline laid them out.
const TOP_H: f32 = 60.0;
/// The gap the widget leaves between its video and audio panes, and the Mix row under the audio pane.
const PANE_DIVIDER_H: f32 = 4.0;
const PANE_MASTER_H: f32 = 27.0;
/// The thickness of the widget's own bars, which sit past the clip.
pub(super) const WIDGET_BAR: f32 = 17.0;

/// The rects the sliders leave and take around the widget.
#[derive(Clone, Copy)]
pub(super) struct Bands {
    /// The whole Timeline panel.
    pub full: Rect,
    /// What the widget gets: the panel less the bar's band and the side column.
    pub widget: Rect,
    pub place: scrollbars::TimelineScrollbarPlacement,
}

/// Reserve the bands: the zoom bar's at the bottom (or the top with Alternate Slider Position), the track sliders'
/// column at the right (or the left).
pub(super) fn bands(app: &FilmcraftApp, full: Rect) -> Bands {
    let place = scrollbars::timeline_scrollbar_placement(app);
    let (left, right) = if place.side_left { (place.side_off, 0.0) } else { (0.0, place.side_off) };
    let widget = Rect::from_min_max(pos2(full.min.x + left, full.min.y + place.top_off), pos2(full.max.x - right, full.max.y - place.bottom_off));
    Bands { full, widget, place }
}

/// The popups and dialogs of the sliders, which show even while a slider is hidden, and the animations that run
/// before the widget is drawn.
pub(super) fn before(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    scrollbars::reconcile_track_slider_settings(app);
    // the Hide Slider window: a dialog of its own, shown even after the bar itself is gone
    scrollbars::zoombar_hide_dialog(app, &ctx);
    // and the sliders' settings, reachable from the Timeline's own menu while they are hidden
    scrollbars::zoombar_settings_popup(app, ui);
    scrollbars::track_slider_settings_popup(app, ui);
}

/// Keep the zoom targets within the limits of the width the widget showed last, and run the track sliders' animation.
pub(super) fn limits(app: &mut FilmcraftApp, ctx: &egui::Context, seq: &Sequence) {
    let width = app.last_timeline_width;
    geometry::clamp_zoom_to_width(&mut app.ui.timeline, seq.duration().seconds(), width, app.session.state.timeline_ui.max_zoom_secs());
    scrollbars::animate_track_sliders(app, ctx);
}

/// The track panes as the sliders need them, read from the widget's shown rows and the panel's geometry.
struct Panes {
    video: Rect,
    audio: Rect,
    tracks: Rect,
    split_y: f32,
    content: Rect,
}

fn panes(app: &FilmcraftApp, bands: &Bands, rows: &[TimelineRow], seq: &Sequence) -> Panes {
    use craft::timeline::TrackKind;
    let tv = &app.ui.timeline;
    let widget = bands.widget;
    let left = rows.first().map_or(widget.min.x + tv.header_w, |row| row.lane_left);
    let top = widget.min.y + TOP_H;
    let bottom = widget.max.y - PANE_MASTER_H;
    // The audio pane starts where its first track would with no scroll; the video pane ends a divider above it. With
    // no audio track shown, the video pane's first track ends where the video pane does.
    let first = |kind: TrackKind, index: usize| {
        let track = |id: filmcraft_project::TrackId| rows.iter().find(|row| row.track.0 == id.0);
        match kind {
            TrackKind::Video => seq.video_tracks.get(index).and_then(|t| track(t.id)),
            _ => seq.audio_tracks.get(index).and_then(|t| track(t.id)),
        }
    };
    let split_y = match (first(TrackKind::Audio, 0), first(TrackKind::Video, 0)) {
        (Some(audio), _) => audio.rect.min.y + tv.a_scroll - PANE_DIVIDER_H,
        (None, Some(video)) => video.rect.max.y - tv.v_scroll,
        (None, None) => app.tl.layout.as_ref().map_or(top + (bottom - top - PANE_DIVIDER_H).max(0.0) * tv.split, |l| l.split_y),
    };
    let tracks = Rect::from_min_max(pos2(left, top), widget.max);
    let video = Rect::from_min_max(pos2(widget.min.x, top), pos2(widget.max.x, split_y));
    let audio = Rect::from_min_max(pos2(widget.min.x, split_y + PANE_DIVIDER_H), pos2(widget.max.x, bottom));
    Panes { video, audio, tracks, split_y, content: Rect::from_min_max(pos2(left, top), pos2(widget.max.x, widget.max.y)) }
}

/// Draw the bar and the side sliders over their bands and apply what their Controls bindings asked for.
pub(super) fn after(app: &mut FilmcraftApp, ui: &mut egui::Ui, bands: &Bands, seq: &Sequence, rows: &[TimelineRow]) {
    let ctx = ui.ctx().clone();
    let tokens = Tokens::for_dark(app.ui.dark);
    let (nv, na) = (seq.video_tracks.len(), seq.audio_tracks.len());
    let panes = panes(app, bands, rows, seq);
    app.tl.layout = Some(super::Layout {
        content: panes.content,
        ruler: Rect::from_min_max(pos2(panes.content.min.x, bands.widget.min.y + TOP_H - 24.0), pos2(panes.content.max.x, panes.content.min.y)),
        rows: rows
            .iter()
            .filter_map(|row| {
                let track = filmcraft_project::TrackId(row.track.0);
                let (kind, index) = if let Some(i) = seq.video_tracks.iter().position(|t| t.id == track) {
                    (filmcraft_project::TrackKind::Video, i)
                } else {
                    (filmcraft_project::TrackKind::Audio, seq.audio_tracks.iter().position(|t| t.id == track)?)
                };
                Some(super::LayoutRow { track, kind, index, rect: row.rect })
            })
            .collect(),
        pps: app.ui.timeline.target_pps,
        scroll: app.ui.timeline.target_scroll,
        split_y: panes.split_y,
        audio_top: panes.audio.min.y,
        audio_bottom: panes.audio.max.y,
        v_scroll: app.ui.timeline.v_scroll,
        a_scroll: app.ui.timeline.a_scroll,
    });
    header_resize(app, ui, seq, &panes, rows);
    let min_v = scrollbars::track_min_height(panes.video.height(), nv as f32 + 1.0 / 3.0);
    let min_a = scrollbars::track_min_height(panes.audio.height(), na as f32 + 1.0 / 3.0);
    app.ui.timeline.video_track_h = app.ui.timeline.video_track_h.max(min_v);
    app.ui.timeline.audio_track_h = app.ui.timeline.audio_track_h.max(min_a);
    let Bands { full, place, .. } = *bands;
    // The widget's own bars lie under the sliders, past its clip; whatever cursor it asks for there is not the sliders'.
    if ctx.pointer_hover_pos().is_some_and(|p| full.contains(p) && !bands.widget.contains(p)) {
        scrollbars::slider_cursor(&ctx, egui::CursorIcon::Default);
    }

    // the zoom bar is not even called while hidden: nothing of it may run
    app.tl.zoombar_point_cursor = false;
    if !place.bar_hidden {
        let bar = if place.bar_top {
            Rect::from_min_max(pos2(full.min.x + 7.0, full.min.y + 2.0), pos2(full.max.x - 7.0, full.min.y + scrollbars::SCROLLBAR_H - 2.0))
        } else {
            Rect::from_min_max(pos2(full.min.x + 7.0, full.max.y - scrollbars::SCROLLBAR_H + 2.0), pos2(full.max.x - 7.0, full.max.y - 2.0))
        };
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("timeline-zoom-slider-rect"), bar));
        let frame_seconds = seq.settings.frame_rate.frame_duration().seconds();
        scrollbars::draw_zoom_scrollbar(app, ui, bar, panes.content.width(), seq, frame_seconds, &tokens);
    }
    if let Some(dy) = ui.data_mut(|d| d.remove_temp::<f32>(egui::Id::unique("timeline-control-tracks-dy"))) {
        scrollbars::resize_track_heights_from_control(
            app,
            &ctx,
            scrollbars::TrackHeightControlLayout {
                video_area: panes.video,
                audio_area: panes.audio,
                split_y: panes.split_y,
                video_slots: nv as f32 + 1.0 / 3.0,
                audio_slots: na as f32 + 1.0 / 3.0,
                bar_top: place.bar_top,
            },
            dy,
        );
    }
    if let Some(slot) = ctx.data_mut(|d| d.remove_temp::<usize>(egui::Id::unique("tl-controls-zoom-extra-action"))) {
        controls_action(app, &ctx, seq, &panes, slot, (min_v, min_a));
    }
    scrollbars::draw_track_sliders(
        app,
        ui,
        scrollbars::TrackSliderLayout {
            rect: full,
            video_area: panes.video,
            audio_area: panes.audio,
            tracks_area: panes.tracks,
            split_y: panes.split_y,
            nv,
            na,
            min_v,
            min_a,
            bar_top: place.bar_top,
            side_left: place.side_left,
            tracks_hidden: place.tracks_hidden,
        },
        &tokens,
    );
    scrollbars::promote_slider_dialogs(app, &ctx);
    if app.tl.zoombar_cursor_lock.is_some() && (app.tl.track_slider_dragging || matches!(app.tl.drag, Some(super::Drag::ZoomBar { .. }))) {
        scrollbars::hide_slider_cursor(&ctx);
    } else if app.tl.zoombar_cursor_lock.is_none() {
        // An edge drag that moves shows the resize cursor; the circles otherwise keep the normal arrow.
        if app.tl.zoombar_resize_cursor {
            scrollbars::slider_cursor(&ctx, egui::CursorIcon::ResizeHorizontal);
        }
    }
}

/// A zoom or track action a Controls binding asked for (`tl-controls-zoom-extra-action`'s slot).
fn controls_action(app: &mut FilmcraftApp, ctx: &egui::Context, seq: &Sequence, panes: &Panes, slot: usize, (min_v, min_a): (f32, f32)) {
    let view_w = panes.content.width();
    let (nv, na) = (seq.video_tracks.len(), seq.audio_tracks.len());
    let max_zoom = app.session.state.timeline_ui.max_zoom_secs();
    let wheel_delta = ctx.data_mut(|d| d.remove_temp::<f32>(egui::Id::unique("timeline-controls-wheel-delta"))).unwrap_or(0.0);
    match slot {
        4 => {
            let p = ctx.pointer_hover_pos().unwrap_or(panes.content.center());
            let video = p.y < panes.split_y;
            let (height, scroll, window, slots) = if video {
                (&mut app.ui.timeline.video_track_h, &mut app.ui.timeline.v_scroll, panes.video.height(), nv as f32 + 1.0 / 3.0)
            } else {
                (&mut app.ui.timeline.audio_track_h, &mut app.ui.timeline.a_scroll, panes.audio.height(), na as f32 + 1.0 / 3.0)
            };
            let min = scrollbars::track_min_height(window, slots);
            let max = 220.0f32.max(min * 2.0);
            let factor = (wheel_delta / 600.0).clamp(-0.3, 0.3);
            if factor != 0.0 {
                let old_max = (slots * *height - window).max(0.0);
                let fraction = if old_max > 0.0 { (*scroll / old_max).clamp(0.0, 1.0) } else { 0.0 };
                *height = (*height * (1.0 + factor)).clamp(min, max);
                let new_max = (slots * *height - window).max(0.0);
                *scroll = fraction * new_max;
            }
        }
        5 => {
            if wheel_delta != 0.0 {
                let sign = if app.session.state.timeline_ui.inverted_controls { 1.0 } else { -1.0 };
                let v = &mut app.ui.timeline;
                v.target_scroll = (v.target_scroll + sign * f64::from(wheel_delta * 10.0) / v.target_pps.max(1e-6)).max(0.0);
                v.scroll = v.target_scroll;
            }
        }
        6 => {
            if wheel_delta != 0.0 {
                if ctx.pointer_hover_pos().is_some_and(|p| p.y < panes.split_y) {
                    app.ui.timeline.v_scroll += wheel_delta;
                } else {
                    app.ui.timeline.a_scroll -= wheel_delta;
                }
            }
        }
        7 => {
            if wheel_delta != 0.0 {
                let p = ctx.pointer_hover_pos().unwrap_or(panes.content.center());
                let anchor = app.ui.timeline.target_scroll + f64::from(p.x - panes.content.min.x) / app.ui.timeline.target_pps.max(1e-6);
                let factor = (1.0 + f64::from(wheel_delta) * 0.01).clamp(0.5, 2.0);
                geometry::zoom_about(&mut app.ui.timeline, factor, anchor, view_w, max_zoom);
            }
        }
        8..=10 => {
            let factor = if slot == 10 { 1.0 / 1.6 } else { 1.6 };
            let centering = app.session.state.timeline_ui.playhead_centering;
            let ph = app.session.playhead().seconds();
            let v = &app.ui.timeline;
            let anchor = if centering { ph } else { v.target_scroll + f64::from(view_w) / (2.0 * v.target_pps.max(1e-6)) };
            let was_visible = ph >= v.scroll && ph <= v.scroll + f64::from(view_w) / v.pps.max(1e-6);
            if centering {
                let v = &mut app.ui.timeline;
                v.scroll = (ph - f64::from(view_w) / (2.0 * v.pps.max(1e-6))).max(0.0);
                v.target_scroll = v.scroll;
            }
            app.tl.zoom_anchor = Some((anchor, panes.content.center().x));
            geometry::zoom_about(&mut app.ui.timeline, factor, anchor, view_w, max_zoom);
            if centering {
                let v = &mut app.ui.timeline;
                v.target_scroll = (ph - f64::from(view_w) / (2.0 * v.target_pps.max(1e-6))).max(0.0);
                if !was_visible {
                    v.pps = v.target_pps;
                    v.scroll = v.target_scroll;
                }
            }
        }
        11 | 12 => {
            app.tl.zoom_anchor = None;
            let duration = geometry::timeline_extent(seq.duration().seconds());
            let v = &mut app.ui.timeline;
            v.target_pps = (f64::from(view_w.max(1.0)) / duration.max(1e-9)).min(geometry::max_pps(view_w, max_zoom));
            v.target_scroll = 0.0;
        }
        13 => app.ui.tool = crate::state::Tool::Zoom,
        14 => {
            let v = &mut app.ui.timeline;
            v.video_track_h = v.video_track_h.max(min_v * 1.5).max(120.0);
            v.audio_track_h = v.audio_track_h.max(min_a * 1.5).max(120.0);
        }
        15 => {
            let v = &mut app.ui.timeline;
            (v.video_track_h, v.audio_track_h) = (min_v, min_a);
            (v.v_scroll, v.a_scroll) = (0.0, 0.0);
        }
        16 => app.ui.timeline.audio_track_h = (app.ui.timeline.audio_track_h * 1.25).clamp(min_a, 10000.0),
        17 => app.ui.timeline.audio_track_h = (app.ui.timeline.audio_track_h / 1.25).clamp(min_a, 10000.0),
        _ => {}
    }
}

/// The hit zones that resize a pane's tracks from a header: each row's bottom edge, the top of the highest video row
/// and the outer bottom of the last audio row. Each stays within its pane, so none takes input from the A/V divider.
fn header_resize(app: &mut FilmcraftApp, ui: &mut egui::Ui, seq: &Sequence, panes: &Panes, rows: &[TimelineRow]) {
    use egui::Sense;
    let (nv, na) = (seq.video_tracks.len(), seq.audio_tracks.len());
    for row in rows {
        let Some(label) = super::model::track_label(seq, filmcraft_project::TrackId(row.track.0)) else { continue };
        let video = label.starts_with('V');
        let index: usize = label[1..].parse().unwrap_or(1) - 1;
        let pane = if video { panes.video } else { panes.audio };
        let header = Rect::from_min_max(row.rect.min, pos2(row.lane_left, row.rect.max.y));
        let header_column = Rect::from_min_max(pos2(header.min.x, pane.min.y), pos2(header.max.x, pane.max.y));
        let last_audio = !video && index + 1 == na;
        let bottom = Rect::from_min_max(pos2(header.min.x, header.max.y - 4.0), pos2(header.max.x, header.max.y + 2.0));
        let visible = Rect::from_min_max(pos2(header.min.x, row.visible.min.y), pos2(header.max.x, row.visible.max.y));
        let top = (video && index + 1 == nv).then(|| {
            ("resizeTop", Rect::from_min_max(pos2(header.min.x, header.min.y - 2.0), pos2(header.max.x, header.min.y + 3.0)).intersect(header_column))
        });
        for (name, edge) in std::iter::once(("resize", bottom.intersect(if last_audio { header_column } else { visible }))).chain(top) {
            if edge.height() <= 0.0 {
                continue;
            }
            let resize = ui.interact(edge, egui::Id::unique(("header-resize", name, row.track.0)), Sense::click_and_drag());
            app.auto.add(&format!("timeline.track.{label}.{name}"), edge, "Track height");
            let (height_now, window, slots) = if video {
                (app.ui.timeline.video_track_h, panes.video.height(), nv as f32 + 1.0 / 3.0)
            } else {
                (app.ui.timeline.audio_track_h, panes.audio.height(), na as f32 + 1.0 / 3.0)
            };
            let min_height = scrollbars::track_min_height(window, slots);
            if resize.ctx.has_accesskit_node(resize.id) {
                resize.ctx.accesskit_node_builder(resize.id, |node| {
                    node.set_role(egui::accesskit::Role::Slider);
                    node.set_label(tl!("Track height"));
                    node.set_numeric_value(f64::from(height_now));
                    node.set_min_numeric_value(f64::from(min_height));
                    node.set_max_numeric_value(f64::from(220.0f32.max(min_height * 2.0)));
                });
            }
            if resize.hovered() || resize.dragged() {
                scrollbars::slider_cursor(ui.ctx(), egui::CursorIcon::ResizeVertical);
            }
            if resize.clicked() || resize.drag_started() {
                resize.request_focus();
            }
            let keyboard = if resize.has_focus() {
                ui.input(|input| f32::from(i8::from(input.key_pressed(egui::Key::ArrowDown)) - i8::from(input.key_pressed(egui::Key::ArrowUp))))
            } else {
                0.0
            };
            if resize.dragged() || keyboard != 0.0 {
                let delta = if resize.dragged() { resize.drag_delta().y } else { keyboard };
                let dy = if video { delta } else { -delta };
                let tv = &mut app.ui.timeline;
                let (height, scroll) = if video { (&mut tv.video_track_h, &mut tv.v_scroll) } else { (&mut tv.audio_track_h, &mut tv.a_scroll) };
                scrollbars::resize_tracks_from_timeline(height, scroll, window, slots, (window - 8.0).max(1.0), dy);
                app.tl.track_anim = None;
            }
        }
    }
}
