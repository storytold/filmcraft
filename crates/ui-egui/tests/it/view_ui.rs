//! View menu and monitor behavior, driven through the control channel.

use crate::support::{Drive, builder, demo_session, driver, first_media_item, launch, painted_rects, shots_dir, start, with_shots};
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

driver! { Driver {} }

impl Driver {
    fn demo() -> Self {
        let (harness, tx) = launch(demo_session(), with_shots(builder()));
        start(Driver { harness, tx })
    }
    fn menu(&mut self, id: &str) -> Value {
        self.menu_settle(id, 2)
    }
    fn program(&mut self) -> Value {
        self.ok("ui.inspect", json!({}))["ui"]["program"].clone()
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.try_rect(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    fn try_rect(&mut self, id: &str) -> Option<[f64; 4]> {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id)?.clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        Some([r[0], r[1], r[2], r[3]])
    }
    fn shot(&mut self, name: &str) {
        let Some(dir) = shots_dir() else { return };
        // Give frame workers time to deliver full-resolution frames.
        for _ in 0..8 {
            self.frames(3);
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        let img = self.harness.render().expect("wgpu render");
        std::fs::create_dir_all(&dir).unwrap();
        img.save(dir.join(format!("view-{name}.png"))).unwrap();
    }
}

#[test]
fn view_menu_resolutions_and_display_modes() {
    let mut d = Driver::demo();
    d.exec("playhead.set", json!({"seconds": 2}));
    d.menu("view.display.comparison");
    let p = d.program();
    assert_eq!(p["display"], "Comparison");
    let r0 = p["compare_ref"].as_i64().unwrap();
    d.exec("playhead.set", json!({"seconds": 4}));
    assert_eq!(d.program()["compare_ref"].as_i64(), Some(r0));
    d.frames(3);
    assert!(d.try_rect("program.compare.reference").is_some());
    d.click("program.compare.next");
    let r1 = d.program()["compare_ref"].as_i64().unwrap();
    assert!(r1 > r0, "reference stepped forward: {r0} → {r1}");
    d.menu("view.display.multicam");
    assert_eq!(d.program()["multicam"], true);
    d.menu("view.display.composite");
    let p = d.program();
    assert_eq!((p["multicam"].as_bool(), p["display"].as_str()), (Some(false), Some("Composite")));

    d.ok("ui.menu.invoke", json!({"id": "view.addGuide", "params": {"orientation": "vertical", "position": 1300}}));
    let guides = d.program()["guides"].clone();
    assert_eq!(guides.as_array().unwrap().len(), 1);
    d.ok("ui.menu.invoke", json!({"id": "view.guideTemplates.save", "params": {"name": "One line"}}));
    let prefs = d.exec("prefs.get", json!({"key": "guides.templates"}));
    assert_eq!(prefs[0]["name"], "One line");
    assert_eq!(prefs[0]["guides"].as_array().unwrap().len(), 1);
    d.menu("view.clearGuides");
    assert!(d.program()["guides"].as_array().unwrap().is_empty());
    d.ok("ui.menu.invoke", json!({"id": "view.guideTemplates.apply", "params": {"monitor": "program", "name": "One line"}}));
    assert_eq!(d.program()["guides"], guides);
    d.ok("ui.menu.invoke", json!({"id": "view.guideTemplates.delete", "params": {"name": "One line"}}));
    assert!(d.exec("prefs.get", json!({"key": "guides.templates"})).as_array().unwrap().is_empty());
}

#[test]
fn alpha_display_mode_shows_a_live_render() {
    use filmcraft_ui_egui::frames::Target;
    let shown_live = |d: &mut Driver, live: bool| {
        let is = |d: &Driver| match d.harness.state().program_picture().map(|k| k.target) {
            Some(Target::SequenceLive(_)) => live,
            Some(Target::Sequence(_)) => !live,
            _ => false,
        };
        for _ in 0..600 {
            if is(d) {
                break;
            }
            d.frames(1);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(is(d), "live render {live}: {:?}", d.harness.state().program_picture());
    };
    let mut d = Driver::demo();
    d.menu("view.display.alpha");
    shown_live(&mut d, true);
    d.menu("view.display.red");
    shown_live(&mut d, false);
    // a channel display mode has no grid (monitor.rs: `grid = transparency_grid && !channel`), so the grid branch runs in Composite
    d.menu("view.display.composite");
    d.ok("ui.menu.invoke", json!({"id": "view.transparencyGrid", "params": {"monitor": "program"}}));
    shown_live(&mut d, true);
    d.ok("ui.menu.invoke", json!({"id": "view.transparencyGrid", "params": {"monitor": "program"}}));
    shown_live(&mut d, false);
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

#[test]
fn the_source_waveform_shades_the_span_the_ruler_marks() {
    let mut d = Driver::demo();
    let sound = d.app().session.project.items.values().find(|i| i.has_audio() && !i.has_video()).map(|i| i.id).expect("a sound clip in the demo");
    d.exec("source.open", json!({"item": sound.0}));
    let rate = filmcraft_engine::clip_ops::source_view(&d.app().session, sound).unwrap().rate;
    let (mark_in, mark_out) = (12, 23);
    d.exec("project.setMarks", json!({"item": sound.0, "in": rate.tick_of(mark_in).0, "out": rate.tick_of(mark_out).0}));
    // zoomed in to the start of the clip, so a frame spans several points
    d.ok("ui.set", json!({"source": {"time_zoom": [0.0, 0.05]}}));
    d.frames(4);
    // the strips are as wide as their rows but show the same times, so an edge is compared as its share of its strip
    let share = |area: [f64; 4], x: f32| (f64::from(x) - area[0]) / area[2];
    let filled: Vec<egui::Rect> =
        painted_rects(&d.harness).into_iter().filter(|(r, clip)| r.fill.a() > 0 && clip.contains_rect(r.rect)).map(|(r, _)| r.rect).collect();
    // strictly inside a strip's width (not its background) and within its height
    let inside = |area: [f64; 4]| {
        filled.iter().filter(move |r| {
            share(area, r.left()) > 0.001
                && share(area, r.right()) < 0.999
                && f64::from(r.top()) >= area[1] - 0.5
                && f64::from(r.bottom()) <= area[1] + area[3] + 0.5
        })
    };
    let widest = |a: &&egui::Rect, b: &&egui::Rect| a.width().total_cmp(&b.width());
    let (wave, ruler) = (d.rect("source.waveform"), d.rect("source.scrubBar"));
    let band = inside(ruler).max_by(widest).expect("the ruler shades the marked span");
    let frame = (share(ruler, band.right()) - share(ruler, band.left())) / (mark_out - mark_in + 1) as f64;
    assert!(frame * ruler[2] > 2.0, "zoomed in, a frame is wider than the rounding: {frame}");
    let shade = inside(wave)
        .filter(|r| (share(wave, r.left()) - share(ruler, band.left())).abs() < frame / 4.0)
        .max_by(widest)
        .expect("the waveform shades the marked span from the In mark, as the ruler does");
    assert!(
        (share(wave, shade.right()) - share(ruler, band.right())).abs() < frame / 4.0,
        "the waveform's shade ends where the ruler's band does, past the Out frame: {shade:?} in {wave:?}, {band:?} in {ruler:?}"
    );
}

/// The monitors' zoom bar stands clear of the ruler's ticks over it, by more than half its own height.
#[test]
fn the_monitors_zoom_bar_stands_clear_of_the_ruler() {
    let mut d = Driver::demo();
    let item = d.app().session.project.items.values().find(|i| i.name == "Ocean_Sunset.mp4").map(|i| i.id.0).expect("a video clip in the demo");
    for monitor in ["program", "source"] {
        if monitor == "source" {
            d.exec("source.open", json!({"item": item}));
            d.frames(3);
        }
        d.shot(&format!("bar-{monitor}"));
        let (ruler, bar) = (d.rect(&format!("{monitor}.scrubBar")), d.rect(&format!("{monitor}.zoomBar.track")));
        let gap = bar[1] - (ruler[1] + ruler[3]);
        assert!(gap > bar[3] / 2.0, "{monitor}: {gap} points between the ruler and its zoom bar");
    }
}

#[test]
fn time_zoom_bar_zooms_and_scrolls_the_monitor_ruler() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let duration = num(&seq["duration"]);
    let track = d.rect("program.zoomBar.track");
    let bar = d.rect("program.scrubBar");
    let y = track[1] + track[3] / 2.0;
    // the bar's span holds room past the sequence's end, so the thumb is shorter than the track: its right end is
    // the zoom handle
    let thumb0 = d.rect("program.zoomBar");
    let end = thumb0[0] + thumb0[2] - 2.0;
    d.ok("ui.drag", json!({"from": {"x": end, "y": y}, "to": {"x": end - thumb0[2] / 2.0, "y": y}, "steps": 8}));
    // the zoom eases: let it settle before reading the thumb
    d.frames(60);
    let z = d.program()["time_zoom"].clone();
    assert!(num(&z[0]) == 0.0 && num(&z[1]) < 0.9 && num(&z[1]) > 0.1, "zoomed in from the start: {z}");
    let thumb = d.rect("program.zoomBar");
    assert!(thumb[2] < thumb0[2], "the thumb shrank with the zoom");
    let (x, shift) = (thumb[0] + thumb[2] / 2.0, track[2] * 0.1);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + shift, "y": y}, "steps": 8}));
    d.frames(60);
    let z2 = d.program()["time_zoom"].clone();
    assert!(num(&z2[0]) > num(&z[0]) && (num(&z2[1]) - num(&z2[0]) - num(&z[1])).abs() < 1e-9, "scrolled, same range: {z2}");
    let source = d.ok("ui.inspect", json!({}))["ui"]["source"]["time_zoom"].clone();
    assert!(source.is_null(), "the Source monitor keeps its own range: {source}");
    d.ok("ui.click", json!({"x": bar[0] + bar[2] / 2.0, "y": bar[1] + bar[3] / 2.0}));
    d.frames(2);
    let playhead = num(&d.exec("sequence.inspect", json!({}))["playhead"]);
    let want = duration * (num(&z2[0]) + num(&z2[1])) / 2.0;
    assert!((playhead - want).abs() < duration * 0.01, "playhead {playhead} for {want}");
    d.ok("ui.set", json!({"program": {"time_zoom": [0.9, 0.1]}}));
    d.frames(2);
    d.ok("ui.click", json!({"x": bar[0] + bar[2] / 2.0, "y": bar[1] + bar[3] / 2.0}));
    d.frames(2);
    let playhead = num(&d.exec("sequence.inspect", json!({}))["playhead"]);
    assert!((playhead - duration / 2.0).abs() < duration * 0.01, "playhead {playhead} for full range");
}

#[test]
fn snap_in_program_monitor_and_graphics_menu() {
    let mut d = Driver::demo();
    d.exec("playhead.set", json!({"seconds": 2}));
    let r = d.exec("graphics.newRectangle", json!({"position": [880, 300], "size": [200, 100]}));
    let clip = r["clip"].as_u64().unwrap();
    d.frames(4);
    let drag_by = |d: &mut Driver, frame_dx: f64, extra: f64| {
        let pic = d.rect("program.picture");
        let k = pic[2] / 1920.0;
        let lr = d.rect(&format!("program.layer.{clip}.0"));
        // inside the box, clear of its edge handles and off the centre: there the anchor point is picked, and dragging
        // it moves the anchor point instead of the layer
        let (x, y) = (lr[0] + lr[2] * 0.3, lr[1] + lr[3] / 2.0);
        d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + frame_dx * k + extra, "y": y}, "steps": 8}));
        d.frames(2);
    };
    let pos_x = |d: &mut Driver| d.exec("graphics.list", json!({"clip": clip}))["layers"][0]["position"][0].as_f64().unwrap();
    drag_by(&mut d, 80.0, 3.0);
    assert!((pos_x(&mut d) - 960.0).abs() < 0.01, "snapped to the centre: {}", pos_x(&mut d));
    d.ok("ui.menu.invoke", json!({"id": "view.addGuide", "params": {"orientation": "vertical", "position": 1300}}));
    drag_by(&mut d, 240.0, -4.0);
    assert!((pos_x(&mut d) - 1200.0).abs() < 0.01, "right edge on the guide: {}", pos_x(&mut d));
    d.shot("snap");
    d.menu("view.snapInProgramMonitor");
    assert_eq!(d.program()["snap"], false);
    drag_by(&mut d, -240.0, 4.0);
    assert!((pos_x(&mut d) - 960.0).abs() > 1.0, "free move: {}", pos_x(&mut d));
}

#[test]
fn snap_in_program_monitor_snaps_video_clip_motion_drags() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let c = &seq["video"][0]["items"][0];
    let (clip, start, dur) = (c["clip"].as_u64().unwrap(), c["start"].as_i64().unwrap(), c["duration"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [clip]}));
    // half size, centred 80 frame pixels left of the frame centre
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale", "value": 50.0}));
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "position", "value": [880.0, 540.0]}));
    d.frames(3);
    d.exec("effects.select", json!({"clip": clip, "effect": "motion"}));
    d.frames(3);
    let pos_x = |d: &mut Driver| {
        let app = d.harness.state();
        let it = app.session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1;
        let mt = it.source_time_at(app.session.playhead());
        it.effect("motion").unwrap().param("position").unwrap().vec2_at(mt).x
    };
    let drag = |d: &mut Driver, frame_dx: f64, extra: f64| {
        let pic = d.rect("program.picture");
        let k = pic[2] / 1920.0;
        let b = d.rect("program.transform");
        // off the anchor point at the centre
        let (x, y) = (b[0] + b[2] * 0.3, b[1] + b[3] * 0.3);
        d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + frame_dx * k + extra, "y": y}, "steps": 8}));
        d.frames(2);
    };
    // the box centre goes 80 frame pixels + 3 screen pixels towards the frame centre: it snaps onto it
    drag(&mut d, 80.0, 3.0);
    assert!((pos_x(&mut d) - 960.0).abs() < 0.01, "snapped to the frame centre: {}", pos_x(&mut d));
    // snapping off: the same kind of drag lands off the centre
    d.menu("view.snapInProgramMonitor");
    assert_eq!(d.program()["snap"], false);
    // back to the start, then the same drag towards the centre: it moves as far as the pointer did
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "position", "value": [880.0, 540.0]}));
    d.frames(3);
    let k = d.rect("program.picture")[2] / 1920.0;
    drag(&mut d, 80.0, 3.0);
    let free = pos_x(&mut d);
    assert!((free - (960.0 + 3.0 / k)).abs() < 1.5 && (free - 960.0).abs() > 0.5, "free move near the centre: {free}");
}

#[test]
fn elements_wait_for_the_timeline_zoom_to_settle() {
    let mut d = Driver::demo();
    let project = d.exec("project.inspect", json!({}));
    let item = first_media_item(&project).expect("a movie in the demo project");
    // opening a sequence fits the timeline with an animated zoom: rects read right away must
    // already be the final ones
    d.exec("file.newSequence", json!({"name": "Zoom", "fromItem": item}));
    let clip = d.exec("sequence.inspect", json!({}))["video"][0]["items"][0]["clip"].as_u64().expect("clip");
    let id = format!("timeline.clip.{clip}");
    let first = d.rect(&id);
    d.frames(120);
    let settled = d.rect(&id);
    for k in 0..4 {
        assert!((first[k] - settled[k]).abs() < 0.5, "rect read while zooming {first:?}, settled {settled:?}");
    }
}

/// Frames until `ui.elements` answers (it retries while the timeline is still zooming).
fn elements_latency(d: &mut Driver) -> usize {
    let (req, reply) = ControlRequest::new("ui.elements", json!({"prefix": "timeline."}));
    d.tx.send(req).unwrap();
    for n in 1..=600 {
        d.frames(1);
        if let Ok(v) = reply.try_recv() {
            assert_eq!(v["ok"], true, "{v}");
            return n;
        }
    }
    panic!("ui.elements never answered");
}

#[test]
fn elements_answer_promptly_once_the_timeline_is_at_rest() {
    let mut d = Driver::demo();
    d.frames(120);
    // a timeline at rest must not keep `ui.elements` waiting (the animation snaps to its target)
    assert!(elements_latency(&mut d) <= 3);
    for pps in [40.0, 400.0, 7.5] {
        d.ok("ui.set", json!({"timeline": {"pps": pps}}));
        d.ok("ui.set", json!({"timeline": {"scroll": 1.5}}));
        d.frames(120);
        let n = elements_latency(&mut d);
        assert!(n <= 3, "ui.elements took {n} frames at rest after zooming to {pps} px/s");
    }
}

/// In a window where the monitors' height limits the picture, the picture stands clear of the timecode row under it, by
/// more than a quarter of the row's height.
#[test]
fn the_monitors_picture_stands_clear_of_the_timecode_row() {
    let mut d = Driver::demo();
    d.harness.set_size(egui::vec2(1440.0, 870.0));
    let item = d.app().session.project.items.values().find(|i| i.name == "Ocean_Sunset.mp4").map(|i| i.id.0).expect("a video clip in the demo");
    for (monitor, panel) in [("program", "panel.Program"), ("source", "panel.Source")] {
        if monitor == "source" {
            d.exec("source.open", json!({"item": item}));
        }
        d.frames(4);
        let (picture, panel) = (d.rect(&format!("{monitor}.picture")), d.rect(panel));
        assert!(picture[2] < panel[2], "{monitor}: the height limits the picture");
        let row = d.rect(&format!("{monitor}.timecode"));
        let gap = row[1] - (picture[1] + picture[3]);
        assert!(gap > row[3] / 4.0, "{monitor}: {gap} points between the picture and the timecode row");
    }
}

/// Manage Guides acts on the template a row names even after another command changed the list under the open dialog:
/// with A deleted meanwhile, Delete on B's row deletes B, not C.
#[test]
fn manage_guides_rows_keep_their_templates() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "view.addGuide", "params": {"orientation": "vertical", "position": 1300}}));
    for name in ["A", "B", "C"] {
        d.ok("ui.menu.invoke", json!({"id": "view.guideTemplates.save", "params": {"name": name}}));
    }
    d.ok("ui.menu.invoke", json!({"id": "view.guideTemplates.manage", "params": {"monitor": "program"}}));
    d.frames(3);
    d.ok("ui.menu.invoke", json!({"id": "view.guideTemplates.delete", "params": {"name": "A"}}));
    d.frames(2);
    // the open dialog still lists A, B, C: B is its second row
    d.click("guides.manage.row.1");
    d.click("guides.manage.delete");
    d.frames(3);
    let names: Vec<Value> = d.exec("prefs.get", json!({"key": "guides.templates"})).as_array().unwrap().iter().map(|t| t["name"].clone()).collect();
    assert_eq!(names, [json!("C")], "B went, C stayed");
}

/// Each Centering Grid pattern draws its own divisions: the thirds and golden-ratio grids cross the frame only at
/// their lines, with no edge-to-edge line through the centre, which would read as one more division.
#[test]
fn centering_grids_cross_the_frame_only_at_their_own_lines() {
    use filmcraft_ui_egui::panels::monitor_view::center_grid_lines;
    use filmcraft_ui_egui::state::CenterGridPattern;
    let pic = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(960.0, 540.0));
    let full = |line: &[egui::Pos2; 2]| (line[1] - line[0]).length() >= pic.height() - 0.5;
    let through_centre = |line: &[egui::Pos2; 2]| {
        let (a, b, c) = (line[0], line[1], pic.center());
        ((b - a).x * (c - a).y - (b - a).y * (c - a).x).abs() / (b - a).length() < 0.5
    };
    for (pattern, at) in [(CenterGridPattern::Thirds, 1.0 / 3.0), (CenterGridPattern::GoldenRatio, 0.381_966)] {
        let lines = center_grid_lines(pic, pattern, 0);
        let crossing: Vec<_> = lines.iter().filter(|line| full(line)).collect();
        assert_eq!(crossing.len(), 4, "{pattern:?} crosses the frame with two lines each way: {lines:?}");
        assert!(crossing.iter().all(|line| !through_centre(line)), "{pattern:?} draws no full line through the centre");
        let first = pic.left() + pic.width() * at;
        assert!(crossing.iter().any(|line| (line[0].x - first).abs() < 0.5), "{pattern:?} has a line at its first division");
    }
    let diagonals = center_grid_lines(pic, CenterGridPattern::Diagonals, 0);
    assert!(diagonals.iter().all(through_centre) && diagonals.len() == 2, "the diagonals alone, meeting at the centre");
    let cross = center_grid_lines(pic, CenterGridPattern::Cross, 0);
    assert_eq!(cross.len(), 2, "the centre cross is two lines: {cross:?}");
    assert!(cross.iter().all(through_centre), "both lines of the cross meet at the centre");
    let spans = |line: &[egui::Pos2; 2], across: bool| {
        let (a, b) = (line[0], line[1]);
        if across {
            (a.y - b.y).abs() < 0.5 && (a.x - b.x).abs() >= pic.width() - 0.5
        } else {
            (a.x - b.x).abs() < 0.5 && (a.y - b.y).abs() >= pic.height() - 0.5
        }
    };
    assert!(cross.iter().any(|line| spans(line, true)), "one line runs edge to edge across the picture");
    assert!(cross.iter().any(|line| spans(line, false)), "one line runs edge to edge down the picture");
}

/// The Golden Spiral stays inside the picture and winds to its eye toward a corner; Turn Golden Spiral shows it and
/// each further press winds it toward another corner, all four in turn.
#[test]
fn the_golden_spiral_turns_through_the_four_golden_points() {
    use filmcraft_ui_egui::panels::monitor_view::center_grid_lines;
    use filmcraft_ui_egui::state::CenterGridPattern;
    let pic = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(960.0, 540.0));
    let mut ends = Vec::new();
    for turn in 0..4 {
        let lines = center_grid_lines(pic, CenterGridPattern::GoldenSpiral, turn);
        assert!(lines.iter().flatten().all(|p| pic.expand(0.5).contains(*p)), "turn {turn} stays inside the picture");
        let end = lines.last().expect("the spiral draws")[1];
        // The eye stands about 72% of the way toward one corner on each axis, well off the centre and the edges.
        let eye = |at: f32, lo: f32, size: f32| {
            let f = (at - lo) / size;
            (0.65..0.8).contains(&f) || (0.2..0.35).contains(&f)
        };
        assert!(eye(end.x, pic.left(), pic.width()) && eye(end.y, pic.top(), pic.height()), "turn {turn} winds to its eye: {end:?}");
        ends.push((end.x > pic.center().x, end.y > pic.center().y));
    }
    ends.sort_unstable();
    ends.dedup();
    assert_eq!(ends.len(), 4, "the four turns wind toward four different corners");
    let mut d = Driver::demo();
    d.menu("view.turnGoldenSpiral");
    let turn = |d: &mut Driver| (d.app().ui.program.center_grid_pattern, d.app().ui.program.spiral_turn);
    assert_eq!(turn(&mut d), (CenterGridPattern::GoldenSpiral, 0), "the first press shows the spiral as it stands");
    let turns: Vec<u8> = (0..4)
        .map(|_| {
            d.menu("view.turnGoldenSpiral");
            turn(&mut d).1
        })
        .collect();
    assert_eq!(turns, [1, 2, 3, 0], "each press turns it to the next corner, and round");
}
