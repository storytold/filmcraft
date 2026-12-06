use super::{DIVIDER_H, FilmcraftApp, MASTER_H, Rect, Sequence, Tick, TimelineView, TrackId, TrackKind, pos2};

/// Geometry of one visible track row.
#[derive(Clone, Debug)]
pub struct Row {
    pub track: TrackId,
    pub kind: TrackKind,
    pub index: usize,
    pub rect: Rect,
    /// An audio track showing a track keyframe lane, which hides its clips' Volume lines.
    pub lane: bool,
}

#[derive(Clone, Debug)]
pub struct Layout {
    pub content: Rect,
    pub ruler: Rect,
    /// Top edge of the video-track pane, below caption tracks when they are present.
    pub video_top: f32,
    pub rows: Vec<Row>,
    pub pps: f64,
    pub scroll: f64,
    /// The y of the divider between the video tracks (above) and the audio tracks (below).
    pub split_y: f32,
    /// The vertical scrolls the rows were laid out at; a wheel turn changes the view's own values
    /// before the next frame lays the rows out again (and clamps them).
    pub v_scroll: f32,
    pub a_scroll: f32,
}

impl Layout {
    pub fn x_of(&self, t: Tick) -> f32 {
        self.content.min.x + ((t.seconds() - self.scroll) * self.pps) as f32
    }
    pub fn tick_at(&self, x: f32) -> Tick {
        Tick::from_seconds_f64(self.scroll + (x - self.content.min.x) as f64 / self.pps)
    }
    /// The track row under `y`. Rows are not clipped to their pane: a scrolled video track
    /// reaches below the divider and a scrolled audio track above it or over the Mix row, so a
    /// row only counts inside its own pane (video above the divider, audio between the divider
    /// and the Mix row). Without this a press on an audio track hit the hidden V1 row.
    pub fn row_at(&self, y: f32) -> Option<&Row> {
        self.rows.iter().find(|r| {
            let s = self.shown(r);
            s.min.y <= y && y < s.max.y
        })
    }

    /// The part of `row` its own pane shows (see `row_at`); empty when it is scrolled out.
    pub fn shown(&self, row: &Row) -> Rect {
        let mut r = row.rect;
        match row.kind {
            TrackKind::Video => {
                r.min.y = r.min.y.max(self.video_top);
                r.max.y = r.max.y.min(self.split_y);
            }
            TrackKind::Audio => {
                r.min.y = r.min.y.max(self.split_y + DIVIDER_H);
                r.max.y = r.max.y.min(self.content.max.y - MASTER_H);
            }
        }
        r
    }
}

/// #483: where a drop adds a track: the empty space above the top video track or below the last
/// audio track. Vertical overflow is intentional: dragging beyond the Timeline window creates an
/// outer track, including when the pointer is over an adjacent panel. The new track stays aligned
/// to the Timeline's content width.
pub(super) fn new_track_at(
    seq: &Sequence,
    layout: &Layout,
    pointer: egui::Pos2,
    vh: f32,
    ah: f32,
    dragged_kind: Option<TrackKind>,
) -> Option<(TrackKind, Rect)> {
    let y = pointer.y;
    if !pointer.x.is_finite() || !y.is_finite() {
        return None;
    }
    if layout.row_at(y).is_some() {
        return None;
    }
    let cap_n = seq.caption_tracks.len();
    let tracks_top = layout.content.min.y + if cap_n > 0 { cap_n as f32 * crate::panels::timeline_captions::ROW_H + DIVIDER_H } else { 0.0 };
    let band = |y0: f32, y1: f32| {
        (y0.is_finite() && y1.is_finite() && y1 > y0 && layout.content.max.x > layout.content.min.x)
            .then(|| Rect::from_min_max(pos2(layout.content.min.x, y0), pos2(layout.content.max.x, y1)))
    };
    // A moved clip keeps its media kind when it is dragged past either vertical edge. This
    // preserves the outer-track gesture even when, for example, a video clip is below the pane.
    if let Some(kind) = dragged_kind.filter(|_| y < layout.content.min.y || y >= layout.content.max.y) {
        return match kind {
            TrackKind::Video => {
                let top = layout.rows.iter().filter(|r| r.kind == TrackKind::Video).map(|r| r.rect.min.y).fold(layout.split_y, f32::min);
                band(top - vh, top).map(|rect| (kind, rect))
            }
            TrackKind::Audio => {
                let bottom = layout
                    .rows
                    .iter()
                    .filter(|r| r.kind == TrackKind::Audio)
                    .map(|r| layout.shown(r))
                    .filter(|r| r.height() > 0.0)
                    .map(|r| r.max.y)
                    .fold(layout.split_y + DIVIDER_H, f32::max);
                band(bottom, bottom + ah).map(|rect| (kind, rect))
            }
        };
    }
    if y < layout.split_y {
        let top = layout.rows.iter().filter(|r| r.kind == TrackKind::Video).map(|r| r.rect.min.y).fold(layout.split_y, f32::min);
        // Empty space above the top video row, including the ruler, counts.
        if y < top { band((top - vh).max(tracks_top), top).map(|rect| (TrackKind::Video, rect)) } else { None }
    } else {
        let bottom = layout
            .rows
            .iter()
            .filter(|r| r.kind == TrackKind::Audio)
            .map(|r| layout.shown(r))
            .filter(|r| r.height() > 0.0)
            .map(|r| r.max.y)
            .fold(layout.split_y + DIVIDER_H, f32::max);
        // Empty space below the last visible audio row counts, including vertical overflow past
        // the Timeline pane. The engine creates the track; this band only previews its destination.
        if y >= bottom { band(bottom, bottom + ah).map(|rect| (TrackKind::Audio, rect)) } else { None }
    }
}

/// The top of each of `n` video rows `vh` high, V1 first: V1 sits at the bottom of `area` and the
/// tracks stack upward; `v_scroll` (clamped here) shifts them down, which reveals empty space above
/// the topmost row. Also gives the largest `v_scroll`. The scroll range reveals at most a third of
/// a track's height of empty space above the topmost row: just enough to drop a clip there and to
/// create a track (#1522's whole empty slot, cut down to what is usable).
pub(super) fn video_row_tops(area: Rect, n: usize, vh: f32, v_scroll: &mut f32) -> (Vec<f32>, f32) {
    let max_vs = track_scroll_max(n as f32 + 1.0 / 3.0, vh, area.height());
    *v_scroll = v_scroll.clamp(0.0, max_vs);
    // V1's bottom sits on the area's bottom at v_scroll = 0 and the rows stack up from it
    let tops = (0..n).map(|i| area.max.y - vh - i as f32 * vh + *v_scroll).collect();
    (tops, max_vs)
}

pub(super) fn track_scroll_max(slots: f32, height: f32, window_h: f32) -> f32 {
    (slots * height - window_h).max(0.0)
}

/// How far the Timeline reaches, in seconds: ten minutes past the end of the sequence. Premiere
/// Pro's Timeline does the same (on a 6 s sequence its view stops with 00:10:06 at the right
/// edge). The view cannot be scrolled past it and the scroll bar spans it.
pub fn timeline_extent(sequence_seconds: f64) -> f64 {
    sequence_seconds.max(0.0) + 600.0
}

/// The least `pps` (points a second) the Timeline zooms out to: its whole extent fits a view
/// `width` points wide, and no farther, so the clips of a short sequence stay in sight. A zero or
/// invalid width gives a tiny positive floor, never zero.
pub fn min_pps(sequence_seconds: f64, width: f32) -> f64 {
    (f64::from(width.max(0.0)) / timeline_extent(sequence_seconds)).clamp(1e-6, 24_000.0)
}

/// The latest time the left edge of a view `width` points wide can show at `pps` points a second.
pub fn max_scroll(sequence_seconds: f64, width: f32, pps: f64) -> f64 {
    if pps <= 0.0 || !pps.is_finite() {
        return 0.0;
    }
    (timeline_extent(sequence_seconds) - width as f64 / pps).max(0.0)
}

/// Where the left edge goes so the playhead at `ph` seconds shows in a view `width` points wide
/// (the page-scroll margin from the left), or `None` when it is in view already.
pub fn scroll_to_reveal(ph: f64, scroll: f64, pps: f64, width: f64) -> Option<f64> {
    if !(ph.is_finite() && scroll.is_finite() && pps > 0.0 && pps.is_finite()) {
        return None;
    }
    let px = (ph - scroll) * pps;
    (px < 0.0 || px > width).then(|| (ph - width * 0.05 / pps).max(0.0))
}

/// Explicit navigation reveals the playhead even when its time has not changed (#1188).
pub(crate) fn reveal_playhead(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let ph = app.session.playhead().seconds();
    let v = &mut app.ui.timeline;
    if let Some(scroll) = scroll_to_reveal(ph, v.target_scroll, v.target_pps, f64::from(app.last_timeline_width)) {
        app.tl.playback_auto_scroll = None;
        v.scroll = scroll;
        v.target_scroll = scroll;
        app.tl.zoom_anchor = None;
        ctx.request_repaint();
    }
}

/// The sharpest zoom: `min_view_secs` seconds (the Maximum Zoom Level setting — 0.4 s = 24 frames
/// at 60 fps by default) fill the whole view width.
pub fn max_pps(width: f32, min_view_secs: f64) -> f64 {
    let min_view = if min_view_secs.is_finite() && min_view_secs > 0.0 { min_view_secs.clamp(0.05, 3.0) } else { 0.4 };
    width.max(1.0) as f64 / min_view
}

/// Clamp the Timeline zoom only after the pane has a real width. Collapsed panes report zero
/// width; `max_pps`' one-point fallback is for safe arithmetic, not a usable saved zoom ceiling.
pub(crate) fn clamp_zoom_to_width(v: &mut TimelineView, sequence_seconds: f64, width: f32, min_view_secs: f64) {
    if !width.is_finite() || width <= 1.0 {
        return;
    }
    let width = f64::from(width);
    let requested = match v.layout_zoom_clamp {
        Some((requested, effective)) if v.target_pps == effective => requested,
        _ => v.target_pps,
    };
    let old_target_center = v.target_scroll + width / v.target_pps.max(1e-9) / 2.0;
    let old_center = v.scroll + width / v.pps.max(1e-9) / 2.0;
    let ceiling = max_pps(width as f32, min_view_secs);
    let floor = min_pps(sequence_seconds, width as f32).min(ceiling);
    let effective = requested.clamp(floor, ceiling);
    v.layout_zoom_clamp = (effective != requested).then_some((requested, effective));
    v.target_pps = effective;
    v.pps = v.pps.clamp(floor, ceiling);
    if effective < requested {
        let visible = width / effective;
        v.target_scroll = (old_target_center - visible / 2.0).clamp(0.0, (timeline_extent(sequence_seconds) - visible).max(0.0));
        let current_visible = width / v.pps.max(1e-9);
        v.scroll = (old_center - current_visible / 2.0).clamp(0.0, (timeline_extent(sequence_seconds) - current_visible).max(0.0));
    }
}

/// Zoom about a time (keeps it under the same screen x).
pub fn zoom_about(v: &mut TimelineView, factor: f64, anchor_secs: f64, width: f32, min_view_secs: f64) {
    let old = v.target_pps;
    // the sharp end is the Maximum Zoom Level setting; the wide end is enforced by animate_view
    // (its sequence-dependent `min_pps` floor), so no fixed 0.05 floor here: that stopped a long
    // sequence from ever zooming out to its full extent
    let new = (old * factor).clamp(1e-6, max_pps(width, min_view_secs));
    let x = ((anchor_secs - v.target_scroll) * old) as f32;
    let x = if (0.0..=width).contains(&x) { x } else { width / 2.0 };
    v.target_pps = new;
    v.target_scroll = (anchor_secs - x as f64 / new).max(0.0);
}

#[cfg(test)]
mod track_scroll_tests {
    use super::{Layout, Row, new_track_at, track_scroll_max};
    use crate::panels::timeline::{Rect, TrackId, TrackKind, pos2};

    #[test]
    fn target_height_keeps_its_scroll_range_while_current_height_animates() {
        let slots = 4.0 + 1.0 / 3.0;
        let window = 300.0;
        let target_max = track_scroll_max(slots, 120.0, window);
        let current_max = track_scroll_max(slots, 60.0, window);
        assert!(target_max > current_max);
        assert_eq!(track_scroll_max(slots, 120.0, window), target_max);
    }

    #[test]
    fn video_rows_entirely_above_the_content_are_not_hit() {
        let content = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 400.0));
        let row = Row { track: TrackId(1), kind: TrackKind::Video, index: 0, rect: Rect::from_min_max(pos2(0.0, -30.0), pos2(800.0, -10.0)), lane: false };
        let layout = Layout {
            content,
            ruler: content,
            video_top: content.min.y,
            rows: vec![row],
            pps: 100.0,
            scroll: 0.0,
            split_y: 250.0,
            v_scroll: 0.0,
            a_scroll: 0.0,
        };

        assert!(layout.shown(&layout.rows[0]).height() <= 0.0);
        assert!(layout.row_at(-20.0).is_none(), "a hidden row is not an interaction destination");
    }

    #[test]
    fn video_rows_scrolled_under_caption_tracks_are_not_hit() {
        let content = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 400.0));
        let row = Row { track: TrackId(1), kind: TrackKind::Video, index: 0, rect: Rect::from_min_max(pos2(0.0, 30.0), pos2(800.0, 70.0)), lane: false };
        let layout =
            Layout { content, ruler: content, video_top: 80.0, rows: vec![row], pps: 100.0, scroll: 0.0, split_y: 250.0, v_scroll: 0.0, a_scroll: 0.0 };

        assert!(layout.shown(&layout.rows[0]).height() <= 0.0);
        assert!(layout.row_at(50.0).is_none(), "a video row hidden by caption tracks is not a Timeline hit target");
    }

    #[test]
    fn overflowing_video_rows_cannot_create_an_inverted_new_track_band() {
        let mut project = filmcraft_project::Project::new("overflowing timeline");
        let id = project.new_sequence("Sequence", filmcraft_project::SequenceSettings::default(), 1, 0, None);
        let sequence = project.sequence(id).expect("the fixture sequence exists");
        let track = sequence.video_tracks.first().expect("the fixture video track exists");
        let content = Rect::from_min_max(pos2(0.0, 200.0), pos2(800.0, 500.0));
        let row = Row { track: track.id, kind: TrackKind::Video, index: 0, rect: Rect::from_min_max(pos2(0.0, 150.0), pos2(800.0, 220.0)), lane: false };
        let layout = Layout {
            content,
            ruler: content,
            video_top: content.min.y,
            rows: vec![row],
            pps: 100.0,
            scroll: 0.0,
            split_y: 250.0,
            v_scroll: 0.0,
            a_scroll: 0.0,
        };

        assert!(layout.row_at(100.0).is_none());
        assert!(new_track_at(sequence, &layout, pos2(400.0, 100.0), 100.0, 60.0, None).is_none());
    }

    #[test]
    fn new_track_targets_allow_vertical_overflow_even_over_adjacent_panels() {
        let mut project = filmcraft_project::Project::new("track drop bounds");
        let id = project.new_sequence("Sequence", filmcraft_project::SequenceSettings::default(), 1, 1, None);
        let sequence = project.sequence(id).expect("the fixture sequence exists");
        let content = Rect::from_min_max(pos2(100.0, 100.0), pos2(900.0, 600.0));
        let ruler = Rect::from_min_max(pos2(100.0, 60.0), pos2(900.0, 100.0));
        let layout = Layout {
            content,
            ruler,
            video_top: content.min.y,
            rows: vec![
                Row {
                    track: sequence.video_tracks[0].id,
                    kind: TrackKind::Video,
                    index: 0,
                    rect: Rect::from_min_max(pos2(100.0, 450.0), pos2(900.0, 500.0)),
                    lane: false,
                },
                Row {
                    track: sequence.audio_tracks[0].id,
                    kind: TrackKind::Audio,
                    index: 0,
                    rect: Rect::from_min_max(pos2(100.0, 505.0), pos2(900.0, 555.0)),
                    lane: false,
                },
            ],
            pps: 100.0,
            scroll: 0.0,
            split_y: 500.0,
            v_scroll: 0.0,
            a_scroll: 0.0,
        };

        assert!(new_track_at(sequence, &layout, pos2(500.0, 70.0), 50.0, 50.0, None).is_some(), "the Timeline ruler remains a valid video drop region");
        assert!(new_track_at(sequence, &layout, pos2(500.0, 580.0), 50.0, 50.0, None).is_some(), "the Mix row remains a valid audio drop region");
        assert!(new_track_at(sequence, &layout, pos2(500.0, 20.0), 50.0, 50.0, None).is_some(), "a drop above the Timeline adds a video track");
        assert!(new_track_at(sequence, &layout, pos2(500.0, 700.0), 50.0, 50.0, None).is_some(), "a drop below the Timeline adds an audio track");
        assert!(new_track_at(sequence, &layout, pos2(50.0, 20.0), 50.0, 50.0, None).is_some(), "a drop above the Timeline works over the left panel");
        assert!(new_track_at(sequence, &layout, pos2(950.0, 700.0), 50.0, 50.0, None).is_some(), "a drop below the Timeline works over the right panel");
        assert_eq!(new_track_at(sequence, &layout, pos2(500.0, 20.0), 50.0, 50.0, Some(TrackKind::Audio)).map(|target| target.0), Some(TrackKind::Audio));
        assert_eq!(new_track_at(sequence, &layout, pos2(500.0, 700.0), 50.0, 50.0, Some(TrackKind::Video)).map(|target| target.0), Some(TrackKind::Video));
        for outside in [pos2(50.0, 480.0), pos2(950.0, 480.0)] {
            assert!(new_track_at(sequence, &layout, outside, 50.0, 50.0, None).is_none(), "outside point {outside:?} cannot add a track");
        }
    }
}

#[cfg(test)]
mod zoom_width_tests {
    use super::*;

    #[test]
    fn collapsed_timeline_keeps_its_saved_zoom_until_width_is_usable() {
        let mut view = TimelineView { pps: 10_000.0, target_pps: 10_000.0, ..Default::default() };
        clamp_zoom_to_width(&mut view, 100.0, 0.0, 0.4);
        assert_eq!((view.pps, view.target_pps), (10_000.0, 10_000.0));

        clamp_zoom_to_width(&mut view, 100.0, 100.0, 0.4);
        assert_eq!((view.pps, view.target_pps), (250.0, 250.0));
    }

    #[test]
    fn narrowing_the_timeline_clamps_visible_zoom_without_replacing_the_request() {
        let mut view = TimelineView { pps: 2_000.0, target_pps: 2_000.0, ..Default::default() };
        clamp_zoom_to_width(&mut view, 100.0, 400.0, 0.4);
        assert_eq!(view.target_pps, max_pps(400.0, 0.4));
        assert_eq!(view.layout_zoom_clamp, Some((2_000.0, view.target_pps)));

        clamp_zoom_to_width(&mut view, 100.0, 1_200.0, 0.4);
        assert_eq!(view.target_pps, 2_000.0, "widening the pane restores the requested zoom");
        assert_eq!(view.layout_zoom_clamp, None);
    }
}
