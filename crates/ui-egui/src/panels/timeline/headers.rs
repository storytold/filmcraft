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
        let lock_clicked = crate::widgets::icon_toggle_clipped(
            ui,
            (lock_r, visible),
            if tr.locked { Icon::Lock } else { Icon::Unlock },
            true,
            t,
            egui::Id::unique(("locked", r.track.0)),
            Some(if tr.locked { t.icon_active } else { t.text_dim }),
        )
        .inspect(|resp| app.auto.add(&format!("timeline.track.{label}.locked"), resp.rect, "Toggle Track Lock"))
        .is_some_and(|resp| resp.clicked());
        if lock_clicked {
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
        // 5. name on the lower line (or inline when short)
        if hrect.height() >= 40.0 {
            p.text(pos2(hrect.min.x + 94.0, hrect.min.y + 34.0), Align2::LEFT_CENTER, &tr.name, Tokens::ui(11.0), t.text_dim);
        }
        // resize track height by dragging the header's bottom edge, or the outer edge of the top video
        // track or the last audio track, which also reaches into the empty space past it. V1's bottom
        // edge is the divider above the audio tracks, so dragging there moves the divider (#4571).
        let header_column = Rect::from_min_max(pos2(hrect.min.x, clip_rect.min.y), pos2(hrect.max.x, clip_rect.max.y));
        let last_audio = r.kind == TrackKind::Audio && r.index + 1 == seq.audio_tracks.len();
        let bottom = Rect::from_min_max(pos2(hrect.min.x, hrect.max.y - 3.0), pos2(hrect.max.x, hrect.max.y + 2.0));
        let bottom = (r.kind == TrackKind::Audio || r.index > 0).then(|| ("resize", bottom.intersect(if last_audio { header_column } else { visible })));
        let top = (r.kind == TrackKind::Video && r.index + 1 == seq.video_tracks.len())
            .then(|| ("resizeTop", Rect::from_min_max(pos2(hrect.min.x, hrect.min.y - 2.0), pos2(hrect.max.x, hrect.min.y + 3.0)).intersect(header_column)));
        for (name, edge) in bottom.into_iter().chain(top) {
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
                let h = if r.kind == TrackKind::Video { &mut app.ui.timeline.video_track_h } else { &mut app.ui.timeline.audio_track_h };
                *h = (*h + d).clamp(22.0, 220.0);
            }
        }
        let resp = ui.interact(
            Rect::from_min_max(pos2(hrect.min.x + 90.0, hrect.min.y + 26.0), hrect.max).intersect(visible),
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
    let sync_lock_clicked =
        crate::widgets::icon_toggle_clipped(ui, (sr, visible), Icon::SyncLock, tr.sync_lock, t, egui::Id::unique(("syncLock", r.track.0)), Some(t.text_dim))
            .inspect(|resp| app.auto.add(&format!("timeline.track.{label}.syncLock"), resp.rect, "Toggle Sync Lock"))
            .is_some_and(|resp| resp.clicked());
    if sync_lock_clicked {
        actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "syncLock": !tr.sync_lock})));
    }
    x += 24.0;
    if r.kind == TrackKind::Video {
        let er = small(x, upper_y);
        let output_clicked = crate::widgets::icon_toggle_clipped(
            ui,
            (er, visible),
            if tr.enabled { Icon::Eye } else { Icon::EyeOff },
            true,
            t,
            egui::Id::unique(("enabled", r.track.0)),
            Some(t.text_dim),
        )
        .inspect(|resp| app.auto.add(&format!("timeline.track.{label}.enabled"), resp.rect, "Toggle Track Output"))
        .is_some_and(|resp| resp.clicked());
        if output_clicked {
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
        let kr = small(x + 64.0, upper_y);
        crate::panels::timeline_automation::header_button(app, ui, seq, r, kr, visible, label, t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scrolled_audio_header_clips_its_keyframe_icon_without_resizing_it() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).expect("demo project");
        let seq = session.active_sequence().expect("demo sequence").clone();
        let mut app = FilmcraftApp::new(session);
        let t = app.tokens;
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, &t);

        let rect = Rect::from_min_max(pos2(20.0, 100.0), pos2(400.0, 340.0));
        let divider = 220.0;
        let audio = Rect::from_min_max(pos2(rect.min.x, divider), rect.max);
        let video = Rect::from_min_max(rect.min, pos2(rect.max.x, divider));
        let mut draw_icon = |scroll| {
            let row = Row {
                track: seq.audio_tracks[0].id,
                kind: TrackKind::Audio,
                index: 0,
                rect: Rect::from_min_size(audio.min - vec2(0.0, scroll), vec2(audio.width(), audio.height())),
                lane: false,
            };
            app.auto.begin_frame();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| draw_headers(&mut app, ui, &seq, std::slice::from_ref(&row), rect, video, audio, &t));
            output.textures_delta.clear();
            let shape = output
                .shapes
                .into_iter()
                .find(|s| matches!(&s.shape, egui::Shape::Path(path) if path.closed && path.fill == t.text_faint && path.points.len() == 4));
            let target = app.auto.find_current("timeline.track.A1.keyframes").map(|element| element.rect);
            (shape, target)
        };

        let (full, full_target) = draw_icon(0.0);
        let full = full.expect("the audio track shows its keyframe diamond");
        let (partial, partial_target) = draw_icon(16.0);
        let partial = partial.expect("part of the diamond is still visible");
        let bounds = partial.shape.visual_bounding_rect();
        assert!(partial.clip_rect.min.y >= divider, "the diamond draws only inside the audio pane");
        assert!(bounds.min.y < divider && divider < bounds.max.y, "the fixture puts the diamond across the divider");
        assert_eq!(bounds.width(), full.shape.visual_bounding_rect().width(), "scrolling keeps the icon's size");
        let [_, target_y, _, target_h] = partial_target.expect("the visible part is clickable");
        assert!(target_y >= divider && target_h < full_target.expect("the full button is clickable")[3], "the target only covers the visible part");
        let (hidden, hidden_target) = draw_icon(64.0);
        assert!(hidden.is_none() && hidden_target.is_none(), "the button above the pane is hidden and cannot be clicked");
    }
}
