//! The zoom and scroll limits the slider code works against (FilmCraft's old Timeline layout maths).

#[cfg(test)]
use super::super::FilmcraftApp;
use crate::state::TimelineView;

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
#[cfg(test)]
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
    let ceiling = max_pps(width, min_view_secs);
    let floor = min_pps(sequence_seconds, width).min(ceiling);
    // a zoom that this clamp applied earlier gives the request back unless something else changed it since
    if let Some((requested, applied)) = v.layout_clamp.take()
        && v.target_pps == applied
    {
        v.target_pps = requested;
        if v.pps == applied {
            v.pps = requested;
        }
    }
    let requested = v.target_pps;
    v.target_pps = v.target_pps.clamp(floor, ceiling);
    v.pps = v.pps.clamp(floor, ceiling);
    if v.target_pps != requested {
        v.layout_clamp = Some((requested, v.target_pps));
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
    fn a_narrow_pane_clamps_the_zoom_without_replacing_the_request() {
        let mut view = TimelineView { pps: 2_000.0, target_pps: 2_000.0, ..Default::default() };
        clamp_zoom_to_width(&mut view, 100.0, 400.0, 0.4);
        assert_eq!(view.target_pps, 1_000.0, "the narrow pane limits what is shown");
        assert_eq!(view.layout_clamp.map(|(requested, _)| requested), Some(2_000.0), "the request is what view sync saves");
        clamp_zoom_to_width(&mut view, 100.0, 1_000.0, 0.4);
        assert_eq!(view.target_pps, 2_000.0, "widening the pane restores the requested zoom");
        view.target_pps = 500.0;
        clamp_zoom_to_width(&mut view, 100.0, 400.0, 0.4);
        assert_eq!(view.layout_clamp, None, "an explicit zoom is not undone by a later layout change");
    }
}

#[cfg(test)]
mod reveal_tests {
    use super::*;

    #[test]
    fn home_scrolls_back_to_the_start() {
        assert_eq!(scroll_to_reveal(0.0, 120.0, 40.0, 800.0), Some(0.0));
    }

    #[test]
    fn end_scrolls_forward_to_the_playhead() {
        let s = scroll_to_reveal(300.0, 0.0, 40.0, 800.0).unwrap();
        assert!((0.0..=300.0).contains(&s) && (300.0 - s) * 40.0 <= 800.0);
    }

    #[test]
    fn a_visible_or_hostile_playhead_leaves_the_view() {
        assert_eq!(scroll_to_reveal(5.0, 0.0, 40.0, 800.0), None);
        assert_eq!(scroll_to_reveal(f64::NAN, 0.0, 40.0, 800.0), None);
        assert_eq!(scroll_to_reveal(5.0, 0.0, 0.0, 800.0), None);
    }

    #[test]
    fn explicit_playhead_reveal_clears_playback_scroll_before_sync() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let sequence = session.state.active_sequence.unwrap();
        let seq = session.active_sequence().unwrap().clone();
        session.set_playhead_from_playback(seq.duration() - seq.settings.frame_rate.frame_duration());
        let mut app = crate::FilmcraftApp::new(session, &egui::Context::default());
        app.ui.timeline.fit_requested = false;
        app.ui.timeline.pps = 100.0;
        app.ui.timeline.target_pps = 100.0;
        app.ui.timeline.scroll = 0.0;
        app.ui.timeline.target_scroll = 0.0;
        app.last_timeline_width = 100.0;
        let shown = filmcraft_engine::project::SequenceView {
            pps: 100.0,
            scroll: 0.0,
            v_scroll: app.ui.timeline.v_scroll,
            a_scroll: app.ui.timeline.a_scroll,
            video_track_h: app.ui.timeline.video_track_h,
            audio_track_h: app.ui.timeline.audio_track_h,
        };
        app.timeline_view_of = Some(sequence);
        app.timeline_view_last = Some(shown);
        app.session.state.timeline_views.insert(sequence, shown);
        app.session.saved_view_epoch = app.session.view_epoch;
        app.tl.playback_auto_scroll = Some((sequence, 0.0));

        reveal_playhead(&mut app, &egui::Context::default());

        assert!(app.ui.timeline.target_scroll > 0.0, "explicit navigation moves the view to the playhead");
        assert_eq!(app.tl.playback_auto_scroll, None, "manual navigation must not retain playback provenance");
        app.sync_timeline_view();
        assert_ne!(app.session.view_epoch, app.session.saved_view_epoch, "the manual view change is saved as a user edit");
    }
}
