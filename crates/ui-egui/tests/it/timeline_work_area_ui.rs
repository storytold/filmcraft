//! The work area bar on the Timeline ruler: dragging an end moves that end, dragging its middle
//! moves the bar, a double-click fits it to the visible part of the sequence, and none of these
//! moves the playhead. Each gesture is one `sequence.setWorkArea` undo step.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, painted_rects, start};
use filmcraft_time::Tick;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        // 60 frames a second: the two clicks of a double-click are one frame apart each, well
        // inside egui's 0.3 s
        let harness = build(builder().with_step_dt(1.0 / 60.0), app);
        start(Driver { harness, tx })
    }
    fn bar(&mut self) -> Option<[f64; 4]> {
        self.element_rect("timeline.workArea")
    }
    fn drag(&mut self, from: (f64, f64), dx: f64) {
        self.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": from.0 + dx, "y": from.1}, "steps": 8}));
        self.frames(3);
    }
    fn area(&self) -> Option<(i64, i64)> {
        self.harness.state().session.active_sequence().unwrap().work_area.map(|w| (w.start.0, w.end().0))
    }
    fn undo_count(&self) -> usize {
        self.harness.state().session.history.undo.len()
    }
}

#[test]
fn dragging_and_double_clicking_the_work_area_bar() {
    let mut d = Driver::demo();
    d.exec("sequence.snap", json!({"on": false}));
    let rate = d.harness.state().session.sequence_rate();
    let (f24, f72) = (rate.tick_of(24).0, rate.tick_of(72).0);
    let frame = rate.frame_duration().0;
    assert_eq!(d.bar(), None, "hidden, the bar is not drawn");
    d.exec("sequence.setWorkArea", json!({"start": f24, "end": f72}));
    d.frames(2);
    let r = d.bar().expect("the bar is drawn once it is set");
    let (y, per_frame) = (r[1] + r[3] / 2.0, r[2] / 48.0);
    let playhead = d.harness.state().session.playhead();

    // the Out end, 24 frames to the right
    let undo_before = d.undo_count();
    d.drag((r[0] + r[2] - 1.0, y), 24.0 * per_frame);
    let (start, end) = d.area().unwrap();
    assert_eq!(start, f24, "the In end stays");
    assert!((end - rate.tick_of(96).0).abs() <= frame, "the Out end moved 24 frames: {end}");
    assert_eq!(d.undo_count(), undo_before + 1, "the gesture is one undo step");

    // the middle, 12 frames to the left: both ends move, the length stays
    let r = d.bar().unwrap();
    d.drag((r[0] + r[2] / 2.0, y), -12.0 * per_frame);
    let (start2, end2) = d.area().unwrap();
    assert_eq!(end2 - start2, end - start);
    assert!((start2 - rate.tick_of(12).0).abs() <= frame, "the bar moved 12 frames: {start2}");
    assert_eq!(d.harness.state().session.playhead(), playhead, "dragging the bar leaves the playhead");

    // the In end cannot cross the Out end
    let r = d.bar().unwrap();
    d.drag((r[0] + 1.0, y), r[2] + 40.0 * per_frame);
    let (start3, end3) = d.area().unwrap();
    assert_eq!((start3, end3), (end2 - frame, end2), "the In end stops one frame before the Out end");

    // a double-click spans the visible part of the sequence (the whole sequence is in view)
    d.exec("sequence.setWorkArea", json!({"start": f24, "end": f72}));
    d.ok("ui.menu.invoke", json!({"id": "view.zoomToSequence"}));
    d.frames(60);
    let r = d.bar().unwrap();
    let hit = d.ok("ui.timeline.hit", json!({"x": r[0] + r[2] / 2.0, "y": y}));
    assert_eq!(hit["hit"], "workArea", "the control channel reports the bar: {hit}");
    assert_eq!(hit["edge"], Value::Null, "{hit}");
    d.ok("ui.click", json!({"x": r[0] + r[2] / 2.0, "y": y, "count": 2}));
    d.frames(3);
    let duration = d.harness.state().session.active_sequence().unwrap().duration().0;
    let (start4, end4) = d.area().unwrap();
    assert_eq!(start4, 0);
    assert!((end4 - duration).abs() <= frame, "{end4} of {duration}");
    assert_eq!(d.harness.state().session.playhead(), playhead, "nor does a double-click");

    // hidden again from the Timeline panel menu's command
    d.exec("sequence.workAreaBar", json!({"show": false}));
    d.frames(2);
    assert_eq!(d.bar(), None);
}

/// With Snap on, the Out end dragged onto an audio clip's edge that stands between two frames lands on the frame
/// nearest it, as the playhead does, so a preview or render of the work area holds whole frames.
#[test]
fn a_work_area_end_snapped_to_an_audio_edge_between_frames_lands_on_a_frame() {
    let mut d = Driver::demo();
    d.exec("sequence.snap", json!({"on": true}));
    let rate = d.harness.state().session.sequence_rate();
    let frame = rate.frame_duration().0;
    let on_frame = |t: i64| rate.snap_nearest(Tick(t)).0 == t;
    // the demo's music on A2: an audio clip with no picture linked to it
    let music = {
        let seq = d.harness.state().session.active_sequence().unwrap();
        seq.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.name == "Ambient_Score.wav").expect("the demo's music").id
    };
    d.exec("timeline.trim", json!({"clip": music.0, "edge": "out", "mode": "regular", "delta": -(frame * 10 + frame / 2)}));
    let edge = d.harness.state().session.active_sequence().unwrap().find_item(music).unwrap().1.end().0;
    assert!(!on_frame(edge), "the trim leaves the music's Out edge between two frames: {edge}");
    let at = rate.frame_at(Tick(edge));
    let (start, end) = (rate.tick_of(at - 48).0, rate.tick_of(at - 24).0);
    d.exec("sequence.setWorkArea", json!({"start": start, "end": end}));
    // the whole sequence in view, the edge included
    d.ok("ui.menu.invoke", json!({"id": "view.zoomToSequence"}));
    d.frames(60);
    let r = d.bar().expect("the bar is drawn once it is set");
    let (y, per_tick) = (r[1] + r[3] / 2.0, r[2] / (end - start) as f64);
    d.drag((r[0] + r[2] - 1.0, y), (edge - end) as f64 * per_tick);
    let (start2, end2) = d.area().unwrap();
    assert_eq!(start2, start, "the In end stays");
    assert!(on_frame(end2), "the Out end lands on a frame: {end2}, edge {edge}");
    assert!((end2 - edge).abs() <= frame / 2, "on the frame nearest the edge: {end2}, edge {edge}");
}

/// A work area set to the marked span (the Out frame in) is the reference: the In/Out shade on the ruler and over the
/// tracks starts and ends where its bar does.
#[test]
fn the_in_out_shade_ends_after_the_out_frame() {
    let mut d = Driver::demo();
    let rate = d.harness.state().session.sequence_rate();
    let (mark_in, mark_out) = (31, 43);
    d.exec("sequence.setWorkArea", json!({"start": rate.tick_of(mark_in).0, "end": rate.tick_of(mark_out + 1).0}));
    d.exec("markers.markIn", json!({"frame": mark_in, "target": "program"}));
    d.exec("markers.markOut", json!({"frame": mark_out, "target": "program"}));
    let time = &mut d.harness.state_mut().ui.timeline.time;
    (time.points_per_second, time.start) = (240.0, filmcraft_time::Tick::ZERO);
    d.frames(4);
    let bar = d.bar().expect("the work area bar is drawn");
    let (left, right, bottom) = (bar[0], bar[0] + bar[2], bar[1] + bar[3]);
    let frame = bar[2] / (mark_out + 1 - mark_in) as f64;
    assert!(frame > 4.0, "zoomed in, a frame is wider than the rounding: {frame}");
    let shades: Vec<egui::Rect> = painted_rects(&d.harness)
        .into_iter()
        .filter(|(r, _)| r.fill.a() > 0 && (f64::from(r.rect.left()) - left).abs() < frame / 4.0)
        .map(|(r, _)| r.rect)
        .filter(|r| f64::from(r.width()) > bar[2] / 2.0)
        .collect();
    assert!(shades.iter().any(|r| f64::from(r.bottom()) > bottom + 40.0), "the tracks shade the marked span: {shades:?}, bar {bar:?}");
    assert!(shades.iter().any(|r| f64::from(r.bottom()) <= bottom + 40.0), "the ruler shades the marked span: {shades:?}, bar {bar:?}");
    for shade in &shades {
        assert!((f64::from(shade.right()) - right).abs() < frame / 4.0, "the shade ends with the Out frame: {shade:?}, bar {bar:?}");
    }
}
