//! Headless UI tests of trimming in the Timeline (#259): a press acts on what was under the
//! pointer when the button went down, the side of a cut picks the clip, and the cursor,
//! `ui.timeline.hit` and the press agree. The real `FilmcraftApp` under `egui_kittest` with the
//! demo project, the pointer moving a few pixels per frame as a mouse does.

use crate::support::{Drive, Launch, driver, pointer_drag};
use egui::{CursorIcon, Pos2, pos2};
use filmcraft_project::ClipId;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

/// Two clips of the demo project that share a cut on V1.
const CITY: &str = "City_Night_Drive.mp4";
const DUNES: &str = "Desert_Dunes.mp4";

driver!(Driver);

impl Driver {
    fn app(&self) -> &FilmcraftApp {
        self.harness.state()
    }

    /// Press at `from`, move to `to` over `steps` frames (as a mouse does), release.
    fn drag(&mut self, from: Pos2, to: Pos2, steps: usize) {
        pointer_drag(self, from, to, steps);
    }

    /// Move the pointer to `at` with no button down, and let the Timeline react.
    fn hover(&mut self, at: Pos2) {
        self.harness.input_mut().events.push(egui::Event::PointerMoved(at));
        self.frames(2);
    }

    /// The cursor the last frame asked for.
    fn cursor(&self) -> CursorIcon {
        self.harness.output().platform_output.cursor_icon
    }

    /// Screen rect (x, y, w, h) of the element with exactly this automation key.
    fn key_rect(&mut self, key: &str) -> [f32; 4] {
        let els = self.ok("ui.elements", json!({"prefix": key}));
        let el = els.as_array().expect("elements").iter().find(|e| e["id"] == key).unwrap_or_else(|| panic!("no {key}: {els}")).clone();
        let r: Vec<f32> = el["rect"].as_array().expect("rect").iter().map(|v| v.as_f64().expect("number") as f32).collect();
        [r[0], r[1], r[2], r[3]]
    }

    /// The clip named `name` on V1.
    fn v1_clip(&self, name: &str) -> u64 {
        let seq = self.app().session.active_sequence().expect("sequence");
        seq.video_tracks[0].items.iter().find(|i| i.name == name).unwrap_or_else(|| panic!("no {name} on V1")).id.0
    }

    /// A clip's (start, end) in ticks.
    fn span(&self, clip: u64) -> (i64, i64) {
        let seq = self.app().session.active_sequence().expect("sequence");
        let (_, it) = seq.find_item(ClipId(clip)).expect("clip");
        (it.start.0, it.end().0)
    }

    /// Screen x of a clip's In and Out edges, and a y 8 px below the top of its track: the band
    /// where edges are grabbed, above the lower part of a track where a transition on a cut takes
    /// the press (the demo has one on the City_Night_Drive / Desert_Dunes cut).
    fn edges(&mut self, clip: u64) -> (f32, f32, f32) {
        // `ui.timeline.locate` answers with points 2 px inside the edges
        let i = self.ok("ui.timeline.locate", json!({"clip": clip, "edge": "in"}));
        let o = self.ok("ui.timeline.locate", json!({"clip": clip, "edge": "out"}));
        let f = |v: &Value, k: &str| v[k].as_f64().expect("number") as f32;
        let id = format!("timeline.clip.{clip}");
        let els = self.ok("ui.elements", json!({"prefix": id}));
        let el = els.as_array().expect("elements").iter().find(|e| e["id"] == id.as_str()).unwrap_or_else(|| panic!("no {id}: {els}")).clone();
        let top = el["rect"][1].as_f64().expect("rect") as f32;
        (f(&i, "x") - 2.0, f(&o, "x") + 2.0, top + 8.0)
    }

    /// Ticks per screen pixel, from a clip's length on screen.
    fn ticks_per_px(&mut self, clip: u64) -> f64 {
        let (s, e) = self.span(clip);
        let (x0, x1, _) = self.edges(clip);
        (e - s) as f64 / f64::from(x1 - x0)
    }

    /// One frame of the sequence, in ticks.
    fn frame(&self) -> i64 {
        self.app().session.active_sequence().expect("sequence").settings.frame_rate.frame_duration().0
    }

    fn undo_steps(&self) -> usize {
        self.app().session.history.undo.len()
    }
}

/// #259: grabbing a clip's Out edge 3 px inside and dragging inward trims it, by as far as the
/// pointer moved. The drag is recognised only once the pointer has moved past egui's 6 pt drag
/// threshold, about 10 px inside the clip and so outside the 7 px edge zone, where the clip used to
/// be selected and moved instead.
#[test]
fn dragging_an_out_edge_inward_trims_the_clip() {
    let mut d = Driver::demo_snap_off();
    let city = d.v1_clip(CITY);
    let (x0, x1, y) = d.edges(city);
    let (s0, e0) = d.span(city);
    let (tpp, frame, undo0) = (d.ticks_per_px(city), d.frame(), d.undo_steps());
    let by = ((x1 - x0) / 4.0).round();
    d.drag(pos2(x1 - 3.0, y), pos2(x1 - 3.0 - by, y), by as usize);
    let (s1, e1) = d.span(city);
    assert_eq!(s1, s0, "the In edge stayed: trimmed, not moved");
    assert!(e1 < e0, "the Out edge moved in: {e0} → {e1}");
    let want = f64::from(by) * tpp;
    assert!(((e0 - e1) as f64 - want).abs() <= frame as f64, "the edge moved {} ticks for {by} px ({want} ticks) ± a frame ({frame})", e0 - e1);
    assert_eq!(d.undo_steps(), undo0 + 1, "one undo step");
}

/// Just right of a cut the clip on the right is grabbed: its In edge trims, and the clip on the
/// left stays as it was. The left clip's Out edge used to claim both sides of the cut.
#[test]
fn right_of_a_cut_trims_the_right_clip() {
    let mut d = Driver::demo_snap_off();
    let (city, dunes) = (d.v1_clip(CITY), d.v1_clip(DUNES));
    assert_eq!(d.span(city).1, d.span(dunes).0, "the demo's City_Night_Drive and Desert_Dunes share a cut");
    let (cut, _, y) = d.edges(dunes);
    let (city0, (s0, e0)) = (d.span(city), d.span(dunes));
    d.drag(pos2(cut + 3.0, y), pos2(cut + 43.0, y), 40);
    let (s1, e1) = d.span(dunes);
    assert!(s1 > s0, "Desert_Dunes' In edge moved right: {s0} → {s1}");
    assert_eq!(e1, e0, "Desert_Dunes' Out edge stayed: trimmed, not moved");
    assert_eq!(d.span(city), city0, "City_Night_Drive is untouched");
}

/// A click that wobbles out of a clip's edge zone, by less than the framework's click slop (the
/// theme's `size.hit.slop`, so still a click), selects the edit point that was pressed. It used to
/// be hit-tested where the button came up, inside the clip and outside the edge zone, and selected
/// the clip.
#[test]
fn a_wobbly_click_on_an_edge_selects_the_edit_point() {
    let mut d = Driver::demo_snap_off();
    let city = d.v1_clip(CITY);
    let st = &mut d.harness.state_mut().session.state;
    st.selection.clear();
    st.edit_points.clear();
    let (_, x1, y) = d.edges(city);
    // Going in from the Out edge, the first point where a press grabs the clip rather than its edge.
    let mut inner = None;
    for i in 1..80 {
        let x = x1 - i as f32 * 0.5;
        if d.ok("ui.timeline.hit", json!({"x": x, "y": y}))["edge"].is_null() {
            inner = Some(x);
            break;
        }
    }
    let inner = inner.expect("the Out edge zone ends inside City_Night_Drive");
    // A 2 px wobble: under the 3 pt slop every craft theme sets.
    let (press, release) = (inner + 1.0, inner - 1.0);
    let hit = d.ok("ui.timeline.hit", json!({"x": press, "y": y}));
    assert!(hit["clip"] == city && hit["edge"] == "Out", "the press is on City_Night_Drive's Out edge: {hit}");
    d.drag(pos2(press, y), pos2(release, y), 3);
    let st = &d.app().session.state;
    assert!(st.edit_points.iter().any(|e| e.clip == ClipId(city) && e.out), "City_Night_Drive's Out edge is the edit point: {:?}", st.edit_points);
    assert!(!st.selection.contains(&ClipId(city)), "the clip is not selected");
    assert!(!d.app().session.trimming(), "selection alone leaves the Program Monitor visible");
}

/// #3085: the timeline gesture and Trim Monitor button keep picture and sound synchronized: click
/// a real rolling edge, then the Trim Monitor's +1 button; linked sound follows exactly once.
#[test]
fn trim_monitor_button_rolls_linked_audio_once() {
    let mut d = Driver::demo_snap_off();
    let rate = d.app().session.sequence_rate();
    let video = ClipId(d.v1_clip(CITY));
    let q = d.app().session.active_sequence().unwrap();
    let picture = q.find_item(video).unwrap().1;
    let audio = q.audio_tracks[0].items.iter().find(|i| i.link.is_some() && i.link == picture.link).unwrap().id;
    let cut = picture.end();
    d.exec("tool.rolling", json!({}));
    d.frames(4);
    let (_, x, y) = d.edges(video.0);
    d.drag(pos2(x - 2.0, y), pos2(x - 2.0, y), 1);
    let points = &d.app().session.state.edit_points;
    assert_eq!(points.len(), 2, "both linked edges selected: {points:?}");
    assert!(points.iter().any(|e| e.clip == audio));
    d.exec("trim.edit", json!({}));
    let before = d.app().session.project.clone();
    d.ok("ui.click", json!({"id": "trimMonitor.forward"}));
    d.frames(4);
    for clip in [video, audio] {
        assert_eq!(d.span(clip.0).1, (cut + rate.frame_duration()).0);
    }
    let after = d.app().session.project.clone();
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.app().session.project, *before);
    d.exec("edit.redo", json!({}));
    assert_eq!(*d.app().session.project, *after);
}

/// A moved clip stays under the point it was grabbed by. It used to lag behind the pointer by the
/// distance egui waits before it calls a press a drag.
#[test]
fn a_moved_clip_follows_the_pointer_from_where_it_was_grabbed() {
    let mut d = Driver::demo_snap_off();
    let city = d.v1_clip(CITY);
    let (x0, x1, y) = d.edges(city);
    let (s0, _) = d.span(city);
    let (tpp, frame) = (d.ticks_per_px(city), d.frame());
    let mid = (x0 + x1) / 2.0;
    d.drag(pos2(mid, y), pos2(mid + 120.0, y), 30);
    let (s1, _) = d.span(city);
    let want = 120.0 * tpp;
    assert!(((s1 - s0) as f64 - want).abs() <= frame as f64, "moved {} ticks for 120 px ({want} ticks) ± a frame ({frame})", s1 - s0);
}

/// The cursor, `ui.timeline.hit` and the press agree on what is under the pointer: just left of
/// a cut the left clip's Out edge, just right of it the right clip's In edge, mid-clip no edge.
/// A drag from each point moves the edge the probe named and no other.
#[test]
fn cursor_hit_test_and_press_agree_at_a_cut() {
    let mut d = Driver::demo_snap_off();
    let (city, dunes) = (d.v1_clip(CITY), d.v1_clip(DUNES));
    let (x0, _, _) = d.edges(city);
    let (cut, _, y) = d.edges(dunes);
    let hit = |d: &mut Driver, x: f32, mods: Value| d.ok("ui.timeline.hit", json!({"x": x, "y": y, "modifiers": mods}));
    for (x, clip, edge) in [(cut - 3.0, city, "Out"), (cut + 3.0, dunes, "In")] {
        d.hover(pos2(x, y));
        assert_eq!(d.cursor(), CursorIcon::ResizeHorizontal, "edge cursor at x {x}");
        let h = hit(&mut d, x, json!({}));
        assert_eq!((h["clip"].as_u64(), h["edge"].as_str(), h["kind"].as_str()), (Some(clip), Some(edge), Some("trim")), "at x {x}: {h}");
        let round_trip = d.ok("ui.timeline.locate", json!({"clip": h["clip"], "edge": h["edge"]}));
        let lower_case = d.ok("ui.timeline.locate", json!({"clip": clip, "edge": edge.to_ascii_lowercase()}));
        assert_eq!(round_trip, lower_case, "locate accepts the edge returned by hit");
        let h = hit(&mut d, x, json!({"command": true}));
        assert_eq!(h["kind"], "ripple", "Cmd at x {x}: {h}");
    }
    let mid = (x0 + cut) / 2.0;
    d.hover(pos2(mid, y));
    assert_eq!(d.cursor(), CursorIcon::Default, "no edge cursor mid-clip");
    let h = hit(&mut d, mid, json!({}));
    assert_eq!((h["clip"].as_u64(), h["kind"].clone()), (Some(city), Value::Null), "mid-clip: {h}");

    // the press grabs what the probe named: a fresh timeline per edge, since a trim moves the cut
    for (side, inward) in [(-3.0_f32, -30.0_f32), (3.0, 30.0)] {
        let mut d = Driver::demo_snap_off();
        let (city, dunes) = (d.v1_clip(CITY), d.v1_clip(DUNES));
        let (cut, _, y) = d.edges(dunes);
        let (city0, dunes0) = (d.span(city), d.span(dunes));
        d.ok("ui.drag", json!({"from": {"x": cut + side, "y": y}, "to": {"x": cut + side + inward, "y": y}, "steps": 20}));
        d.frames(2);
        let (city1, dunes1) = (d.span(city), d.span(dunes));
        if side < 0.0 {
            assert!(
                city1.1 < city0.1 && city1.0 == city0.0 && dunes1 == dunes0,
                "left of the cut the left clip's Out edge moved: {city0:?} {city1:?} {dunes0:?} {dunes1:?}"
            );
        } else {
            assert!(
                dunes1.0 > dunes0.0 && dunes1.1 == dunes0.1 && city1 == city0,
                "right of the cut the right clip's In edge moved: {city0:?} {city1:?} {dunes0:?} {dunes1:?}"
            );
        }
    }
}

#[test]
fn locating_a_one_frame_clip_returns_points_that_hit_its_edges() {
    let mut d = Driver::demo_snap_off();
    let clip = d.v1_clip(CITY);
    let frame = d.frame();
    let session = &mut d.harness.state_mut().session;
    let active = session.state.active_sequence.unwrap();
    let sequence = std::sync::Arc::make_mut(&mut session.project).sequence_mut(active).unwrap();
    sequence.find_item_mut(ClipId(clip)).unwrap().1.duration = filmcraft_time::Tick(frame);
    d.frames(3);
    let (_, _, y) = d.edges(clip);
    for edge in ["In", "Out"] {
        let located = d.ok("ui.timeline.locate", json!({"clip": clip, "edge": edge}));
        let hit = d.ok("ui.timeline.hit", json!({"x": located["x"], "y": y}));
        assert_eq!((hit["clip"].as_u64(), hit["edge"].as_str()), (Some(clip), Some(edge)), "one-frame clip, {edge}: {hit}");
    }
}

/// A caption's Out edge, grabbed 2 px inside and dragged inward, trims the caption. The gesture
/// used to be decided where the drag was recognised, about 9 px inside (2 px plus egui's 6 pt drag
/// threshold), past the 5 px edge zone, so the caption moved.
#[test]
fn dragging_a_caption_edge_inward_trims_it() {
    let mut d = Driver::demo_snap_off();
    let id = d.exec("captions.add", json!({"seconds": 2.0, "durationSeconds": 2.0}))["caption"].as_u64().expect("caption id");
    d.frames(4);
    let name = format!("timeline.caption.{id}");
    let els = d.ok("ui.elements", json!({"prefix": name}));
    let el = els.as_array().expect("elements").iter().find(|e| e["id"] == name.as_str()).unwrap_or_else(|| panic!("no {name}: {els}")).clone();
    let r: Vec<f32> = el["rect"].as_array().expect("rect").iter().map(|v| v.as_f64().expect("number") as f32).collect();
    let (x1, y) = (r[0] + r[2], r[1] + r[3] / 2.0);
    let span = |d: &Driver| {
        let seq = d.app().session.active_sequence().expect("sequence");
        let (_, c) = seq.find_caption(ClipId(id)).expect("caption");
        (c.start.0, c.end().0)
    };
    let (s0, e0) = span(&d);
    d.drag(pos2(x1 - 2.0, y), pos2(x1 - 32.0, y), 30);
    let (s1, e1) = span(&d);
    assert_eq!(s1, s0, "the caption's start stayed: trimmed, not moved");
    assert!(e1 < e0, "the caption's end moved in: {e0} → {e1}");
}

/// Screen rect (x, y, w, h) of a caption block.
fn caption_rect(d: &mut Driver, id: u64) -> [f32; 4] {
    let name = format!("timeline.caption.{id}");
    let els = d.ok("ui.elements", json!({"prefix": name}));
    let el = els.as_array().expect("elements").iter().find(|e| e["id"] == name.as_str()).unwrap_or_else(|| panic!("no {name}: {els}")).clone();
    let r: Vec<f32> = el["rect"].as_array().expect("rect").iter().map(|v| v.as_f64().expect("number") as f32).collect();
    [r[0], r[1], r[2], r[3]]
}

/// A caption's (start, end) in ticks.
fn caption_span(d: &Driver, id: u64) -> (i64, i64) {
    let seq = d.app().session.active_sequence().expect("sequence");
    let (_, c) = seq.find_caption(ClipId(id)).expect("caption");
    (c.start.0, c.end().0)
}

fn add_caption(d: &mut Driver, start: i64, seconds: f64) -> u64 {
    let id = d.exec("captions.add", json!({"time": start, "durationSeconds": seconds}))["caption"].as_u64().expect("caption id");
    d.frames(4);
    id
}

/// Desert_Dunes, its In point (the cut with City_Night_Drive) and one second, in ticks.
fn dunes_cut(d: &Driver) -> (u64, i64, i64) {
    let dunes = d.v1_clip(DUNES);
    let sec = filmcraft_time::Tick::from_seconds_f64(1.0).0;
    let cut = d.span(dunes).0;
    assert!(cut >= 2 * sec, "the demo's cut is at least 2 s in");
    (dunes, cut, sec)
}

/// A caption ending a second before the cut, its Out edge dragged to 4 px short of the cut:
/// returns the caption's end and the cut.
fn trim_caption_out_near_the_cut(snapping: bool) -> (i64, i64) {
    let mut d = Driver::demo_snap_off();
    d.exec("sequence.snap", json!({"on": snapping}));
    let (dunes, cut, sec) = dunes_cut(&d);
    let id = add_caption(&mut d, cut - 2 * sec, 1.0);
    let r = caption_rect(&mut d, id);
    let (x1, y) = (r[0] + r[2], r[1] + r[3] / 2.0);
    let (cut_x, _, _) = d.edges(dunes);
    // grabbed 2 px inside, so the edge ends 2 px right of the pointer
    d.drag(pos2(x1 - 2.0, y), pos2(cut_x - 4.0 - 2.0, y), 40);
    (caption_span(&d, id).1, cut)
}

/// #2192: with snapping on, a caption's edge trimmed close to a clip's edge lands on it, as a
/// clip's does; with snapping off the same drag stops where the pointer does.
#[test]
fn a_trimmed_caption_edge_snaps_to_a_cut() {
    let (end, cut) = trim_caption_out_near_the_cut(true);
    assert_eq!(end, cut, "the caption's Out edge snapped to the cut");
    let (end, cut) = trim_caption_out_near_the_cut(false);
    assert_ne!(end, cut, "with snapping off the same drag stops short of the cut");
}

/// Two one-second captions inside Desert_Dunes, the later one dragged left until its start is
/// 4 px after the earlier one's end: returns that start and that end.
fn move_caption_near_another(snapping: bool) -> (i64, i64) {
    let mut d = Driver::demo_snap_off();
    d.exec("sequence.snap", json!({"on": snapping}));
    let (_, cut, sec) = dunes_cut(&d);
    let first = add_caption(&mut d, cut + 2 * sec, 1.0);
    let second = add_caption(&mut d, cut + 4 * sec, 1.0);
    let (a, b) = (caption_rect(&mut d, first), caption_rect(&mut d, second));
    let from = pos2(b[0] + b[2] / 2.0, b[1] + b[3] / 2.0);
    let by = b[0] - (a[0] + a[2]) - 4.0;
    d.drag(from, pos2(from.x - by, from.y), 40);
    (caption_span(&d, second).0, caption_span(&d, first).1)
}

/// #2192: with snapping on, a moved caption snaps to another caption's edge.
#[test]
fn a_moved_caption_snaps_to_another_caption() {
    let (start, end) = move_caption_near_another(true);
    assert_eq!(start, end, "the moved caption starts where the other one ends");
    let (start, end) = move_caption_near_another(false);
    assert_ne!(start, end, "with snapping off the same drag stops short of the other caption");
}

/// #653: an Out edge dragged far past the end of the clip's media stops there while the drag is
/// still in progress, at the same place the trim lands on release. It used to follow the pointer
/// past the media and then jump back when the button came up.
#[test]
fn an_edge_dragged_past_the_media_stops_at_its_end() {
    let mut d = Driver::demo_snap_off();
    let last = d.app().session.active_sequence().expect("sequence").video_tracks[0].items.last().expect("a clip on V1").id.0;
    let (_, x1, y) = d.edges(last);
    let (_, e0) = d.span(last);
    let far = filmcraft_time::Tick(3600 * filmcraft_time::TICKS_PER_SECOND);
    let limit = filmcraft_engine::commands::trim_delta(&d.app().session, ClipId(last), filmcraft_edit::Edge::Out, filmcraft_edit::TrimMode::Regular, far)
        .expect("limit");
    let (from, to) = (pos2(x1 - 3.0, y), pos2(x1 + 300.0, y));
    let push = |d: &mut Driver, e: egui::Event| d.harness.input_mut().events.push(e);
    push(&mut d, egui::Event::PointerMoved(from));
    d.frames(1);
    push(&mut d, egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    d.frames(1);
    for i in 1..=60 {
        push(&mut d, egui::Event::PointerMoved(from + (to - from) * (i as f32 / 60.0)));
        d.frames(1);
    }
    assert!(d.app().tl.preview.is_running(), "the trim is still running");
    assert_eq!(d.app().tl.preview.delta(ClipId(last)), Some(limit), "the dragged edge stops at the end of the media");
    push(&mut d, egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    d.frames(2);
    assert_eq!(d.span(last).1, e0 + limit.0, "released where it was shown");
}

/// With the Rolling Edit tool, a cut dragged far past the end of the right clip stops while the
/// drag is still in progress, at the same place the roll lands on release.
#[test]
fn a_cut_rolled_past_its_limit_stops_there() {
    let mut d = Driver::demo_snap_off();
    let (city, dunes) = (d.v1_clip(CITY), d.v1_clip(DUNES));
    d.ok("ui.menu.invoke", json!({"id": "tool.rolling"}));
    let (cut, x1, y) = d.edges(dunes);
    let (_, e0) = d.span(city);
    let far = filmcraft_time::Tick(3600 * filmcraft_time::TICKS_PER_SECOND);
    let limit = filmcraft_engine::commands::roll_delta(&d.app().session, ClipId(city), ClipId(dunes), far).expect("limit");
    assert!(filmcraft_time::Tick::ZERO < limit && limit < far, "the roll has a limit: {limit:?}");
    let (from, to) = (pos2(cut + 3.0, y), pos2(x1 + 100.0, y));
    let push = |d: &mut Driver, e: egui::Event| d.harness.input_mut().events.push(e);
    push(&mut d, egui::Event::PointerMoved(from));
    d.frames(1);
    push(&mut d, egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    d.frames(1);
    for i in 1..=60 {
        push(&mut d, egui::Event::PointerMoved(from + (to - from) * (i as f32 / 60.0)));
        d.frames(1);
    }
    assert!(d.app().tl.preview.is_running(), "the roll is still running");
    // the press is on the right clip's In edge; both clips of the roll carry the one delta
    let rolled = d.app().tl.preview.delta(ClipId(dunes)).or(d.app().tl.preview.delta(ClipId(city)));
    assert_eq!(rolled, Some(limit), "the rolled cut stops at the roll's limit");
    push(&mut d, egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    d.frames(2);
    assert_eq!(d.span(city).1, e0 + limit.0, "released where it was shown");
    assert_eq!(d.span(dunes).0, e0 + limit.0);
}

/// Dragging a picture in the Trim Monitor must not deadlock: the shift bookkeeping used to call
/// `drag_delta()` inside `data_mut()`, and both take egui's non-reentrant context write-lock, so
/// the drag froze the whole app on its first recognised frame (the delta is read before locking
/// now). The drag commits one normal trim on release.
#[test]
fn dragging_in_the_trim_monitor_trims_without_hanging() {
    let mut d = Driver::demo_snap_off();
    let city = d.v1_clip(CITY);
    d.exec("trim.selectEditPoint", json!({"clip": city, "edge": "out", "kind": "trim"}));
    d.frames(2);
    // the Program panel shows the two-up Trim Monitor once an edit point is selected
    let els = d.ok("ui.elements", json!({"prefix": "trimMonitor."}));
    let out =
        els.as_array().expect("elements").iter().find(|e| e["id"] == "trimMonitor.outgoing").unwrap_or_else(|| panic!("trim monitor not shown: {els}")).clone();
    let r: Vec<f32> = out["rect"].as_array().expect("rect").iter().map(|v| v.as_f64().expect("number") as f32).collect();
    let (cx, cy) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    // about 66 px of drag = the 6 pt threshold + 60 px of motion, at 6 px per frame;
    // inward (left) trims into the clip's media, outward would clamp at the seamless cut
    let (_, e0) = d.span(city);
    d.drag(pos2(cx, cy), pos2(cx - 66.0, cy), 33);
    let (_, e1) = d.span(city);
    let frames = (e1 - e0) / d.frame();
    assert!(e1 < e0, "the Out edge moved in by {} frames", frames.abs());
    assert!((6..=14).contains(&-frames), "about 11 frames expected for 60 px at 6 px/frame, moved {}", frames.abs());
}

fn locked_move_keeps_the_original_preview(audio: bool, destination: bool, linked_partner: bool, edge: Option<&str>) {
    let mut d = Driver::demo_snap_off();
    d.exec("sequence.linkedSelection", json!({"on": linked_partner}));
    let seq = d.app().session.active_sequence().unwrap();
    let tracks = if audio { &seq.audio_tracks } else { &seq.video_tracks };
    let clip = tracks[0].items[0].id;
    let locked = if linked_partner { seq.audio_tracks[0].id } else { tracks[usize::from(destination)].id };
    d.exec("timeline.setTrack", json!({"track": locked.0, "locked": true}));
    d.frames(3);
    let prefix = format!("timeline.clip.{}", clip.0);
    let original = d.ok("ui.elements", json!({"prefix": prefix}))[0]["rect"].clone();
    let r = original.as_array().unwrap();
    let from = pos2(r[0].as_f64().unwrap() as f32 + r[2].as_f64().unwrap() as f32 * 0.5, r[1].as_f64().unwrap() as f32 + 8.0);
    let from = if let Some(edge) = edge {
        let point = d.ok("ui.timeline.locate", json!({"clip": clip.0, "edge": edge}));
        pos2(point["x"].as_f64().unwrap() as f32, from.y)
    } else {
        from
    };
    let mut to = from + egui::vec2(60.0, 0.0);
    if destination {
        let label = if audio { "A2" } else { "V2" };
        let rows = d.ok("ui.elements", json!({"prefix": format!("timeline.track.{label}.target")}));
        let y = &rows[0]["rect"];
        to.y = (y[1].as_f64().unwrap() + y[3].as_f64().unwrap() * 0.5) as f32;
    }
    let before = d.app().session.project.clone();
    let undo = d.app().session.history.undo.len();
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    d.frames(1);
    for i in 1..=8 {
        d.harness.input_mut().events.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        d.frames(1);
    }
    d.frames(2);
    let elements = d.ok("ui.elements", json!({"prefix": prefix}));
    assert_eq!(elements[0]["rect"], original, "a prohibited move never previews a displaced clip");
    assert_eq!(d.cursor(), CursorIcon::NotAllowed);
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    d.frames(2);
    assert_eq!(serde_json::to_value(&*d.app().session.project).unwrap(), serde_json::to_value(&*before).unwrap());
    assert_eq!(d.app().session.history.undo.len(), undo);
}

#[test]
fn locked_sources_do_not_preview_a_move() {
    for audio in [false, true] {
        locked_move_keeps_the_original_preview(audio, false, false, None);
    }
}
#[test]
fn locked_destinations_do_not_preview_a_move() {
    for audio in [false, true] {
        locked_move_keeps_the_original_preview(audio, true, false, None);
    }
}
#[test]
fn a_locked_linked_partner_prevents_the_move_preview() {
    locked_move_keeps_the_original_preview(false, false, true, None);
}

#[test]
fn locked_edges_do_not_preview_a_trim() {
    for audio in [false, true] {
        for edge in ["in", "out"] {
            locked_move_keeps_the_original_preview(audio, false, false, Some(edge));
        }
    }
}

fn move_existing_clip_to_a_new_track(audio: bool, linked: bool) {
    let mut d = Driver::demo_snap_off();
    d.exec("sequence.linkedSelection", json!({"on": linked}));
    d.exec("sequence.snap", json!({"on": false}));
    d.ok("ui.set", json!({"timeline":{"videoTrackHeight":32,"audioTrackHeight":32}}));
    d.frames(6);
    let q = d.app().session.active_sequence().unwrap();
    let tracks = if audio { &q.audio_tracks } else { &q.video_tracks };
    let count = tracks.len();
    let clip = tracks[0].items[0].id;
    let original = q.find_item(clip).unwrap().1.clone();
    let other = if audio { &q.video_tracks } else { &q.audio_tracks };
    let other_count = other.len();
    let partner = linked.then(|| {
        assert!(original.link.is_some());
        other.iter().flat_map(|t| &t.items).find(|i| i.link == original.link).unwrap().clone()
    });
    let prefix = if audio { 'A' } else { 'V' };
    let row = d.key_rect(&format!("timeline.track.{prefix}1"));
    let outer = d.key_rect(&format!("timeline.track.{prefix}{count}"));
    let clip_rect = d.key_rect(&format!("timeline.clip.{}", clip.0));
    let from = egui::pos2(clip_rect[0] + clip_rect[2] / 2.0, row[1] + 8.0);
    // Below the last audio track, the drop lands in the empty band above the Mix row, whose
    // volume field sits inside it; above the top video track it is the band over V-top.
    let tracks_rect = d.key_rect("timeline.tracks");
    let mix_top = d.key_rect("timeline.mix.volume")[1];
    let outer_bottom = outer[1] + outer[3];
    let to = egui::pos2(from.x, if audio { (outer_bottom + 8.0).min((outer_bottom + mix_top) / 2.0) } else { outer[1] - 8.0 });
    assert!(!audio || outer_bottom < mix_top, "room below the last audio track: {outer:?} vs {mix_top}");
    assert!(to.y > tracks_rect[1] && to.y < tracks_rect[1] + tracks_rect[3], "the drop point is inside the tracks");
    let before = d.app().session.project.clone();
    let undo = d.app().session.history.undo.len();
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    d.frames(1);
    for i in 1..=12 {
        d.harness.input_mut().events.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 12.0)));
        d.frames(1);
    }
    // A frame updates the gesture, then the next frame paints its destination.
    d.frames(2);
    let preview = d.ok("ui.elements", json!({"prefix":format!("timeline.newTrackPreview.{}",clip.0)}));
    assert_eq!(preview.as_array().unwrap().len(), 1, "new destination is shown during the drag");
    assert_eq!(*d.app().session.project, *before);
    assert_eq!(d.app().session.history.undo.len(), undo);
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    d.frames(2);
    let q = d.app().session.active_sequence().unwrap();
    let tracks = if audio { &q.audio_tracks } else { &q.video_tracks };
    assert_eq!(tracks.len(), count + 1, "drop creates a new outer track");
    assert_eq!(q.find_item(clip).unwrap().0, tracks.last().unwrap().id);
    assert_eq!(q.find_item(clip).unwrap().1, &original);
    let other = if audio { &q.video_tracks } else { &q.audio_tracks };
    assert_eq!(other.len(), other_count + usize::from(linked));
    if let Some(partner) = partner {
        assert_eq!(q.find_item(partner.id).unwrap().0, other.last().unwrap().id);
        assert_eq!(q.find_item(partner.id).unwrap().1, &partner);
    }
    assert_eq!(d.app().session.history.undo.len(), undo + 1);
    let after = d.app().session.project.clone();
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.app().session.project, *before);
    d.exec("edit.redo", json!({}));
    assert_eq!(*d.app().session.project, *after);
}

#[test]
fn existing_video_clip_drag_above_tracks_adds_a_track() {
    move_existing_clip_to_a_new_track(false, false);
}

#[test]
fn existing_audio_clip_drag_below_tracks_adds_a_track() {
    move_existing_clip_to_a_new_track(true, false);
}

#[test]
fn linked_video_drag_adds_video_and_audio_tracks() {
    move_existing_clip_to_a_new_track(false, true);
}

#[test]
fn linked_audio_drag_adds_audio_and_video_tracks() {
    move_existing_clip_to_a_new_track(true, true);
}

/// #3300: with Alt held, dragging the edge of one side of a linked clip trims only that side; the
/// linked audio keeps its range. Without Alt the partner still follows.
#[test]
fn alt_dragging_an_edge_trims_only_that_side_of_a_link() {
    for alt in [true, false] {
        let mut d = Driver::demo_snap_off();
        let seq = d.app().session.active_sequence().expect("sequence");
        let (video, sound) = seq.video_tracks[0]
            .items
            .iter()
            .find_map(|v| {
                let a = seq.audio_tracks.iter().flat_map(|t| &t.items).find(|a| v.link.is_some() && a.link == v.link)?;
                Some((v.id.0, a.id.0))
            })
            .expect("a linked clip on V1");
        let (v0, a0) = (d.span(video), d.span(sound));
        let (_, x1, y) = d.edges(video);
        d.ok("ui.drag", json!({"from": {"x": x1 - 3.0, "y": y}, "to": {"x": x1 - 63.0, "y": y}, "steps": 20, "modifiers": {"alt": alt}}));
        d.frames(2);
        let v1 = d.span(video);
        assert_eq!(v1.0, v0.0, "alt={alt}: the In point stays");
        assert!(v1.1 < v0.1, "alt={alt}: the video's Out edge was trimmed: {v0:?} -> {v1:?}");
        if alt {
            assert_eq!(d.span(sound), a0, "Alt-trim leaves the linked audio alone");
        } else {
            assert_eq!(d.span(sound).1, a0.1 - (v0.1 - v1.1), "the linked audio follows a plain trim");
        }
    }
}

#[test]
fn double_click_on_a_clip_body_still_opens_its_source() {
    let mut d = Driver::demo_snap_off();
    let clip = d.v1_clip(CITY);
    let source = d.app().session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.item;
    d.harness.state_mut().session.state.source_item = None;
    let (left, right, y) = d.edges(clip);
    let at = pos2((left + right) / 2.0, y);
    d.drag(at, at, 1);
    assert_eq!(d.app().session.state.source_item, None);
    d.drag(at, at, 1);
    assert_eq!(d.app().session.state.source_item, Some(source));
    assert!(!d.app().session.trimming());
}

#[test]
fn selection_tool_rolls_the_center_grab_without_entering_trim_mode() {
    let mut d = Driver::demo_snap_off();
    d.harness.state_mut().session.prefs.trim.selection_tool_roll_ripple = true;
    d.frames(2);
    let left = d.v1_clip(CITY);
    let right = d.v1_clip(DUNES);
    let before_left = d.span(left);
    let before_right = d.span(right);
    let (cut, _, y) = d.edges(right);
    assert_eq!(d.ok("ui.timeline.hit", json!({"x": cut, "y": y}))["kind"], "roll");
    d.drag(pos2(cut, y), pos2(cut + 30.0, y), 20);
    let after_left = d.span(left);
    let after_right = d.span(right);
    assert!(after_left.1 > before_left.1);
    assert_eq!(after_left.1, after_right.0, "the clips still share the cut");
    assert_eq!((after_left.0, after_right.1), (before_left.0, before_right.1), "the outer edges stay put");
    assert!(!d.app().session.trimming());
}

#[test]
fn trim_mode_toggles_and_leaves_space_for_normal_playback() {
    let mut d = Driver::demo_snap_off();
    let clip = d.v1_clip(CITY);
    d.exec("trim.selectEditPoint", json!({"clip": clip, "edge": "out", "kind": "roll", "trimMode": false}));
    assert!(!d.app().session.trimming());
    d.click("timeline.toggle.trimMode");
    assert!(d.app().session.trimming(), "the toolbar opens the selected cut");

    // Move keyboard focus from the toggle button to the monitor, where Space is transport.
    d.ok("ui.set", json!({"focused": "Program"}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(3);
    assert!(d.app().session.trim_play.around.is_some(), "Space loops around the cut");
    d.ok("ui.key", json!({"key": "Shift+T"}));
    assert!(!d.app().session.trimming(), "the shortcut toggles Trim Mode off");
    assert!(d.app().session.trim_play.around.is_none(), "the trim loop ended");
    let resume = d.app().session.playhead();
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(3);
    assert!(d.app().playback.playing, "Space now starts ordinary playback");
    assert!(d.app().session.playhead() >= resume, "ordinary playback does not jump back to trim preroll");
}

#[test]
fn double_click_opens_trim_mode_and_timeline_background_leaves_it() {
    let mut d = Driver::demo_snap_off();
    let clip = d.v1_clip(CITY);
    let (_, x, y) = d.edges(clip);
    let at = pos2(x - 2.0, y);
    d.harness.state_mut().session.state.source_item = None;
    d.drag(at, at, 1);
    assert!(!d.app().session.trimming(), "a single click only selects");
    d.drag(at, at, 1);
    assert!(d.app().session.trimming(), "a double-click opens the cut");
    assert_eq!(d.app().session.state.source_item, None);

    let selected = d.app().session.state.edit_points.clone();
    let (other_cut, _, y) = d.edges(clip);
    let other = pos2(other_cut + 2.0, y);
    d.drag(other, other, 1);
    assert!(d.app().session.trimming(), "a click on another cut keeps the Trim Monitor open");
    assert_ne!(d.app().session.state.edit_points, selected, "the monitor follows the new cut");

    let last_end = d.app().session.active_sequence().unwrap().video_tracks[0].items.last().unwrap().id;
    let (_, end, y) = d.edges(last_end.0);
    let blank = pos2(end + 18.0, y);
    d.drag(blank, blank, 1);
    assert!(!d.app().session.trimming(), "clicking the Timeline background exits");
    #[cfg(target_os = "macos")]
    {
        d.ok("ui.key", json!({"key": "Cmd+T"}));
        assert!(d.app().session.trimming(), "Cmd+T opens the nearest cut with the Timeline focused");
        d.ok("ui.key", json!({"key": "Cmd+T"}));
        assert!(!d.app().session.trimming(), "Cmd+T also exits");
    }
}

#[test]
fn explicit_trim_exit_commits_dynamic_trim() {
    // Drive both exit commands with the same clock as the shuttle. The shortcut and
    // toolbar routing are covered separately by trim_mode_toggles_and_leaves_space_for_normal_playback.
    let execute = |d: &mut Driver, id, params| d.harness.state_mut().session.execute(id, params).expect("trim command");
    for exit in ["trim.edit", "trim.clear"] {
        let mut d = Driver::demo_snap_off();
        let clip = d.v1_clip(CITY);
        let before = d.span(clip);
        let undo = d.undo_steps();
        execute(&mut d, "trim.selectEditPoint", json!({"clip": clip, "edge": "out", "kind": "roll"}));
        execute(&mut d, "trim.shuttle", json!({"direction": "forward", "clock": 0.0}));
        execute(&mut d, "trim.tick", json!({"clock": 0.5}));
        let trimmed = d.span(clip);
        assert_ne!(trimmed, before);
        execute(&mut d, exit, json!({}));
        assert!(!d.app().session.trimming());
        execute(&mut d, "trim.tick", json!({"clock": 0.75}));
        assert_eq!(d.span(clip), trimmed, "{exit} must preserve the final cut on the next tick");
        assert!(d.app().session.trim_play.dynamic.is_none());
        assert_eq!(d.undo_steps(), undo + 1);
        execute(&mut d, "edit.undo", json!({}));
        assert_eq!(d.span(clip), before);
    }
}

#[test]
fn escape_first_cancels_dynamic_trim_then_closes_the_monitor() {
    let mut d = Driver::demo_snap_off();
    let clip = d.v1_clip(CITY);
    let before = d.span(clip);
    d.exec("trim.selectEditPoint", json!({"clip": clip, "edge": "out", "kind": "roll"}));
    d.exec("trim.shuttle", json!({"direction": "forward", "clock": 0.0}));
    d.exec("trim.tick", json!({"clock": 0.5}));
    assert!(d.app().session.trim_play.dynamic.is_some());
    d.ok("ui.key", json!({"key": "Escape"}));
    assert_eq!(d.span(clip), before, "Escape restores the cut");
    assert!(d.app().session.trim_play.dynamic.is_none());
    assert!(d.app().session.trimming(), "cancelling a trim keeps the monitor");
    d.ok("ui.key", json!({"key": "Escape"}));
    assert!(!d.app().session.trimming(), "Escape exits when there is no active trim");
}

#[test]
fn single_click_on_a_rolling_cut_selects_both_sides_without_opening_trim_mode() {
    let mut d = Driver::demo_snap_off();
    d.harness.state_mut().session.prefs.trim.selection_tool_roll_ripple = true;
    d.frames(2);
    let left = d.v1_clip(CITY);
    let right = d.v1_clip(DUNES);
    let (cut, _, y) = d.edges(right);
    let at = pos2(cut, y);
    let (a, b) = (d.span(left), d.span(right));
    d.drag(at, at, 1);
    assert_eq!((d.span(left), d.span(right)), (a, b));
    assert!(!d.app().session.trimming());
    assert!(d.ok("ui.elements", json!({"prefix":"trimMonitor.forward"})).as_array().unwrap().is_empty());
    let points = &d.app().session.state.edit_points;
    assert!(
        points.iter().any(|p| p.kind == filmcraft_engine::trim::TrimKind::Roll && ((p.clip == ClipId(left) && p.out) || (p.clip == ClipId(right) && !p.out))),
        "{points:?}"
    );
    // A selected roll edits both sides even while the Program Monitor stays visible.
    d.exec("trim.forward", json!({}));
    let frame = d.app().session.sequence_rate().frame_duration().0;
    assert_eq!(d.span(left), (a.0, a.1 + frame));
    assert_eq!(d.span(right), (b.0 + frame, b.1));
    assert!(!d.app().session.trimming());
}

#[test]
fn double_click_caption_edges_and_body_open_captions_without_trim() {
    for position in ["in", "body", "out"] {
        let mut d = Driver::demo_snap_off();
        let (_, _, sec) = dunes_cut(&d);
        let id = add_caption(&mut d, sec, 3.0);
        let [x, y, w, h] = caption_rect(&mut d, id);
        d.harness.state_mut().ui.text_tab = "Transcript".into();
        let offset = match position {
            "in" => 2.0,
            "out" => w - 2.0,
            _ => w / 2.0,
        };
        let at = pos2(x + offset, y + h / 2.0);
        d.drag(at, at, 1);
        assert!(!d.app().session.trimming());
        d.drag(at, at, 1);
        assert_eq!(d.app().ui.text_tab, "Captions", "{position}");
        assert!(!d.app().session.trimming());
    }
}
