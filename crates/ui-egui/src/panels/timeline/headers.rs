use super::layout::Row;
use super::menus::{run_track_menu, track_column_menu, track_header_popup};
use super::{
    Align2, Color32, CursorIcon, FilmcraftApp, Icon, MASTER_H, Rect, Sense, Sequence, Stroke, StrokeKind, TRACK_HEADER_TINT, Tokens, TrackKind, Value, json,
    label_color, pos2, vec2,
};

/// The bar colours that tell track groups apart, by group number.
const GROUP_COLORS: [Color32; 6] = [
    Color32::from_rgb(0xe8, 0x9a, 0x3c),
    Color32::from_rgb(0x4c, 0xc2, 0x8a),
    Color32::from_rgb(0xb0, 0x7c, 0xe8),
    Color32::from_rgb(0xe8, 0x5c, 0x7a),
    Color32::from_rgb(0x3c, 0xb8, 0xe8),
    Color32::from_rgb(0xd8, 0xd0, 0x4a),
];

/// The colour of track group `g`.
pub(super) fn group_color(g: u32) -> Color32 {
    GROUP_COLORS[(g as usize) % GROUP_COLORS.len()]
}

/// A header's marks: picked, it is edged in the accent; grouped, its group's bar runs beside the
/// colour light the whole track height, so the bars of neighbouring members join up.
/// `(hrect, plate, visible)`: the header, its plate, and the part of it shown.
fn header_marks(
    app: &mut FilmcraftApp,
    p: &egui::Painter,
    (hrect, plate, visible): (Rect, Rect, Rect),
    track: u64,
    group: Option<u32>,
    label: &str,
    t: &Tokens,
) {
    if app.ui.timeline.selected_tracks.contains(&track) {
        p.rect_stroke(plate, 5.0, Stroke::new(1.5, t.accent), StrokeKind::Inside);
        app.auto.add(&format!("timeline.track.{label}.selected"), visible, "Selected");
    }
    if let Some(g) = group {
        let bar = Rect::from_min_max(pos2(plate.min.x + 9.0, hrect.min.y), pos2(plate.min.x + 12.0, hrect.max.y));
        crate::metal::lit(p, bar, 2, group_color(g));
        app.auto.add(&format!("timeline.track.{label}.group"), bar.intersect(visible), &format!("Group {g}"));
    }
}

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
        p.rect_filled(r, 4.0, t.track_target);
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
    // a group whose fold arrow was clicked
    let mut fold: Option<u32> = None;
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
        // each header is its own metal plate, parted from its neighbours by the panel behind it
        p.rect_filled(hrect, 0.0, t.tl_bg);
        let plate = hrect.shrink2(egui::vec2(3.0, 1.5));
        crate::metal::plate(&p, plate, 5, t.tl_header_bg);
        let label = format!("{}{}", if r.kind == TrackKind::Video { "V" } else { "A" }, r.index + 1);
        if let Some(g) = r.folded {
            // the group's own header (its right-click menu still offers Expand and Ungroup)
            track_header_popup(app, ui, visible, &label, r.track, r.kind == TrackKind::Video, &mut header_menu);
            let at = GroupHeader { seq, r, tr, g, hrect, plate, visible, label: &label };
            folded_group_header(app, ui, &p, at, t, &mut actions, &mut fold);
            continue;
        }
        header_marks(app, &p, (hrect, plate, visible), r.track.0, tr.group, &label, t);
        // right-click anywhere on the header: add or delete tracks, here or through the dialogs of
        // Sequence ▸ Add Tracks… / Delete Tracks… (#1117). Added before the colour strip and the
        // buttons so they win where they overlap; a right-click on one still opens the menu, since it
        // takes only the click. Automation ids `timeline.track.<V1|A1…>.menu.<item>`.
        track_header_popup(app, ui, visible, &label, r.track, r.kind == TrackKind::Video, &mut header_menu);
        // 0. colour label (#1186): a tint over the header, and the strip at its left edge, which
        // opens the colour menu
        let strip = Rect::from_min_max(hrect.min, pos2(hrect.min.x + 9.0, hrect.max.y));
        // the colour shows as a lit bar down the plate's left edge, over a faint tint of the plate
        let bar = Rect::from_min_max(pos2(plate.min.x + 3.0, plate.min.y + 4.0), pos2(plate.min.x + 7.0, plate.max.y - 4.0));
        if let Some(l) = tr.label {
            let c = label_color(app, l);
            p.rect_filled(plate, 5.0, c.gamma_multiply(TRACK_HEADER_TINT));
            crate::metal::lit(&p, bar, 2, c);
        } else {
            crate::metal::well(&p, bar, 2, t.tl_bg);
        }
        let cresp = ui.interact(strip.intersect(visible), egui::Id::unique(("trackColor", r.track.0)), Sense::click()).on_hover_text(tl!("Track Color"));
        app.auto.add(&format!("timeline.track.{}{}.color", if r.kind == TrackKind::Video { "V" } else { "A" }, r.index + 1), strip, "Track Color");
        if cresp.hovered() && tr.label.is_none() {
            p.rect_filled(bar, 2.0, t.hover);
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
        // compact badges centred on the track, not full-height bars, so a tall track's header stays calm
        let badge_h = (hrect.height() - 6.0).clamp(14.0, 22.0);
        let btn_rect = |x0: f32| Rect::from_center_size(pos2(hrect.min.x + x0 + 12.0, hrect.center().y), vec2(24.0, badge_h));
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
        crate::metal::raised(&p, lock_r, 4, t.control_handle_bg, false, tr.locked);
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
        // resize track height by dragging the header's bottom edge, or the outer edge of the top video
        // track or the last audio track, which also reaches into the empty space past it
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
        } else if resp.clicked() {
            super::menus::pick_track(app, ui, r.track);
        }
        // 5. the name on its own line under the buttons, once the track is tall enough; after the
        // header's click area, which covers it, so the group's fold arrow on it takes its clicks
        fold = fold.or(name_line(app, ui, &p, (seq, r, tr), (hrect, plate, visible), &label, t));
    }
    // column separator
    ui.painter().line_segment([pos2(rect.min.x + hw - 0.5, vclip.min.y), pos2(rect.min.x + hw - 0.5, aclip.max.y + MASTER_H)], Stroke::new(1.0, t.separator));
    for (cmd, params) in actions {
        if let Err(e) = app.session.execute(&cmd, params) {
            app.ui.status = e.to_string();
        }
    }
    apply_fold(app, fold);
    run_track_menu(app, ui, header_menu);
    if let Some(a) = vo_action {
        crate::panels::voiceover::run(app, &ui.ctx().clone(), a);
    }
}

/// Fold or unfold the group whose arrow (or name) was clicked, if any.
fn apply_fold(app: &mut FilmcraftApp, fold: Option<u32>) {
    if let Some(g) = fold
        && let Err(e) = super::fold_group(app, g, None)
    {
        app.ui.status = e;
    }
}

/// A track header's name line, centred under its buttons; a group's first member leads it with
/// the fold arrow. Returns the group to fold when that arrow was clicked.
fn name_line(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    p: &egui::Painter,
    (seq, r, tr): (&Sequence, &Row, &filmcraft_project::Track),
    (hrect, plate, visible): (Rect, Rect, Rect),
    label: &str,
    t: &Tokens,
) -> Option<u32> {
    if hrect.height() < 40.0 {
        return None;
    }
    let name_y = hrect.center().y + 11.0;
    let mut name_x = hrect.min.x + 94.0;
    let kind_tracks = if r.kind == TrackKind::Video { &seq.video_tracks } else { &seq.audio_tracks };
    let leads = tr.group.is_some_and(|g| kind_tracks.iter().find(|m| m.group == Some(g)).is_some_and(|m| m.id == r.track));
    let mut fold = None;
    if let (Some(g), true) = (tr.group, leads) {
        let arrow = Rect::from_center_size(pos2(name_x + 5.0, name_y), vec2(16.0, 16.0));
        if fold_chevron(app, ui, p, arrow, visible, r.track.0, false, label, t) {
            fold = Some(g);
        }
        name_x += 16.0;
    }
    let name_clip = Rect::from_min_max(pos2(name_x, hrect.min.y), pos2(plate.max.x - 6.0, hrect.max.y)).intersect(visible);
    p.with_clip_rect(name_clip).text(pos2(name_x, name_y), Align2::LEFT_CENTER, &tr.name, Tokens::semibold(11.5), t.text);
    fold
}

/// The fold arrow of a track group in `r`: a stroked chevron (right when `folded`, down when
/// open) on a round key that lights under the pointer. Returns whether it was clicked.
#[allow(clippy::too_many_arguments)]
fn fold_chevron(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    p: &egui::Painter,
    r: Rect,
    visible: Rect,
    track: u64,
    folded: bool,
    label: &str,
    t: &Tokens,
) -> bool {
    let what = if folded { tl!("Expand Group") } else { tl!("Collapse Group") };
    let resp = ui.interact(r.intersect(visible), egui::Id::unique(("groupFold", track)), Sense::click()).on_hover_text(what);
    app.auto.add(&format!("timeline.track.{label}.fold"), r.intersect(visible), what);
    if resp.hovered() {
        p.circle_filled(r.center(), r.width() / 2.0, t.hover);
    }
    let c = if resp.hovered() { t.text } else { t.text_dim };
    let (o, s) = (r.center(), 3.2);
    let chevron = if folded {
        vec![pos2(o.x - s * 0.5, o.y - s), pos2(o.x + s * 0.5, o.y), pos2(o.x - s * 0.5, o.y + s)]
    } else {
        vec![pos2(o.x - s, o.y - s * 0.5), pos2(o.x, o.y + s * 0.5), pos2(o.x + s, o.y - s * 0.5)]
    };
    p.add(egui::Shape::line(chevron, Stroke::new(1.6, c)));
    resp.clicked()
}

/// Where a folded group's header goes.
struct GroupHeader<'a> {
    seq: &'a Sequence,
    r: &'a Row,
    tr: &'a filmcraft_project::Track,
    g: u32,
    hrect: Rect,
    plate: Rect,
    visible: Rect,
    label: &'a str,
}

/// A folded track group's header: the group's colour as a rail, the fold arrow, a stack mark, the
/// group's name over how many tracks it gathers (and which), and the switches the whole group
/// shares (lock, and output for video or mute and solo for audio), which `timeline.setTrack`
/// applies to every member. A click on the name unfolds it.
fn folded_group_header(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    p: &egui::Painter,
    at: GroupHeader<'_>,
    t: &Tokens,
    actions: &mut Vec<(String, Value)>,
    fold: &mut Option<u32>,
) {
    let GroupHeader { seq, r, tr, g, hrect, plate, visible, label } = at;
    let color = group_color(g);
    let cy = hrect.center().y;
    // the group's colour as a rail down the plate's left
    crate::metal::lit(p, Rect::from_min_max(pos2(plate.min.x + 3.0, plate.min.y + 4.0), pos2(plate.min.x + 6.0, plate.max.y - 4.0)), 2, color);
    if fold_chevron(app, ui, p, Rect::from_center_size(pos2(plate.min.x + 19.0, cy), vec2(18.0, 18.0)), visible, r.track.0, true, label, t) {
        *fold = Some(g);
    }
    // the stack mark: two cards, one behind the other
    let o = pos2(plate.min.x + 38.0, cy);
    for (d, a) in [(vec2(2.5, -2.5), 0.45), (vec2(-1.0, 1.0), 1.0)] {
        let card = Rect::from_center_size(o + d, vec2(11.0, 8.0));
        p.rect_filled(card, 2.0, t.tl_header_bg);
        p.rect_stroke(card, 2.0, Stroke::new(1.2, color.gamma_multiply(a)), StrokeKind::Inside);
    }
    // the shared switches, right-aligned
    let key = |x: f32| Rect::from_center_size(pos2(plate.max.x - x, cy), vec2(18.0, 18.0));
    let video = r.kind == TrackKind::Video;
    let lock_r = key(if video { 34.0 } else { 54.0 });
    crate::metal::raised(p, lock_r, 4, t.control_handle_bg, false, tr.locked);
    let lock_icon = if tr.locked { Icon::Lock } else { Icon::Unlock };
    let lock_color = Some(if tr.locked { t.icon_active } else { t.text_dim });
    if crate::widgets::icon_toggle(ui, lock_r.intersect(visible), lock_icon, true, t, egui::Id::unique(("locked", r.track.0)), lock_color).clicked() {
        actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "locked": !tr.locked})));
    }
    app.auto.add(&format!("timeline.track.{label}.locked"), lock_r, "Toggle Track Lock");
    if video {
        let er = key(13.0);
        crate::metal::raised(p, er, 4, t.control_handle_bg, false, !tr.enabled);
        let icon = if tr.enabled { Icon::Eye } else { Icon::EyeOff };
        if crate::widgets::icon_toggle(ui, er.intersect(visible), icon, true, t, egui::Id::unique(("enabled", r.track.0)), Some(t.text_dim)).clicked() {
            actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "enabled": !tr.enabled})));
        }
        app.auto.add(&format!("timeline.track.{label}.enabled"), er, "Toggle Track Output");
    } else {
        for (x, letter, on, col, key_name, what) in [
            (33.0, "M", tr.muted, Color32::from_rgb(0x2d, 0x9d, 0x78), "muted", "Mute Track"),
            (13.0, "S", tr.solo, Color32::from_rgb(0xf0, 0xf0, 0x4f), "solo", "Solo Track"),
        ] {
            let b = Rect::from_center_size(pos2(plate.max.x - x, cy), vec2(16.0, 16.0));
            if crate::widgets::letter_toggle_clipped(ui, b, visible, letter, on, col, t, egui::Id::unique((key_name, r.track.0))).clicked() {
                actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, key_name: !on})));
            }
            app.auto.add(&format!("timeline.track.{label}.{key_name}"), b, what);
        }
    }
    // the name, and under it what it gathers, when there is room for two lines
    let text = Rect::from_min_max(pos2(plate.min.x + 50.0, plate.min.y), pos2(lock_r.min.x - 6.0, plate.max.y)).intersect(visible);
    let tp = p.with_clip_rect(text);
    let tracks = if video { &seq.video_tracks } else { &seq.audio_tracks };
    let names: Vec<String> =
        tracks.iter().enumerate().filter(|(_, m)| m.group == Some(g)).map(|(i, _)| format!("{}{}", if video { "V" } else { "A" }, i + 1)).collect();
    let title = tlf!("Group {n}", n = g);
    if hrect.height() >= 40.0 {
        tp.text(pos2(text.min.x, cy - 7.0), Align2::LEFT_CENTER, &title, Tokens::semibold(12.0), t.text);
        let span = match (names.first(), names.last()) {
            (Some(a), Some(b)) if names.len() > 1 => format!("{a}–{b}"),
            (Some(a), _) => a.clone(),
            _ => String::new(),
        };
        let sub = format!("{} · {span}", tlf!("{count} tracks", count = names.len()));
        tp.text(pos2(text.min.x, cy + 8.0), Align2::LEFT_CENTER, &sub, Tokens::ui(10.0), t.text_dim);
    } else {
        tp.text(pos2(text.min.x, cy), Align2::LEFT_CENTER, &title, Tokens::semibold(11.5), t.text);
    }
    // a click on the name opens the group
    let name_resp = ui.interact(text, egui::Id::unique(("groupName", r.track.0)), Sense::click()).on_hover_text(tl!("Expand Group"));
    app.auto.add(&format!("timeline.track.{label}.groupName"), text, &title);
    if name_resp.clicked() {
        *fold = Some(g);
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
    // the buttons sit just above the centre when the name has a line under them, else on the centre
    let upper_y = if hrect.height() >= 40.0 { hrect.center().y - 9.0 } else { hrect.center().y };
    let small = |x: f32, y: f32| Rect::from_center_size(pos2(hrect.min.x + x, y), vec2(18.0, 18.0));
    let key_painter = ui.painter().with_clip_rect(visible);
    let key = |r: Rect, on: bool| crate::metal::raised(&key_painter, r, 4, t.control_handle_bg, false, on);
    let mut x = 102.0;
    let sr = small(x, upper_y);
    key(sr, tr.sync_lock);
    let sresp =
        crate::widgets::icon_toggle(ui, sr.intersect(visible), Icon::SyncLock, tr.sync_lock, t, egui::Id::unique(("syncLock", r.track.0)), Some(t.text_dim));
    app.auto.add(&format!("timeline.track.{label}.syncLock"), sr, "Toggle Sync Lock");
    if sresp.clicked() {
        actions.push(("timeline.setTrack".into(), json!({"track": r.track.0, "syncLock": !tr.sync_lock})));
    }
    x += 24.0;
    if r.kind == TrackKind::Video {
        let er = small(x, upper_y);
        key(er, !tr.enabled);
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
        let mr = Rect::from_center_size(pos2(hrect.min.x + x, upper_y), vec2(16.0, 16.0));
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
        let s2 = Rect::from_center_size(pos2(hrect.min.x + x + 20.0, upper_y), vec2(16.0, 16.0));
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
