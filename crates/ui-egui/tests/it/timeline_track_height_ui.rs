//! Headless UI tests of changing track heights by dragging the lines between track headers,
//! including the outer edges: the top of the highest video track and the bottom of the last audio
//! track.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1400.0)));
        // short enough that every track is in view, with empty space above and below them
        d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 24.0, "audioTrackHeight": 24.0}}));
        d.frames(3);
        d
    }

    fn app(&self) -> &FilmcraftApp {
        self.harness.state()
    }

    fn heights(&self) -> (f32, f32) {
        let v = &self.app().ui.timeline;
        (v.video_track_h, v.audio_track_h)
    }

    /// Drag from the middle of the element `id` by `dy` points.
    fn drag(&mut self, id: &str, fy: f32, dy: f32) {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).unwrap_or_else(|| panic!("no element {id}")).clone();
        let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|n| n.as_f64().unwrap() as f32).collect();
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] * fy);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x, "y": y + dy}}));
        self.frames(3);
    }

    fn labels(&self) -> (String, String) {
        let seq = self.app().session.active_sequence().unwrap();
        (format!("V{}", seq.video_tracks.len()), format!("A{}", seq.audio_tracks.len()))
    }
}

#[test]
fn the_top_edge_of_the_highest_video_track_resizes_the_video_tracks() {
    let mut d = Driver::demo();
    let (top, _) = d.labels();
    let (v0, a0) = d.heights();
    // dragging the outer edge up makes the video tracks taller, as the line below it does
    d.drag(&format!("timeline.track.{top}.resizeTop"), 0.5, -15.0);
    let (v1, a1) = d.heights();
    assert!(v1 > v0 + 5.0, "video tracks grow: {v0} -> {v1}");
    assert_eq!(a1, a0, "audio tracks are left alone");
    // and down makes them shorter again
    d.drag(&format!("timeline.track.{top}.resizeTop"), 0.5, 15.0);
    assert!(d.heights().0 < v1 - 5.0);
    // the line below it still works the same way
    let v2 = d.heights().0;
    d.drag(&format!("timeline.track.{top}.resize"), 0.5, -15.0);
    assert!(d.heights().0 > v2 + 5.0);
}

#[test]
fn the_bottom_edge_of_the_last_audio_track_resizes_the_audio_tracks_from_either_side_of_the_line() {
    let mut d = Driver::demo();
    let (_, last) = d.labels();
    let id = format!("timeline.track.{last}.resize");
    let (v0, a0) = d.heights();
    // from just past the line, in the empty space below the last track
    d.drag(&id, 0.9, 15.0);
    let (v1, a1) = d.heights();
    assert!(a1 > a0 + 5.0, "audio tracks grow: {a0} -> {a1}");
    assert_eq!(v1, v0, "video tracks are left alone");
    // and from just inside it
    d.drag(&id, 0.1, -15.0);
    assert!(d.heights().1 < a1 - 5.0);
}

/// Every shape drawn this frame, flattened.
fn flat_shapes(d: &Driver) -> Vec<egui::Shape> {
    fn walk(s: &egui::Shape, out: &mut Vec<egui::Shape>) {
        match s {
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            other => out.push(other.clone()),
        }
    }
    let mut out = Vec::new();
    d.harness.output().shapes.iter().for_each(|c| walk(&c.shape, &mut out));
    out
}

fn rect_of(d: &mut Driver, id: &str) -> egui::Rect {
    let v = d.ok("ui.elements", json!({"prefix": id}));
    let e = v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).unwrap_or_else(|| panic!("no element {id}")).clone();
    let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|n| n.as_f64().unwrap() as f32).collect();
    egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
}

// Regression test for #703: the lines between the timeline's tracks were drawn in the timeline's own
// background colour, so they were invisible, and nothing marked the top of the highest video track.
#[test]
fn timeline_draws_visible_lines_between_tracks_and_above_the_top_video_track() {
    let mut d = Driver::demo();
    let (top, _) = d.labels();
    let separator = d.app().tokens.separator;
    let ruler = rect_of(&mut d, "timeline.ruler");
    let top_edge = rect_of(&mut d, &format!("timeline.track.{top}.resizeTop"));
    let seq = d.app().session.active_sequence().unwrap();
    let tracks = seq.video_tracks.len() + seq.audio_tracks.len();
    // horizontal separator lines across the track area (the headers' own lines start left of the ruler)
    let mut ys: Vec<f32> = flat_shapes(&d)
        .into_iter()
        .filter_map(|s| match s {
            egui::Shape::LineSegment { points, stroke }
                if stroke.color == separator
                    && points[0].y == points[1].y
                    && points[0].x >= ruler.min.x - 1.0
                    && points[1].x - points[0].x > 200.0
                    && points[0].y > ruler.max.y =>
            {
                Some(points[0].y)
            }
            _ => None,
        })
        .collect();
    ys.sort_by(f32::total_cmp);
    ys.dedup_by(|a, b| (*a - *b).abs() < 0.1);
    assert!(ys.len() > tracks, "a line under each of the {tracks} tracks and one above the top video track, found {ys:?}");
    let first = ys[0];
    assert!((first - top_edge.center().y).abs() < 1.5, "the first line ({first}) is at the top edge of the highest video track ({})", top_edge.center().y);
}

// Regression test for #703: the playhead's head spanned the whole ruler and covered the markers and
// the timecode labels; it must be a short head on the tick row at the bottom of the ruler.
#[test]
fn playhead_head_is_short_and_sits_on_the_ruler_tick_row() {
    let mut d = Driver::demo();
    let playhead = d.app().tokens.playhead;
    let ruler = rect_of(&mut d, "timeline.ruler");
    let heads: Vec<egui::Rect> = flat_shapes(&d)
        .into_iter()
        .filter_map(|s| match s {
            egui::Shape::Path(p) if p.fill == playhead && p.points.len() == 5 => Some(egui::Rect::from_points(&p.points)),
            _ => None,
        })
        .filter(|r| r.max.y <= ruler.max.y + 1.0 && r.min.y >= ruler.min.y)
        .collect();
    assert_eq!(heads.len(), 1, "one playhead head over the ruler: {heads:?}");
    let head = heads[0];
    assert!(head.height() <= 14.0, "the head is {} tall, ruler is {}", head.height(), ruler.height());
    assert!(
        head.min.y >= ruler.max.y - 14.0,
        "the head starts at y={}, leaving the ruler's marker and label rows (above y={}) clear",
        head.min.y,
        ruler.max.y - 14.0
    );
}

#[test]
fn footer_slider_and_shift_drag_resize_all_tracks_together() {
    let mut d = Driver::demo();
    d.frames(3);
    let (v0, a0) = (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);

    // 1. Shift+Drag on V1's resize edge scales both video and audio tracks together.
    let edge = rect_of(&mut d, "timeline.track.V1.resize");
    let from = edge.center();
    let to = egui::pos2(from.x, from.y - 20.0);
    let mods = egui::Modifiers::SHIFT;
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(mods));
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: mods });
    d.frames(1);
    for i in 1..=5 {
        let f = i as f32 / 5.0;
        d.harness.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(from.x, from.y + (to.y - from.y) * f)));
        d.frames(1);
    }
    d.harness.input_mut().events.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: mods });
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    d.frames(3);
    let (v1, a1) = (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    assert!(v1 > v0 + 8.0 && a1 > a0 + 8.0, "Shift+Drag grew both video and audio tracks: ({v0},{a0}) -> ({v1},{a1})");

    // 2. Footer + / − buttons step all tracks together.
    let plus = rect_of(&mut d, "timeline.trackHeight.plus");
    d.ok("ui.click", json!({"x": plus.center().x, "y": plus.center().y}));
    d.frames(2);
    let (v2, a2) = (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    assert!(v2 > v1 + 5.0 && a2 > a1 + 5.0, "footer + grew all tracks");

    let minus = rect_of(&mut d, "timeline.trackHeight.minus");
    d.ok("ui.click", json!({"x": minus.center().x, "y": minus.center().y}));
    d.frames(2);
    let (v3, a3) = (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    assert!((v3 - v1).abs() < 1.0 && (a3 - a1).abs() < 1.0, "footer − reversed footer +");

    // 3. Footer Equalize unifies video and audio track heights.
    d.ok("ui.set", json!({"timeline": {"videoTrackHeight": 80.0, "audioTrackHeight": 40.0}}));
    d.frames(2);
    let eq = rect_of(&mut d, "timeline.trackHeight.equalize");
    d.ok("ui.click", json!({"x": eq.center().x, "y": eq.center().y}));
    d.frames(2);
    assert!((d.app().ui.timeline.video_track_h - d.app().ui.timeline.audio_track_h).abs() < 0.5, "Equalize unified video and audio track heights");

    // 4. Footer slider smoothly resizes all tracks together.
    let slider = rect_of(&mut d, "timeline.trackHeight.slider");
    d.ok("ui.click", json!({"x": slider.min.x + slider.width() * 0.8, "y": slider.center().y}));
    d.frames(2);
    let (vs, as_) = (d.app().ui.timeline.video_track_h, d.app().ui.timeline.audio_track_h);
    assert!(vs > 100.0 && (vs - as_).abs() < 0.5, "footer slider resized all tracks together: {vs} / {as_}");
}
