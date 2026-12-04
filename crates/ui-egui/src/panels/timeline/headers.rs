use super::layout::Row;
use super::menus::{run_track_menu, track_column_menu, track_header_popup};
use super::{
    Align2, Color32, CursorIcon, FilmcraftApp, Icon, MASTER_H, Rect, Sense, Sequence, Stroke, StrokeKind, TRACK_HEADER_TINT, Tokens, TrackKind, Value, json,
    label_color, pos2, vec2,
};

/// A Premiere track-header button (patch / target): highlight-blue fill when on, full track height.
struct PatchButton<'a> {
    rect: Rect,
    clip: Rect,
    label: &'a str,
    active: bool,
    show_inactive: bool,
    id: egui::Id,
    tokens: &'a Tokens,
}

fn patch_button(ui: &mut egui::Ui, button: PatchButton<'_>) -> egui::Response {
    let PatchButton { rect: r, clip, label, active: on, show_inactive: show_off, id, tokens: t } = button;
    let resp = ui.interact(r.intersect(clip), id, Sense::click());
    let p = ui.painter().with_clip_rect(clip);
    if on {
        p.rect_filled(r, 2.0, t.track_target);
        p.text(r.center(), Align2::CENTER_CENTER, label, Tokens::semibold(10.0), Color32::from_rgb(0xeb, 0xeb, 0xeb));
    } else if show_off {
        if resp.hovered() {
            p.rect_filled(r, 2.0, t.hover);
        }
        p.text(r.center(), Align2::CENTER_CENTER, label, Tokens::semibold(10.0), t.text_dim);
    } else if resp.hovered() {
        p.rect_stroke(r, 2.0, Stroke::new(1.0, t.separator), StrokeKind::Inside);
    }
    resp
}

/// Draw only the visible track headers, including colour label, targeting, lock and header controls clipped to each row.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_headers(app: &mut FilmcraftApp, ui: &mut egui::Ui, seq: &Sequence, rows: &[Row], rect: Rect, vclip: Rect, aclip: Rect, t: &Tokens) {
    let hw = app.ui.timeline.header_w;
    let tg = app.session.targeting();
    let mut actions: Vec<(String, Value)> = Vec::new();
    let mut vo_action = None;
    // a command picked in a track header's menu, run after the headers are drawn
    let mut header_menu: Option<(String, Value)> = None;
    // right-click on the empty part of the header column (above the top video track, below the last
    // audio track) offers the dialogs; each track's header, added after it, keeps its own menu
    let column = Rect::from_min_max(pos2(rect.min.x, vclip.min.y), pos2(rect.min.x + hw, aclip.max.y));
    let column_resp = ui.interact(column, egui::Id::unique("hdr-column-menu"), Sense::click());
    column_resp.context_menu(|ui| track_column_menu(app, ui, &mut header_menu));
    for r in rows {
        let Some(tr) = seq.track(r.track) else { continue };
        let clip_rect = if r.kind == TrackKind::Video { vclip } else { aclip };
        let hrect = Rect::from_min_max(pos2(rect.min.x, r.rect.min.y), pos2(rect.min.x + hw, r.rect.max.y));
        let visible = hrect.intersect(clip_rect);
        if visible.height() <= 0.0 {
            continue;
        }
        let p = ui.painter().with_clip_rect(visible);
        p.rect_filled(hrect, 0.0, t.tl_header_bg);
        let label = format!("{}{}", if r.kind == TrackKind::Video { "V" } else { "A" }, r.index + 1);
        // right-click anywhere on the header: add or delete tracks, here or through the dialogs of
        // Sequence ▸ Add Tracks… / Delete Tracks… (#1117). Added before the colour strip and the
        // buttons so they win where they overlap; a right-click on one still opens the menu, since it
        // takes only the click. Automation ids `timeline.track.<V1|A1…>.menu.<item>`.
        track_header_popup(app, ui, visible, &label, r.track, r.kind == TrackKind::Video, &mut header_menu);
        // 0. colour label (#1186): a tint over the header, and the strip at its left edge, which
        // opens the colour menu
        let strip = Rect::from_min_max(hrect.min, pos2(hrect.min.x + 9.0, hrect.max.y));
        if let Some(l) = tr.label {
            let c = label_color(app, l);
            p.rect_filled(hrect, 0.0, c.gamma_multiply(TRACK_HEADER_TINT));
            p.rect_filled(Rect::from_min_max(strip.min, pos2(strip.min.x + 5.0, strip.max.y)), 0.0, c);
        }
        let cresp = ui.interact(strip.intersect(visible), egui::Id::unique(("trackColor", r.track.0)), Sense::click()).on_hover_text(tl!("Track Color"));
        app.auto.add(&format!("timeline.track.{}{}.color", if r.kind == TrackKind::Video { "V" } else { "A" }, r.index + 1), strip, "Track Color");
        if cresp.hovered() && tr.label.is_none() {
            p.rect_filled(Rect::from_min_max(strip.min, pos2(strip.min.x + 5.0, strip.max.y)), 0.0, t.hover);
        }
        egui::Popup::menu(&cresp).show(|ui| {
            let prefix = format!("timeline.track.{}{}.color", if r.kind == TrackKind::Video { "V" } else { "A" }, r.index + 1);
            let none = ui.selectable_label(tr.label.is_none(), tl!("None"));
            app.auto.add(&format!("{prefix}.None"), none.rect, "None");
            if none.clicked() {
                actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "label": ""})));
                ui.close();
            }
            // the user's label names and colours, as in Edit ▸ Label
            let labels = app.session.prefs.labels.clone();
            for l in filmcraft_project::Label::ALL {
                if crate::menus::label_choice(ui, &mut app.auto, &labels, l, &prefix).clicked() {
                    actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "label": l.name()})));
                    ui.close();
                }
            }
        });
        p.line_segment([pos2(hrect.min.x, hrect.max.y - 0.5), pos2(hrect.max.x, hrect.max.y - 0.5)], Stroke::new(1.0, t.separator));
        if r.kind == TrackKind::Video && r.index + 1 == seq.video_tracks.len() {
            p.line_segment([pos2(hrect.min.x, hrect.min.y + 0.5), pos2(hrect.max.x, hrect.min.y + 0.5)], Stroke::new(1.0, t.separator));
        }
        let btn_rect = |x0: f32| Rect::from_min_max(pos2(hrect.min.x + x0, hrect.min.y + 1.0), pos2(hrect.min.x + x0 + 24.0, hrect.max.y - 2.0));
        // 1. source patch (absent when unpatched)
        let patched = if r.kind == TrackKind::Video { tg.video_dest == Some(r.track) } else { tg.audio_dest == Some(r.track) };
        let pr = btn_rect(13.0);
        app.auto.add(&format!("timeline.track.{label}.sourcePatch"), pr, "Source patch");
        if patch_button(
            ui,
            PatchButton {
                rect: pr,
                clip: visible,
                label: &label,
                active: patched,
                show_inactive: false,
                id: egui::Id::unique(("patch", r.track.0)),
                tokens: t,
            },
        )
        .clicked()
        {
            actions.push(("timeline.setTargeting".into(), json!({"track": r.track.0, "sourcePatch": !patched})));
        }
        // 2. track lock
        let small = |x: f32, y: f32| Rect::from_center_size(pos2(hrect.min.x + x, y), vec2(18.0, 18.0));
        let lock_r = small(49.0, hrect.center().y);
        let lresp = crate::widgets::icon_toggle(
            ui,
            lock_r.intersect(visible),
            if tr.locked { Icon::Lock } else { Icon::Unlock },
            true,
            t,
            egui::Id::unique(("locked", r.track.0)),
            Some(if tr.locked { t.icon_active } else { t.text_dim }),
        );
        app.auto.add(&format!("timeline.track.{label}.locked"), lock_r, "Toggle Track Lock");
        if lresp.clicked() {
            actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "locked": !tr.locked})));
        }
        if tr.locked {
            // diagonal hatch over locked lanes is drawn by the lane painter; here a subtle tint
            p.rect_filled(Rect::from_min_max(pos2(hrect.max.x - 4.0, hrect.min.y), hrect.max), 0.0, t.pressed);
        }
        // 3. target
        let targeted = tg.targeted.contains(&r.track);
        let trr = btn_rect(61.0);
        app.auto.add(&format!("timeline.track.{label}.target"), trr, "Toggle track targeting");
        if patch_button(
            ui,
            PatchButton {
                rect: trr,
                clip: visible,
                label: &label,
                active: targeted,
                show_inactive: true,
                id: egui::Id::unique(("target", r.track.0)),
                tokens: t,
            },
        )
        .clicked()
        {
            actions.push(("timeline.setTargeting".into(), json!({"track": r.track.0, "targeted": !targeted})));
        }
        // 4. upper line icons
        header_line_buttons(app, ui, seq, r, tr, visible, hrect, &label, t, &mut actions, &mut vo_action);
        // 5. name on the lower line (or inline when short) + compact keyframe controls on right
        if hrect.height() >= 40.0 {
            let name_max_x = (hrect.max.x - 68.0).max(hrect.min.x + 96.0);
            let name_clip = p.with_clip_rect(Rect::from_min_max(pos2(hrect.min.x + 92.0, hrect.min.y), pos2(name_max_x, hrect.max.y)).intersect(visible));
            name_clip.text(pos2(hrect.min.x + 94.0, hrect.min.y + 34.0), Align2::LEFT_CENTER, &tr.name, Tokens::ui(11.0), t.text_dim);
            header_clip_keyframe_controls(app, ui, r, tr, visible, hrect, &label, t);
        }
        header_resize_edges(app, ui, seq, r, visible, hrect, clip_rect, &label);
        let body_max_x = if hrect.height() >= 40.0 { (hrect.max.x - 68.0).max(hrect.min.x + 92.0) } else { hrect.max.x };
        let resp = ui.interact(
            Rect::from_min_max(pos2(hrect.min.x + 90.0, hrect.min.y + 26.0), pos2(body_max_x, hrect.max.y)).intersect(visible),
            egui::Id::unique(("hdr", r.track.0)),
            Sense::click(),
        );
        if resp.double_clicked() {
            let h = if r.kind == TrackKind::Video { &mut app.ui.timeline.video_track_h } else { &mut app.ui.timeline.audio_track_h };
            *h = if *h < 50.0 { 64.0 } else { 30.0 };
        }
    }
    // column separator
    ui.painter().line_segment([pos2(rect.min.x + hw - 0.5, vclip.min.y), pos2(rect.min.x + hw - 0.5, aclip.max.y + MASTER_H)], Stroke::new(1.0, t.separator));
    for (cmd, params) in actions {
        if let Err(e) = app.session.execute(&cmd, params) {
            app.ui.status = e.to_string();
        }
    }
    run_track_menu(app, ui, header_menu);
    if let Some(a) = vo_action {
        crate::panels::voiceover::run(app, &ui.ctx().clone(), a);
    }
}

/// Drag a track header's bottom edge (or outer edge of the top video / last audio track) to resize
/// its half of the timeline; hold Shift to scale both video and audio track heights together.
#[allow(clippy::too_many_arguments)]
fn header_resize_edges(app: &mut FilmcraftApp, ui: &mut egui::Ui, seq: &Sequence, r: &Row, visible: Rect, hrect: Rect, clip_rect: Rect, label: &str) {
    let header_column = Rect::from_min_max(pos2(hrect.min.x, clip_rect.min.y), pos2(hrect.max.x, clip_rect.max.y));
    let last_audio = r.kind == TrackKind::Audio && r.index + 1 == seq.audio_tracks.len();
    let bottom = Rect::from_min_max(pos2(hrect.min.x, hrect.max.y - 3.0), pos2(hrect.max.x, hrect.max.y + 2.0));
    let top = (r.kind == TrackKind::Video && r.index + 1 == seq.video_tracks.len())
        .then(|| ("resizeTop", Rect::from_min_max(pos2(hrect.min.x, hrect.min.y - 2.0), pos2(hrect.max.x, hrect.min.y + 3.0)).intersect(header_column)));
    for (name, edge) in std::iter::once(("resize", bottom.intersect(if last_audio { header_column } else { visible }))).chain(top) {
        if edge.height() <= 0.0 {
            continue;
        }
        app.auto.add(&format!("timeline.track.{label}.{name}"), edge, "Drag to change the track height");
        let eresp = ui.interact(edge, egui::Id::unique(("trackh", name, r.track.0)), Sense::drag());
        if eresp.hovered() || eresp.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
        }
        if eresp.dragged() {
            let d = eresp.drag_delta().y * if r.kind == TrackKind::Video { -1.0 } else { 1.0 };
            if ui.input(|i| i.modifiers.shift) {
                super::scrollbars::scale_all_tracks_by(app, d);
            } else {
                let h = if r.kind == TrackKind::Video { &mut app.ui.timeline.video_track_h } else { &mut app.ui.timeline.audio_track_h };
                *h = (*h + d).clamp(22.0, 220.0);
            }
        }
    }
}

/// Minimalist track-header clip keyframe controls:
/// - Idle: a single faded white diamond (`◆`) on video tracks (audio tracks with no clip selected
///   keep their track-automation keyframe button on the upper line so there is never a duplicate).
/// - Active (clip selected on this track + diamond clicked): amber-gold illuminated diamond flanked
///   by `‹` / `›` prev/next arrows, plus a single click-through lane bar underneath (`Opacity` on
///   Video tracks, `Volume ▾` / `Panner ▾` on Audio tracks). Deselecting the clip collapses it back.
#[allow(clippy::too_many_arguments)]
fn header_clip_keyframe_controls(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    r: &Row,
    tr: &filmcraft_project::Track,
    visible: Rect,
    hrect: Rect,
    label: &str,
    t: &Tokens,
) {
    use crate::state::{AudioClipLane, VideoClipLane};

    let selected_clip = tr.items.iter().find(|it| app.session.state.selection.contains(&it.id));
    if selected_clip.is_none() {
        app.ui.expanded_kf_tracks.remove(&r.track.0);
        if r.kind == TrackKind::Audio {
            return;
        }
    }
    let expanded = selected_clip.is_some() && app.ui.expanded_kf_tracks.contains(&r.track.0);
    let amber = Color32::from_rgb(0xfb, 0xbf, 0x24);
    let amber_glow = Color32::from_rgba_unmultiplied(0xfb, 0xbf, 0x24, 52);
    let amber_border = Color32::from_rgba_unmultiplied(0xfb, 0xbf, 0x24, 175);

    if !expanded {
        let cy = hrect.min.y + 34.0;
        if cy + 8.0 > visible.max.y || cy - 8.0 < visible.min.y {
            return;
        }
        let idle_r = Rect::from_center_size(pos2(hrect.max.x - 16.0, cy), vec2(18.0, 16.0));
        app.auto.add(&format!("timeline.track.{label}.kfToggle"), idle_r, "Show keyframe controls");
        let tip = if selected_clip.is_some() { "Click to illuminate keyframe controls" } else { "Select a clip on this track to edit keyframes" };
        let resp = ui.interact(idle_r.intersect(visible), ui.make_persistent_id(("kf-add", r.track.0)), Sense::click()).on_hover_text(tip);
        let col = if selected_clip.is_some() {
            if resp.hovered() { Color32::from_white_alpha(230) } else { Color32::from_white_alpha(135) }
        } else {
            Color32::from_white_alpha(78)
        };
        if resp.hovered() && selected_clip.is_some() {
            ui.painter().rect_filled(idle_r, 3.0, Color32::from_white_alpha(18));
        }
        ui.painter().text(idle_r.center(), Align2::CENTER_CENTER, "◆", Tokens::ui(11.0), col);
        if resp.clicked()
            && let Some(it) = selected_clip
        {
            app.ui.expanded_kf_tracks.insert(r.track.0);
            if r.kind == TrackKind::Video && app.ui.timeline.video_clip_lane(it) == VideoClipLane::None {
                app.ui.timeline.video_clip_lanes.insert(it.id.0, VideoClipLane::Opacity);
            }
        }
        return;
    }

    let Some(it) = selected_clip else { return };
    let cid = it.id;
    let v_lane = if r.kind == TrackKind::Video { app.ui.timeline.video_clip_lane(it) } else { VideoClipLane::None };
    let a_lane = if r.kind == TrackKind::Audio { app.ui.timeline.audio_clip_lane(it) } else { AudioClipLane::Volume };
    let (eff, param) = if r.kind == TrackKind::Audio {
        match a_lane {
            AudioClipLane::Volume => ("volume", "level"),
            AudioClipLane::Panner => ("panner", "balance"),
        }
    } else {
        ("opacity", "opacity")
    };

    let cx = hrect.max.x - 34.0;
    let nav_y = if hrect.height() >= 52.0 { hrect.min.y + 31.0 } else { hrect.min.y + 28.0 };
    if nav_y - 7.0 < visible.min.y || nav_y + 7.0 > visible.max.y {
        return;
    }

    // ‹ Previous keyframe
    let prev_r = Rect::from_center_size(pos2(cx - 18.0, nav_y), vec2(14.0, 14.0));
    app.auto.add(&format!("timeline.track.{label}.kfPrev"), prev_r, "Previous keyframe");
    let presp = ui.interact(prev_r.intersect(visible), ui.make_persistent_id(("kf-prev", r.track.0)), Sense::click()).on_hover_text("Previous keyframe");
    if presp.hovered() {
        ui.painter().rect_filled(prev_r, 3.0, t.hover);
    }
    ui.painter().text(prev_r.center(), Align2::CENTER_CENTER, "‹", Tokens::ui(12.0), if presp.hovered() { Color32::WHITE } else { t.text });
    if presp.clicked() {
        crate::panels::timeline_volume::step_track_clip_keyframe(app, cid, eff, param, -1);
    }

    // ◆ Add/Remove keyframe at playhead (illuminated amber)
    let add_r = Rect::from_center_size(pos2(cx, nav_y), vec2(16.0, 14.0));
    app.auto.add(&format!("timeline.track.{label}.kfAdd"), add_r, "Add or remove keyframe at playhead");
    let aresp =
        ui.interact(add_r.intersect(visible), ui.make_persistent_id(("kf-add", r.track.0)), Sense::click()).on_hover_text("Add or remove keyframe at playhead");
    ui.painter().rect_filled(add_r.expand(1.5), 4.0, amber_glow);
    ui.painter().rect_filled(add_r, 3.0, Color32::from_rgba_unmultiplied(0xfb, 0xbf, 0x24, if aresp.hovered() { 64 } else { 36 }));
    ui.painter().rect_stroke(add_r, 3.0, Stroke::new(1.0, amber_border), StrokeKind::Inside);
    ui.painter().text(add_r.center(), Align2::CENTER_CENTER, "◆", Tokens::ui(10.5), amber);
    if aresp.clicked() {
        if r.kind == TrackKind::Video && v_lane == VideoClipLane::None {
            app.ui.timeline.video_clip_lanes.insert(cid.0, VideoClipLane::Opacity);
        }
        crate::panels::timeline_volume::toggle_keyframe_at_playhead(app, cid, eff, param);
    }

    // › Next keyframe
    let next_r = Rect::from_center_size(pos2(cx + 18.0, nav_y), vec2(14.0, 14.0));
    app.auto.add(&format!("timeline.track.{label}.kfNext"), next_r, "Next keyframe");
    let nresp = ui.interact(next_r.intersect(visible), ui.make_persistent_id(("kf-next", r.track.0)), Sense::click()).on_hover_text("Next keyframe");
    if nresp.hovered() {
        ui.painter().rect_filled(next_r, 3.0, t.hover);
    }
    ui.painter().text(next_r.center(), Align2::CENTER_CENTER, "›", Tokens::ui(12.0), if nresp.hovered() { Color32::WHITE } else { t.text });
    if nresp.clicked() {
        crate::panels::timeline_volume::step_track_clip_keyframe(app, cid, eff, param, 1);
    }

    // Single click-through lane bar directly below ‹ ◆ ›
    let tab_y = if hrect.height() >= 52.0 { hrect.min.y + 46.5 } else { hrect.min.y + 41.5 };
    let tab_r = Rect::from_center_size(pos2(cx, tab_y), vec2(56.0, 13.0));
    if tab_r.max.y <= visible.max.y + 2.0 && tab_r.min.y >= visible.min.y {
        header_lane_tab(app, ui, r, cid, v_lane, a_lane, visible, tab_r, label, t);
    }
}

#[allow(clippy::too_many_arguments)]
fn header_lane_tab(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    r: &Row,
    cid: filmcraft_project::ClipId,
    v_lane: crate::state::VideoClipLane,
    a_lane: crate::state::AudioClipLane,
    visible: Rect,
    tab_r: Rect,
    label: &str,
    t: &Tokens,
) {
    use crate::state::{AudioClipLane, VideoClipLane};
    let (txt, fg, border_col, hover_tip) = if r.kind == TrackKind::Video {
        match v_lane {
            VideoClipLane::Opacity => ("Opacity", t.text, t.accent, "Click to hide Opacity line on clip"),
            VideoClipLane::None => ("Opacity", t.text_dim, t.separator, "Click to show Opacity line on clip"),
        }
    } else {
        match a_lane {
            AudioClipLane::Volume => (
                "Volume ▾",
                Color32::from_rgb(0x86, 0xef, 0xac),
                Color32::from_rgba_unmultiplied(0x4a, 0xde, 0x80, 120),
                "Click to switch between Volume and Panner",
            ),
            AudioClipLane::Panner => (
                "Panner ▾",
                Color32::from_rgb(0x38, 0xbd, 0xf8),
                Color32::from_rgba_unmultiplied(0x38, 0xbd, 0xf8, 165),
                "Click to switch between Volume and Panner",
            ),
        }
    };
    app.auto.add(&format!("timeline.track.{label}.clipLane"), tab_r, "Cycle clip keyframe lane");
    let lresp = ui.interact(tab_r.intersect(visible), ui.make_persistent_id(("kf-lane", r.track.0)), Sense::click()).on_hover_text(hover_tip);
    let bg = if lresp.hovered() { t.hover } else { Color32::from_rgba_unmultiplied(24, 27, 33, 220) };
    ui.painter().rect_filled(tab_r, 3.0, bg);
    ui.painter().rect_stroke(tab_r, 3.0, Stroke::new(1.0, border_col), StrokeKind::Inside);
    ui.painter().text(tab_r.center(), Align2::CENTER_CENTER, txt, Tokens::ui(9.0), fg);
    if lresp.clicked() {
        if r.kind == TrackKind::Video {
            let next_lane = match v_lane {
                VideoClipLane::None => VideoClipLane::Opacity,
                VideoClipLane::Opacity => VideoClipLane::None,
            };
            app.ui.timeline.video_clip_lanes.insert(cid.0, next_lane);
        } else {
            let next_lane = match a_lane {
                AudioClipLane::Volume => AudioClipLane::Panner,
                AudioClipLane::Panner => AudioClipLane::Volume,
            };
            app.ui.timeline.track_lanes.remove(&r.track.0);
            app.ui.timeline.audio_clip_lanes.insert(cid.0, next_lane);
        }
    }
}

/// A track header's upper line: sync-lock, then output enable for a video track, or mute,
/// solo, voiceover and automation for an audio track.
#[allow(clippy::too_many_arguments)]
fn header_line_buttons(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    seq: &Sequence,
    r: &Row,
    tr: &filmcraft_project::Track,
    visible: Rect,
    hrect: Rect,
    label: &str,
    t: &Tokens,
    actions: &mut Vec<(String, Value)>,
    vo_action: &mut Option<crate::panels::voiceover::Action>,
) {
    let upper_y = hrect.min.y + (16.0f32).min(hrect.height() / 2.0);
    let small = |x: f32, y: f32| Rect::from_center_size(pos2(hrect.min.x + x, y), vec2(18.0, 18.0));
    let mut x = 102.0;
    let sr = small(x, upper_y);
    let sresp =
        crate::widgets::icon_toggle(ui, sr.intersect(visible), Icon::SyncLock, tr.sync_lock, t, egui::Id::unique(("syncLock", r.track.0)), Some(t.text_dim));
    app.auto.add(&format!("timeline.track.{label}.syncLock"), sr, "Toggle Sync Lock");
    if sresp.clicked() {
        actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "syncLock": !tr.sync_lock})));
    }
    x += 24.0;
    if r.kind == TrackKind::Video {
        let er = small(x, upper_y);
        let eresp = crate::widgets::icon_toggle(
            ui,
            er.intersect(visible),
            if tr.enabled { Icon::Eye } else { Icon::EyeOff },
            true,
            t,
            egui::Id::unique(("enabled", r.track.0)),
            Some(t.text_dim),
        );
        app.auto.add(&format!("timeline.track.{label}.enabled"), er, "Toggle Track Output");
        if eresp.clicked() {
            actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "enabled": !tr.enabled})));
        }
    } else {
        let mr = Rect::from_center_size(pos2(hrect.min.x + x, upper_y), vec2(14.0, 14.0));
        let mresp = crate::widgets::letter_toggle_clipped(
            ui,
            mr,
            visible,
            "M",
            tr.muted,
            Color32::from_rgb(0x2d, 0x9d, 0x78),
            t,
            egui::Id::unique(("mute", r.track.0)),
        );
        app.auto.add(&format!("timeline.track.{label}.muted"), mr, "Mute Track");
        if mresp.clicked() {
            actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "muted": !tr.muted})));
        }
        let s2 = Rect::from_center_size(pos2(hrect.min.x + x + 20.0, upper_y), vec2(14.0, 14.0));
        let so =
            crate::widgets::letter_toggle_clipped(ui, s2, visible, "S", tr.solo, Color32::from_rgb(0xf0, 0xf0, 0x4f), t, egui::Id::unique(("solo", r.track.0)));
        app.auto.add(&format!("timeline.track.{label}.solo"), s2, "Solo Track");
        if so.clicked() {
            actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "solo": !tr.solo})));
        }
        let vr = small(x + 42.0, upper_y);
        if let Some(a) = crate::panels::voiceover::header_button(app, ui, r.track, vr, visible, label, t) {
            *vo_action = Some(a);
        }
        // Keep the track automation diamond on the upper line when no clip is selected on this
        // track (or a track automation lane is active), avoiding a duplicate diamond alongside
        // the lower-row clip keyframe controls.
        let has_selected_clip = tr.items.iter().any(|it| app.session.state.selection.contains(&it.id));
        if !has_selected_clip || app.ui.timeline.track_lanes.contains_key(&r.track.0) || hrect.height() < 40.0 {
            let kr = small(x + 64.0, upper_y);
            crate::panels::timeline_automation::header_button(app, ui, seq, r, kr, visible, label, t);
        }
    }
}
