//! On-screen transform handles on the Program monitor (#639), driven headless through the control
//! channel: selecting Motion (or the Transform effect) in Effect Controls shows a box with handles
//! and the anchor point; dragging moves, scales, rotates and moves the anchor point, one undo
//! step per drag, keying the playhead when the stopwatch is on. Clicking an effect header selects
//! it and only its arrow twirls it; double-clicking a clip's picture selects its Motion.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use std::sync::mpsc::channel;

use crate::support::{Drive, demo_session, driver, save_settled_shot, start};
use filmcraft_project::{ClipId, ParamValue};
use filmcraft_time::Tick;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::state::Tool;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let shots = std::env::var_os("FILMCRAFT_UI_SHOTS").map(std::path::PathBuf::from);
        // frames 1/60 s apart, so that two clicks make a double-click
        let mut b = crate::support::harness().with_size(egui::vec2(1600.0, 980.0)).with_step_dt(1.0 / 60.0).with_max_steps(10_000);
        if shots.is_some() {
            b = b.wgpu().with_pixels_per_point(1.0);
        }
        let harness = b.build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        let mut d = start(Driver { harness, tx });
        d.ok("ui.set", json!({"workspace": "Effects"}));
        d
    }
    fn find(&mut self, id: &str) -> Option<[f64; 4]> {
        self.element_rect(id)
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.find(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    fn center(&mut self, id: &str) -> (f64, f64) {
        let r = self.rect(id);
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }
    fn drag_from(&mut self, (x, y): (f64, f64), dx: f64, dy: f64) {
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + dx, "y": y + dy}, "steps": 6}));
        self.frames(2);
    }
    fn drag(&mut self, id: &str, dx: f64, dy: f64) {
        let at = self.center(id);
        self.drag_from(at, dx, dy);
    }
    fn undo_len(&mut self) -> usize {
        self.exec("history.list", json!({}))["undo"].as_array().unwrap().len()
    }
    fn selected_effect(&mut self) -> Value {
        self.exec("state.inspect", json!({}))["selected_effect"].clone()
    }
    /// The first V1 clip, selected, with the playhead in its middle.
    fn first_clip(&mut self) -> (u64, i64) {
        let seq = self.exec("sequence.inspect", json!({}));
        let clip = &seq["video"][0]["items"][0];
        let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
        self.exec("playhead.set", json!({"time": start + dur / 2}));
        self.exec("timeline.select", json!({"clips": [id]}));
        self.frames(3);
        (id, start + dur / 2)
    }
    /// A parameter of a clip's effect: its value at the playhead and its keyframe times.
    fn param(&self, clip: u64, effect: &str, param: &str) -> (ParamValue, Vec<Tick>) {
        let app = self.harness.state();
        let it = app.session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1;
        let mt = it.source_time_at(app.session.playhead());
        let p = it.effect(effect).unwrap().param(param).unwrap();
        (p.value_at(mt), p.keyframes.iter().map(|k| k.time).collect())
    }
    fn num(&self, clip: u64, effect: &str, param: &str) -> f64 {
        self.param(clip, effect, param).0.as_f64().unwrap()
    }
    fn point(&self, clip: u64, effect: &str, param: &str) -> (f64, f64) {
        match self.param(clip, effect, param).0 {
            ParamValue::Vec2(v) => (v.x, v.y),
            other => panic!("{param} is not a point: {other:?}"),
        }
    }
    fn shot(&mut self, name: &str) {
        save_settled_shot(self, &format!("{name}.png"));
    }
    /// A point outside the top-right corner of the box `key`, past the handle's reach, where a
    /// press rotates the box.
    fn beside_top_right(&mut self, key: &str) -> (f64, f64) {
        let (x, y) = self.center(&format!("{key}.handle.1"));
        (x + 16.0, y - 16.0)
    }
}

fn near(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() < 1.5 && (a.1 - b.1).abs() < 1.5
}

/// The box's corner handles, clockwise from the top left.
const CORNERS: [&str; 4] = ["0", "1", "2", "3"];

const HANDLES: [&str; 12] = [
    "program.transform",
    "program.transform.box",
    "program.transform.anchor",
    "program.transform.rotate.1",
    "program.transform.handle.0",
    "program.transform.handle.1",
    "program.transform.handle.2",
    "program.transform.handle.3",
    "program.transform.handle.4",
    "program.transform.handle.5",
    "program.transform.handle.6",
    "program.transform.handle.7",
];

#[test]
fn motion_handles_move_scale_rotate_and_move_the_anchor() {
    let mut d = Driver::demo();
    let (clip, _) = d.first_clip();
    // half size, so the whole box and the corners' rotate zones are on the monitor
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale", "value": 50.0}));
    d.frames(2);
    assert!(d.find("program.transform").is_none(), "no handles before Motion is selected");
    d.click("effectControls.effect.motion");
    assert_eq!(d.selected_effect(), json!({"clip": clip, "effect": "motion", "instance": 0}));
    for id in HANDLES {
        d.rect(id);
    }
    d.shot("transform-motion-selected");

    // a drag inside the box (away from the anchor point) moves the picture: one undo step
    let undo = d.undo_len();
    let p0 = d.point(clip, "motion", "position");
    let b = d.rect("program.transform.box");
    let pic = d.rect("program.picture");
    d.drag_from((b[0] + b[2] * 0.3, b[1] + b[3] * 0.3), 40.0, 20.0);
    let p1 = d.point(clip, "motion", "position");
    let k = 1920.0 / pic[2];
    assert!((p1.0 - p0.0 - 40.0 * k).abs() < 2.0 * k && (p1.1 - p0.1 - 20.0 * k).abs() < 2.0 * k, "{p0:?} → {p1:?} (×{k})");
    assert_eq!(d.num(clip, "motion", "scale"), 50.0);
    assert_eq!(d.undo_len(), undo + 1, "one undo step per drag");
    assert!(d.param(clip, "motion", "position").1.is_empty(), "the stopwatch is off: no keyframe");

    // a corner scales both axes about the anchor point (Uniform Scale is on); a press a few points
    // beside the handle's square, outside the box, still takes it
    let undo = d.undo_len();
    let (hx, hy) = d.center("program.transform.handle.2");
    d.drag_from((hx + 4.0, hy + 4.0), 30.0, 30.0);
    let s = d.num(clip, "motion", "scale");
    assert!(s > 55.0, "scale {s}");
    assert_eq!(d.point(clip, "motion", "position"), p1, "scaling keeps the position");
    assert_eq!(d.undo_len(), undo + 1);

    // outside the box rotates: down from the top-right corner's rotate spot turns clockwise (the
    // spot an automation press at `rotate.1` lands on, past the corner handle's reach)
    d.drag("program.transform.rotate.1", 0.0, 60.0);
    let r = d.num(clip, "motion", "rotation");
    assert!(r > 5.0, "rotation {r}");
    d.shot("transform-motion-rotated");

    // the anchor point moves over the picture, which stays where it is
    let corners: Vec<(f64, f64)> = CORNERS.iter().map(|n| d.center(&format!("program.transform.handle.{n}"))).collect();
    let (a0, p2) = (d.point(clip, "motion", "anchor"), d.point(clip, "motion", "position"));
    let at = d.center("program.transform.anchor");
    let undo = d.undo_len();
    d.drag("program.transform.anchor", 30.0, 20.0);
    assert!(near(d.center("program.transform.anchor"), (at.0 + 30.0, at.1 + 20.0)), "the anchor point follows the pointer");
    for (n, c) in CORNERS.iter().zip(&corners) {
        assert!(near(d.center(&format!("program.transform.handle.{n}")), *c), "corner {n} stays put");
    }
    assert_ne!(d.point(clip, "motion", "anchor"), a0);
    let p3 = d.point(clip, "motion", "position");
    assert!((p3.0 - p2.0 - 30.0 * k).abs() < 2.0 * k && (p3.1 - p2.1 - 20.0 * k).abs() < 2.0 * k, "position {p2:?} → {p3:?}");
    assert_eq!(d.undo_len(), undo + 1, "anchor and position change in one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!((d.point(clip, "motion", "anchor"), d.point(clip, "motion", "position")), (a0, p2));

    // Uniform Scale off: a side handle changes only the width, the top only the height
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "rotation", "value": 0.0}));
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "uniform_scale", "value": false}));
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale_width", "value": 50.0}));
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale", "value": 50.0}));
    d.frames(2);
    d.drag("program.transform.handle.5", 30.0, 10.0);
    assert!(d.num(clip, "motion", "scale_width") > 55.0);
    assert_eq!(d.num(clip, "motion", "scale"), 50.0);
    let w = d.num(clip, "motion", "scale_width");
    d.drag("program.transform.handle.4", 10.0, -30.0);
    assert!(d.num(clip, "motion", "scale") > 55.0);
    assert_eq!(d.num(clip, "motion", "scale_width"), w);
    // a corner changes both, each by its own side
    d.drag("program.transform.handle.2", 30.0, 0.0);
    assert!(d.num(clip, "motion", "scale_width") > w + 3.0);
    d.shot("transform-motion-non-uniform");

    // a click outside the box lets go of it
    let b = d.rect("program.transform.box");
    d.ok("ui.click", json!({"x": b[0] - 40.0, "y": b[1] + b[3] / 2.0}));
    d.frames(2);
    assert_eq!(d.selected_effect(), Value::Null);
    assert!(d.find("program.transform").is_none());
}

#[test]
fn a_drag_keys_the_playhead_and_headers_select_while_arrows_twirl() {
    let mut d = Driver::demo();
    let (clip, mid) = d.first_clip();
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale", "value": 50.0}));
    // stopwatch on at the middle of the clip, then a second further on
    d.exec("effects.toggleAnimation", json!({"clip": clip, "effect": "motion", "param": "position"}));
    let key0 = d.param(clip, "motion", "position").1;
    assert_eq!(key0.len(), 1);
    d.exec("playhead.set", json!({"time": mid + filmcraft_time::TICKS_PER_SECOND}));
    d.frames(2);
    // clicking a property (its name) selects Motion too
    let (sx, sy) = d.center("effectControls.motion.scale.stopwatch");
    d.ok("ui.click", json!({"x": sx + 30.0, "y": sy}));
    d.frames(2);
    assert_eq!(d.selected_effect(), json!({"clip": clip, "effect": "motion", "instance": 0}));
    let p0 = d.point(clip, "motion", "position");
    let undo = d.undo_len();
    let b = d.rect("program.transform.box");
    d.drag_from((b[0] + b[2] * 0.3, b[1] + b[3] * 0.3), -30.0, 15.0);
    let (moved, keys) = d.param(clip, "motion", "position");
    assert_eq!(keys.len(), 2, "a keyframe at the playhead: {keys:?}");
    assert!(keys.contains(&key0[0]));
    assert_ne!(moved, ParamValue::Vec2(filmcraft_geom::Vec2::new(p0.0, p0.1)));
    assert_eq!(d.undo_len(), undo + 1);
    // the first keyframe keeps its value
    d.exec("playhead.set", json!({"time": mid}));
    d.frames(2);
    assert_eq!(d.point(clip, "motion", "position"), p0);

    // the header selects without twirling; the arrow twirls without selecting
    d.exec("effects.select", json!({"none": true}));
    d.click("effectControls.effect.motion");
    assert_eq!(d.selected_effect(), json!({"clip": clip, "effect": "motion", "instance": 0}));
    assert!(d.find("effectControls.motion.position.stopwatch").is_some(), "Motion is still open");
    d.click("effectControls.effect.motion.twirl");
    assert!(d.find("effectControls.motion.position.stopwatch").is_none(), "the arrow folds Motion");
    assert_eq!(d.selected_effect(), json!({"clip": clip, "effect": "motion", "instance": 0}));
    d.click("effectControls.effect.motion.twirl");
    assert!(d.find("effectControls.motion.position.stopwatch").is_some(), "and opens it again");
    // selecting another effect hides the handles: Opacity has none
    d.click("effectControls.effect.opacity");
    assert_eq!(d.selected_effect(), json!({"clip": clip, "effect": "opacity", "instance": 0}));
    assert!(d.find("program.transform").is_none());
}

#[test]
fn transform_effect_handles_and_double_click_selection() {
    let mut d = Driver::demo();
    let (clip, _) = d.first_clip();
    d.exec("effects.apply", json!({"clips": [clip], "effect": "transform"}));
    d.exec("effects.setParam", json!({"clip": clip, "effect": "transform", "param": "scale_height", "value": 50.0}));
    d.frames(2);
    // fold the fixed effects so the Transform header is on screen
    for fx in ["motion", "opacity", "time_remap"] {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    d.click("effectControls.effect.transform");
    assert_eq!(d.selected_effect(), json!({"clip": clip, "effect": "transform", "instance": 0}));
    for id in HANDLES {
        d.rect(id);
    }
    d.shot("transform-effect-selected");
    let motion = d.point(clip, "motion", "position");
    let p0 = d.point(clip, "transform", "position");
    let b = d.rect("program.transform.box");
    d.drag_from((b[0] + b[2] * 0.3, b[1] + b[3] * 0.3), 40.0, 0.0);
    let p1 = d.point(clip, "transform", "position");
    assert!(p1.0 > p0.0 + 20.0 && (p1.1 - p0.1).abs() < 1e-6, "{p0:?} → {p1:?}");
    assert_eq!(d.point(clip, "motion", "position"), motion, "Motion is left alone");
    d.drag("program.transform.handle.2", 30.0, 30.0);
    assert!(d.num(clip, "transform", "scale_height") > 55.0);
    let at = d.beside_top_right("program.transform");
    d.drag_from(at, 0.0, 60.0);
    assert!(d.num(clip, "transform", "rotation") > 5.0);
    d.exec("effects.setParam", json!({"clip": clip, "effect": "transform", "param": "rotation", "value": 0.0}));
    d.exec("effects.setParam", json!({"clip": clip, "effect": "transform", "param": "uniform_scale", "value": false}));
    d.exec("effects.setParam", json!({"clip": clip, "effect": "transform", "param": "scale_width", "value": 50.0}));
    d.exec("effects.setParam", json!({"clip": clip, "effect": "transform", "param": "scale_height", "value": 50.0}));
    d.frames(2);
    d.drag("program.transform.handle.7", -30.0, 0.0);
    assert!(d.num(clip, "transform", "scale_width") > 55.0);
    assert_eq!(d.num(clip, "transform", "scale_height"), 50.0);
    let corners: Vec<(f64, f64)> = CORNERS.iter().map(|n| d.center(&format!("program.transform.handle.{n}"))).collect();
    d.drag("program.transform.anchor", -25.0, 15.0);
    for (n, c) in CORNERS.iter().zip(&corners) {
        assert!(near(d.center(&format!("program.transform.handle.{n}")), *c), "corner {n} stays put");
    }

    // double-clicking a picture selects its clip's Motion: the overlay on V2, then V1 under it
    let seq = d.exec("sequence.inspect", json!({}));
    let overlay = seq["video"][1]["items"][0]["clip"].as_u64().unwrap();
    let start = seq["video"][1]["items"][0]["start"].as_i64().unwrap();
    d.exec("playhead.set", json!({"time": start + filmcraft_time::TICKS_PER_SECOND}));
    d.frames(3);
    let pic = d.rect("program.picture");
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.8, "y": pic[1] + pic[3] * 0.76, "count": 2}));
    d.frames(3);
    assert_eq!(d.selected_effect(), json!({"clip": overlay, "effect": "motion", "instance": 0}));
    let sel = d.exec("state.inspect", json!({}))["selection"].clone();
    assert!(sel.as_array().unwrap().contains(&json!(overlay)), "{sel}");
    d.rect("program.transform.anchor");
    d.shot("transform-double-click-overlay");
    // half a second later, or egui counts the next clicks as a triple click
    d.frames(30);
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.2, "y": pic[1] + pic[3] * 0.2, "count": 2}));
    d.frames(3);
    let under = d.exec("sequence.inspect", json!({}))["video"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| {
            let (s, l) = (it["start"].as_i64().unwrap(), it["duration"].as_i64().unwrap());
            (s..s + l).contains(&(start + filmcraft_time::TICKS_PER_SECOND))
        })
        .unwrap()["clip"]
        .as_u64()
        .unwrap();
    assert_eq!(d.selected_effect(), json!({"clip": under, "effect": "motion", "instance": 0}));

    // a click outside the box lets go of the effect; a press elsewhere in the frame of its release, held too long for a
    // double click, selects nothing
    d.exec("timeline.select", json!({"clips": [overlay]}));
    d.exec("effects.select", json!({"clip": overlay, "effect": "motion"}));
    d.frames(30);
    d.rect("program.transform.anchor");
    let at = |fx: f64, fy: f64| egui::pos2((pic[0] + pic[2] * fx) as f32, (pic[1] + pic[3] * fy) as f32);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let (first, second) = (at(0.2, 0.2), at(0.6, 0.2));
    for events in
        [vec![egui::Event::PointerMoved(first)], vec![button(first, true)], vec![button(first, false), egui::Event::PointerMoved(second), button(second, true)]]
    {
        d.harness.input_mut().events.extend(events);
        d.frames(1);
    }
    assert_eq!(d.selected_effect(), Value::Null);
    d.frames(30);
    d.harness.input_mut().events.push(button(second, false));
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null);
}

/// When the second press shares the first release's frame, only a completed click selects the picture's Motion.
#[test]
fn a_second_press_in_the_frame_of_the_first_release_selects_when_it_is_let_go() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let overlay = seq["video"][1]["items"][0]["clip"].as_u64().unwrap();
    let start = seq["video"][1]["items"][0]["start"].as_i64().unwrap();
    d.exec("playhead.set", json!({"time": start + filmcraft_time::TICKS_PER_SECOND}));
    d.frames(3);
    let pic = d.rect("program.picture");
    let at = |fx: f64| egui::pos2((pic[0] + pic[2] * fx) as f32, (pic[1] + pic[3] * 0.2) as f32);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let send = |d: &mut Driver, events: Vec<egui::Event>| {
        d.harness.input_mut().events.extend(events);
        d.frames(1);
    };
    // the first click up to its release, over the picture under the overlay and outside the overlay's box
    let press = |d: &mut Driver| {
        d.exec("timeline.select", json!({"clips": [overlay]}));
        d.exec("effects.select", json!({"clip": overlay, "effect": "motion"}));
        // past the double click time of the case before
        d.frames(60);
        d.rect("program.transform.anchor");
        send(d, vec![egui::Event::PointerMoved(at(0.2))]);
        send(d, vec![button(at(0.2), true)]);
    };
    let picked = |d: &mut Driver| {
        d.frames(3);
        let effect = d.selected_effect();
        effect["effect"] == "motion" && effect["clip"] != json!(overlay)
    };

    press(&mut d);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "nothing is selected while the second press is down");
    send(&mut d, vec![button(at(0.2), false)]);
    assert!(picked(&mut d), "the second release selects the picture's Motion: {}", d.selected_effect());

    press(&mut d);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true), button(at(0.2), false)]);
    assert!(picked(&mut d), "one frame holds the rest of the double click: {}", d.selected_effect());

    press(&mut d);
    // At 60 frames per second, this hold exceeds Craft's 300 ms interval and fits within egui's 800 ms click duration.
    d.frames(25);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
    send(&mut d, vec![button(at(0.2), false)]);
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "the second press falls outside the double click interval");

    press(&mut d);
    send(
        &mut d,
        vec![button(at(0.2), false), button(at(0.2), true), egui::Event::PointerMoved(at(0.5)), egui::Event::PointerMoved(at(0.2)), button(at(0.2), false)],
    );
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "a batched drag back to its start selects nothing");

    press(&mut d);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
    send(&mut d, vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }]);
    send(&mut d, vec![button(at(0.2), false)]);
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "Escape cancels the second press");

    press(&mut d);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
    d.app().ui.fullscreen_program = true;
    d.frames(1);
    d.app().ui.fullscreen_program = false;
    send(&mut d, vec![button(at(0.2), false)]);
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "a release after a frame in Cinema mode selects nothing");

    press(&mut d);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
    send(&mut d, vec![egui::Event::WindowFocused(false)]);
    send(&mut d, vec![egui::Event::WindowFocused(true), button(at(0.2), false)]);
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "a release after losing window focus selects nothing");

    press(&mut d);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
    send(&mut d, vec![egui::Event::PointerGone, egui::Event::PointerMoved(at(0.2)), button(at(0.2), false)]);
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "a release after the pointer returns selects nothing");

    press(&mut d);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
    d.app().ui.tool = Tool::Razor;
    d.frames(1);
    d.app().ui.tool = Tool::Selection;
    send(&mut d, vec![button(at(0.2), false)]);
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "a release after switching tools selects nothing");

    // a second press held for a second, longer than a click lasts
    press(&mut d);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
    d.frames(60);
    send(&mut d, vec![button(at(0.2), false)]);
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "a long hold is no click");

    // a second press that drags away, with and without a move before its release
    for moves in [vec![egui::Event::PointerMoved(at(0.5))], vec![]] {
        press(&mut d);
        send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
        send(&mut d, moves);
        send(&mut d, vec![button(at(0.5), false)]);
        d.frames(3);
        assert_eq!(d.selected_effect(), Value::Null, "a drag is no click");
    }

    press(&mut d);
    send(&mut d, vec![button(at(0.2), false), button(at(0.2), true)]);
    send(&mut d, vec![egui::Event::PointerMoved(at(0.5)), button(at(0.2), false), button(at(0.5), true), button(at(0.5), false)]);
    d.frames(3);
    assert_eq!(d.selected_effect(), Value::Null, "a later click cannot finish the dragged press");
}

/// Backspace with an effect selected in Effect Controls removes that effect, not the clip (#1354);
/// Motion cannot be removed and the clip stays too.
#[test]
fn backspace_in_effect_controls_removes_the_selected_effect_not_the_clip() {
    let mut d = Driver::demo();
    let (clip, _) = d.first_clip();
    d.exec("effects.apply", json!({"clips": [clip], "effect": "transform"}));
    d.frames(2);
    for fx in ["motion", "opacity", "time_remap"] {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    d.click("effectControls.effect.transform");
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::EffectControls, "the click focused Effect Controls");
    let has = |d: &mut Driver, fx: &str| d.app().session.active_sequence().unwrap().find_item(ClipId(clip)).is_some_and(|(_, it)| it.effect(fx).is_some());
    assert!(has(&mut d, "transform"));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert!(d.app().session.active_sequence().unwrap().find_item(ClipId(clip)).is_some(), "the clip stays");
    assert!(!has(&mut d, "transform"), "the selected effect is gone");
    // Motion is fixed: Backspace leaves both alone
    d.click("effectControls.effect.motion");
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::EffectControls, "the click focused Effect Controls");
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert!(has(&mut d, "motion"));
    assert!(d.app().session.active_sequence().unwrap().find_item(ClipId(clip)).is_some(), "the clip stays");
}

/// Backspace with a mask row selected in Effect Controls removes the mask (one undo step), not the clip.
#[test]
fn backspace_in_effect_controls_removes_the_selected_mask_not_the_clip() {
    let mut d = Driver::demo();
    let (clip, _) = d.first_clip();
    d.exec("effects.apply", json!({"clips": [clip], "effect": "transform"}));
    d.frames(2);
    for fx in ["motion", "opacity", "time_remap"] {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    d.click("effectControls.effect.transform");
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::EffectControls, "the click focused Effect Controls");
    d.exec("masks.add", json!({"clip": clip, "effect": "transform", "shape": "ellipse"}));
    d.frames(2);
    let st = |d: &mut Driver| {
        let a = d.app();
        let masks = a.session.active_sequence().unwrap().find_item(ClipId(clip)).map(|(_, it)| it.effect("transform").map_or(0, |e| e.masks.len()));
        (masks, a.session.state.selected_mask.is_some(), a.session.state.selected_effect.is_none())
    };
    assert_eq!(st(&mut d), (Some(1), true, true), "a mask row is selected, no effect");
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert!(d.app().session.active_sequence().unwrap().find_item(ClipId(clip)).is_some(), "the clip stays");
    assert_eq!(st(&mut d).0, Some(0), "the mask is gone");
    d.exec("edit.undo", json!({}));
    assert_eq!(st(&mut d).0, Some(1), "Undo brings the mask back");
}

/// Every key that reaches Clear or Ripple Delete, pressed with Effect Controls focused, leaves the clip
/// alone when nothing removable is selected, and after an effect or mask is gone a repeated press does
/// not fall through to `edit.clear` (#1354 review).
#[test]
fn clear_keys_in_effect_controls_never_fall_through_to_the_clip() {
    use filmcraft_ui_egui::dock::PanelKind;
    let mut d = Driver::demo();
    let (clip, _) = d.first_clip();
    let clip_there = |d: &mut Driver| d.app().session.active_sequence().unwrap().find_item(ClipId(clip)).is_some();
    let effects = |d: &mut Driver| d.app().session.active_sequence().unwrap().find_item(ClipId(clip)).map(|(_, it)| it.effects.len());
    let masks =
        |d: &mut Driver| d.app().session.active_sequence().unwrap().find_item(ClipId(clip)).map(|(_, it)| it.effect("transform").map_or(0, |e| e.masks.len()));
    let focus_transform = |d: &mut Driver| {
        d.click("effectControls.effect.transform");
        assert_eq!(d.app().ui.focused, PanelKind::EffectControls, "the click focused Effect Controls");
    };
    d.exec("effects.apply", json!({"clips": [clip], "effect": "transform"}));
    d.frames(2);
    for fx in ["motion", "opacity", "time_remap"] {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    let base = effects(&mut d).unwrap() - 1;
    let keys = ["Backspace", "Delete", "Shift+Delete", "Shift+Backspace"];

    // (b) effect: the first press removes it, repeated presses of every key remove nothing else
    focus_transform(&mut d);
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert_eq!(effects(&mut d), Some(base), "the effect is gone");
    for k in keys {
        d.ok("ui.key", json!({"key": k}));
        d.frames(3);
        assert!(clip_there(&mut d), "{k} after the removal must not delete the clip");
        assert_eq!(effects(&mut d), Some(base), "{k} removed nothing else");
    }

    // (b) mask: same, one mask removed, then repeated presses
    d.exec("effects.apply", json!({"clips": [clip], "effect": "transform"}));
    d.frames(2);
    focus_transform(&mut d);
    d.exec("masks.add", json!({"clip": clip, "effect": "transform", "shape": "ellipse"}));
    d.frames(2);
    assert_eq!(masks(&mut d), Some(1));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert_eq!(masks(&mut d), Some(0), "the mask is gone");
    for k in keys {
        d.ok("ui.key", json!({"key": k}));
        d.frames(3);
        assert!(clip_there(&mut d), "{k} after the mask removal must not delete the clip");
        assert_eq!(effects(&mut d), Some(base + 1), "{k} kept the effect");
    }

    // (a) Effect Controls focused with no selection at all
    focus_transform(&mut d);
    d.app().session.state.selected_effect = None;
    d.app().session.state.selected_mask = None;
    for k in keys {
        d.ok("ui.key", json!({"key": k}));
        d.frames(3);
        assert!(clip_there(&mut d), "{k} with nothing selected must not delete the clip");
        assert_eq!(effects(&mut d), Some(base + 1), "{k} removed no effect");
    }
}

/// An effect (or mask) selected on clip A, then clip B selected in the Timeline: Effect Controls
/// shows B, and Backspace must remove nothing — it must not reach clip A, and not delete a clip
/// (#1400 review).
#[test]
fn backspace_in_effect_controls_does_not_touch_a_clip_it_does_not_show() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clips: Vec<u64> = seq["video"][0]["items"].as_array().unwrap().iter().map(|i| i["clip"].as_u64().unwrap()).collect();
    let (a, b) = (clips[0], clips[1]);
    d.exec("effects.apply", json!({"clips": [a], "effect": "transform"}));
    d.exec("timeline.select", json!({"clips": [a]}));
    d.frames(2);
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    // A's Transform effect, its mask count; None once the effect is gone
    let fx = |d: &mut Driver| {
        d.app().session.active_sequence().unwrap().find_item(ClipId(a)).and_then(|(_, it)| it.effect("transform")).map_or(0, |e| e.masks.len())
    };
    let has_fx = |d: &mut Driver| d.app().session.active_sequence().unwrap().find_item(ClipId(a)).is_some_and(|(_, it)| it.effect("transform").is_some());
    let keys = ["Backspace", "Delete", "Shift+Delete"];

    // effect selected on A, clip B shown: no key removes A's effect or deletes any clip
    d.exec("effects.select", json!({"clip": a, "effect": "transform"}));
    assert!(d.app().session.state.selected_effect.is_some(), "the effect is selected");
    d.exec("timeline.select", json!({"clips": [b]}));
    d.frames(2);
    assert!(d.app().session.state.selected_effect.is_some(), "the stale effect selection is still stored");
    assert!(has_fx(&mut d), "A has the Transform effect");
    for k in keys {
        d.ok("ui.key", json!({"key": k}));
        d.frames(3);
        assert!(d.app().session.active_sequence().unwrap().find_item(ClipId(a)).is_some(), "{k} must not delete clip A");
        assert!(d.app().session.active_sequence().unwrap().find_item(ClipId(b)).is_some(), "{k} must not delete clip B");
        assert!(has_fx(&mut d), "{k} must not remove A's effect while B is shown");
    }

    // mask selected on A, clip B shown: same; back on A the mask is removed
    d.exec("timeline.select", json!({"clips": [a]}));
    d.frames(2);
    d.exec("masks.add", json!({"clip": a, "effect": "transform", "shape": "ellipse"}));
    d.frames(2);
    assert!(d.app().session.state.selected_mask.is_some(), "the mask is selected");
    d.exec("timeline.select", json!({"clips": [b]}));
    d.frames(2);
    assert!(d.app().session.state.selected_mask.is_some(), "the stale mask selection is still stored");
    for k in keys {
        d.ok("ui.key", json!({"key": k}));
        d.frames(3);
        assert!(d.app().session.active_sequence().unwrap().find_item(ClipId(a)).is_some(), "{k} must not delete clip A");
        assert!(d.app().session.active_sequence().unwrap().find_item(ClipId(b)).is_some(), "{k} must not delete clip B");
        assert_eq!(fx(&mut d), 1, "{k} must not remove A's mask while B is shown");
    }
    d.exec("timeline.select", json!({"clips": [a]}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert_eq!(fx(&mut d), 0, "with A shown, Backspace removes the mask");
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert_eq!(fx(&mut d), 0, "and a repeated press removes nothing else");
    assert!(has_fx(&mut d), "A keeps its effect");
    assert!(d.app().session.active_sequence().unwrap().find_item(ClipId(a)).is_some(), "A stays");

    // (review follow-up) the panel also shows the audio of the selected video clip: an effect
    // selected on that audio clip IS shown, so Backspace must remove it
    let audio = {
        let seq = d.exec("sequence.inspect", json!({}));
        let v = &seq["video"][0]["items"][0];
        seq["audio"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|t| t["items"].as_array().unwrap().clone())
            .find(|i| i["link"] == v["link"])
            .expect("the demo's first video clip has linked audio")["clip"]
            .as_u64()
            .unwrap()
    };
    d.exec("timeline.select", json!({"clips": [a]}));
    d.frames(2);
    d.exec("effects.apply", json!({"clips": [a], "effect": "parametric_eq"}));
    d.frames(2);
    assert_eq!(
        d.app().session.active_sequence().unwrap().find_item(ClipId(audio)).map(|(_, it)| it.effects.iter().any(|e| e.effect == "parametric_eq")),
        Some(true),
        "Parametric EQ is on the linked audio"
    );
    d.exec("effects.select", json!({"clip": audio, "effect": "parametric_eq"}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert_eq!(
        d.app().session.active_sequence().unwrap().find_item(ClipId(audio)).map(|(_, it)| it.effects.iter().any(|e| e.effect == "parametric_eq")),
        Some(false),
        "Backspace removes the shown audio effect"
    );
    assert!(d.app().session.active_sequence().unwrap().find_item(ClipId(a)).is_some(), "the video clip stays");
}

/// Clear (Backspace) with a transition shown in Effect Controls removes the transition, as from the
/// Timeline, leaving its clips; Ripple Delete is consumed (#1400 review).
#[test]
fn clear_in_effect_controls_removes_a_shown_transition() {
    let mut d = Driver::demo();
    let trn = {
        let q = d.exec("sequence.inspect", json!({}));
        let x = q["video"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|t| t["transitions"].as_array().unwrap().clone())
            .find(|x| x["from"].as_u64().is_some() && x["to"].as_u64().is_some())
            .expect("the demo has a transition between two clips");
        x["id"].as_u64().unwrap()
    };
    d.click(&format!("timeline.transition.{trn}"));
    d.frames(2);
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::EffectControls);
    d.ok("ui.key", json!({"key": "Shift+Delete"}));
    d.frames(3);
    assert!(
        d.app().session.active_sequence().unwrap().all_tracks().flat_map(|t| t.transitions.iter()).any(|x| x.id == filmcraft_project::TransitionId(trn)),
        "Ripple Delete is consumed, the transition stays"
    );
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(3);
    assert!(
        !d.app().session.active_sequence().unwrap().all_tracks().flat_map(|t| t.transitions.iter()).any(|x| x.id == filmcraft_project::TransitionId(trn)),
        "Clear removes the transition"
    );
    let clips = d.app().session.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter()).count();
    assert!(clips > 1, "the clips stay");
}

/// A double click inside Corner Pin's box selects the picture's Motion and moves no corner, as one inside the Motion
/// box does.
#[test]
fn a_double_click_inside_the_corner_pin_box_selects_motion() {
    let mut d = Driver::demo();
    let (clip, _) = d.first_clip();
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale", "value": 50.0}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": "corner_pin"}));
    d.exec("effects.select", json!({"clip": clip, "effect": "corner_pin"}));
    d.frames(2);
    let b = d.rect("program.cornerPin.box");
    let undo = d.undo_len();
    d.ok("ui.click", json!({"x": b[0] + b[2] * 0.4, "y": b[1] + b[3] * 0.4, "count": 2}));
    d.frames(3);
    assert_eq!(d.selected_effect(), json!({"clip": clip, "effect": "motion", "instance": 0}));
    assert_eq!(d.undo_len(), undo, "the click edits nothing");
    d.rect("program.transform.anchor");
    assert!(d.find("program.cornerPin").is_none(), "Corner Pin's box gives way to Motion's");
}

/// A double click selects the clip whose picture shows under it where Corner Pin has moved the picture: the lower clip
/// where the upper one's corners were, and the upper one inside its pinned corners.
#[test]
fn double_click_picks_the_top_picture_after_corner_pin() {
    let mut d = Driver::demo();
    let seq = d.harness.state().session.active_sequence().unwrap();
    let overlay = &seq.video_tracks[1].items[0];
    let time = overlay.start + Tick(filmcraft_time::TICKS_PER_SECOND);
    let (upper, lower) = (overlay.id.0, seq.video_tracks[0].item_at(time).unwrap().id.0);
    d.exec("playhead.set", json!({"time": time.0}));
    d.exec("effects.apply", json!({"clips": [upper], "effect": "corner_pin"}));
    // Shrink the upper picture into the top left quarter of its original bounds.
    for (param, value) in [("upper_right", [960.0, 0.0]), ("lower_right", [960.0, 540.0]), ("lower_left", [0.0, 540.0])] {
        d.exec("effects.setParam", json!({"clip": upper, "effect": "corner_pin", "param": param, "value": value}));
    }
    d.frames(3);
    let pic = d.rect("program.picture");
    for (x, y, clip) in [(0.88, 0.84, lower), (0.72, 0.68, upper)] {
        d.ok("ui.click", json!({"x": pic[0] + pic[2] * x, "y": pic[1] + pic[3] * y, "count": 2}));
        d.frames(30);
        assert_eq!(d.selected_effect(), json!({"clip": clip, "effect": "motion", "instance": 0}));
    }

    d.exec("masks.add", json!({"clip": upper, "effect": "corner_pin", "shape": "rectangle", "center": [1450, 840], "size": [500, 360]}));
    d.exec("masks.select", json!({"none": true}));
    d.frames(3);
    // Both points are outside the pinned picture. The second is also outside the mask and shows the original picture.
    for (x, y, clip) in [(0.88, 0.84, lower), (0.87, 0.69, upper)] {
        d.ok("ui.click", json!({"x": pic[0] + pic[2] * x, "y": pic[1] + pic[3] * y, "count": 2}));
        d.frames(30);
        assert_eq!(d.selected_effect(), json!({"clip": clip, "effect": "motion", "instance": 0}));
    }
}

/// The clips selected by a double click at `x, y` of the picture `pic` (0 to 1), with nothing selected before.
fn double_click_at(d: &mut Driver, pic: [f64; 4], [x, y]: [f64; 2]) -> Vec<u64> {
    d.exec("timeline.select", json!({"clips": []}));
    d.exec("effects.select", json!({"none": true}));
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * x, "y": pic[1] + pic[3] * y, "count": 2}));
    d.frames(20);
    d.harness.state().session.state.selection.iter().map(|clip| clip.0).collect()
}

/// A graphic's picture is its visible layers (#7364): a double click on the empty rest of its frame selects the Motion
/// of the clip below, or nothing, and one on a shape selects the graphic's own Motion, also after Corner Pin moved it.
#[test]
fn a_double_click_beside_a_graphics_layers_goes_through_it() {
    let mut d = Driver::demo();
    let (video, _) = d.first_clip();
    let shape = json!({"shape": "rectangle", "position": [480, 270], "size": [240, 160], "seconds": 1});
    let graphic = d.exec("graphics.newShape", shape)["clip"].as_u64().unwrap();
    d.frames(3);
    let pic = d.rect("program.picture");
    // Which of the two a double click leaves selected, with nothing selected before.
    let double_click = |d: &mut Driver, x: f64, y: f64| {
        let selected = double_click_at(d, pic, [x, y]).into_iter();
        selected.filter(|clip| [graphic, video].contains(clip)).collect::<Vec<_>>()
    };
    assert_eq!(double_click(&mut d, 0.22, 0.22), [graphic], "on the shape");
    assert_eq!(double_click(&mut d, 0.75, 0.75), [video], "beside it");
    assert_eq!(d.selected_effect(), json!({"clip": video, "effect": "motion", "instance": 0}));

    let set = |d: &mut Driver, effect: &str, param: &str, value: Value| {
        d.exec("effects.setParam", json!({"clip": graphic, "effect": effect, "param": param, "value": value}));
        d.frames(3);
    };
    assert_eq!(double_click(&mut d, 0.35, 0.22), [video], "72 px right of the shape");
    set(&mut d, "graphic_shape", "background_size", json!(100.0));
    set(&mut d, "graphic_shape", "background", json!(true));
    assert_eq!(double_click(&mut d, 0.35, 0.22), [graphic], "on the shape's background");
    set(&mut d, "graphic_shape", "background", json!(false));

    d.exec("graphics.setRoll", json!({"clip": graphic, "mode": "roll", "startOffScreen": true}));
    let start = d.harness.state().session.playhead().0;
    d.exec("playhead.set", json!({"time": start + filmcraft_time::TICKS_PER_SECOND / 2}));
    d.frames(3);
    let rolling = [0.45, 0.55, 0.65, 0.75, 0.85, 0.95].map(|y| double_click(&mut d, 0.22, y));
    assert!(rolling.contains(&vec![graphic]) && rolling.contains(&vec![video]), "on the shape halfway its roll, and beside it: {rolling:?}");
    d.exec("graphics.setRoll", json!({"clip": graphic, "mode": "off"}));
    d.exec("playhead.set", json!({"time": start}));

    for (param, value) in [("shadow_angle", 90.0), ("shadow_distance", 960.0), ("shadow_blur", 0.0), ("shadow_opacity", 100.0)] {
        set(&mut d, "graphic_shape", param, json!(value));
    }
    set(&mut d, "graphic_shape", "shadow", json!(true));
    assert_eq!(double_click(&mut d, 0.75, 0.22), [graphic], "on the shape's own shadow");
    assert_eq!(double_click(&mut d, 0.5, 0.22), [video], "between the shape and its own shadow");
    set(&mut d, "graphic_shape", "shadow", json!(false));

    d.exec("effects.apply", json!({"clips": [graphic], "effect": "corner_pin"}));
    d.exec("effects.setParam", json!({"clip": graphic, "effect": "corner_pin", "param": "upper_left", "value": [960.0, 540.0]}));
    d.exec("effects.setParam", json!({"clip": graphic, "effect": "corner_pin", "param": "upper_right", "value": [1920.0, 540.0]}));
    d.exec("effects.setParam", json!({"clip": graphic, "effect": "corner_pin", "param": "lower_left", "value": [960.0, 1080.0]}));
    d.frames(3);
    assert_eq!(double_click(&mut d, 0.62, 0.62), [graphic], "on the shape in its pinned place");
    assert_eq!(double_click(&mut d, 0.9, 0.9), [video], "beside it in the pinned frame");

    d.exec("timeline.select", json!({"clips": [video]}));
    d.exec("clip.enable", json!({"clips": [video]}));
    d.frames(3);
    assert_eq!(double_click(&mut d, 0.9, 0.9), Vec::<u64>::new(), "with no picture below");
}

/// With effects, what the renderer draws counts, wherever that is.
#[test]
fn a_double_click_on_a_graphic_with_effects_follows_the_rendered_picture() {
    let mut d = Driver::demo();
    let (video, _) = d.first_clip();
    let shape = json!({"shape": "rectangle", "position": [480, 270], "size": [240, 160], "seconds": 1});
    let graphic = d.exec("graphics.newShape", shape)["clip"].as_u64().unwrap();
    d.frames(3);
    let pic = d.rect("program.picture");
    let shadow = |softness: f64, only: bool| json!({"direction": 90.0, "distance": 960.0, "softness": softness, "opacity": 100.0, "only": only});
    let (on_shape, near_it, right, middle, corner) = ([0.25, 0.25], [0.335, 0.25], [0.75, 0.25], [0.5, 0.25], [0.9, 0.9]);
    let flip = ("horizontal_flip", json!({}));
    // Squeezes the frame into its left half: the shape is then around x 0.125.
    let pin = ("corner_pin", json!({"upper_right": [960.0, 0.0], "lower_right": [960.0, 1080.0]}));
    for (effects, on, beside) in [
        (vec![("gaussian_blur", json!({"blurriness": 100.0}))], near_it, right),
        (vec![flip.clone()], right, on_shape),
        (vec![("crop", json!({"right": 50.0, "zoom": true}))], middle, corner),
        (vec![("invert", json!({"channel": 4}))], right, on_shape),
        (vec![("drop_shadow", shadow(0.0, false))], right, middle),
        (vec![("drop_shadow", shadow(40.0, true))], right, on_shape),
        (vec![("drop_shadow", shadow(0.0, true)), flip], on_shape, right),
        (vec![("drop_shadow", json!({"distance": 960.0, "direction": 90.0, "opacity": 0.0}))], on_shape, right),
        (vec![pin.clone(), ("horizontal_flip", json!({}))], [0.875, 0.25], [0.125, 0.25]),
        (vec![pin, ("drop_shadow", shadow(0.0, false))], [0.625, 0.25], [0.375, 0.25]),
    ] {
        for (effect, params) in &effects {
            d.exec("effects.apply", json!({"clips": [graphic], "effect": effect}));
            for (param, value) in params.as_object().unwrap() {
                d.exec("effects.setParam", json!({"clip": graphic, "effect": effect, "param": param, "value": value}));
            }
        }
        d.frames(3);
        for (at, expected) in [(on, graphic), (beside, video)] {
            let selected = double_click_at(&mut d, pic, at);
            assert!(selected.contains(&expected), "{effects:?} at {at:?}: {selected:?}, not {expected}");
        }
        for (effect, _) in &effects {
            let index = d.app().session.active_sequence().unwrap().find_item(ClipId(graphic)).unwrap().1.effects.iter().position(|e| e.effect == *effect);
            d.exec("effects.remove", json!({"clip": graphic, "index": index}));
        }
    }
    d.exec("effects.setParam", json!({"clip": graphic, "effect": "graphic_shape", "param": "opacity", "value": 3.0}));
    d.exec("effects.apply", json!({"clips": [graphic], "effect": "horizontal_flip"}));
    d.frames(3);
    assert!(double_click_at(&mut d, pic, right).contains(&graphic), "on a faint shape");
}

/// A blur over the whole graphic fills the gap between two of its shapes, outside both boxes.
#[test]
fn a_double_click_between_two_blurred_shapes_selects_their_graphic() {
    let mut d = Driver::demo();
    let (video, _) = d.first_clip();
    // 240 x 160 px each, with 80 px between them.
    let shape = |x: i32| json!({"shape": "rectangle", "position": [x, 270], "size": [240, 160], "seconds": 1});
    let graphic = d.exec("graphics.newShape", shape(340))["clip"].as_u64().unwrap();
    let mut second = shape(660);
    second["clip"] = json!(graphic);
    assert_eq!(d.exec("graphics.newShape", second), json!({"clip": graphic, "layer": 1}));
    d.frames(3);
    let pic = d.rect("program.picture");
    let gap = [500.0 / 1920.0, 0.25];
    assert!(double_click_at(&mut d, pic, gap).contains(&video), "nothing is drawn between the sharp shapes");
    d.exec("effects.apply", json!({"clips": [graphic], "effect": "gaussian_blur"}));
    d.exec("effects.setParam", json!({"clip": graphic, "effect": "gaussian_blur", "param": "blurriness", "value": 100.0}));
    d.frames(3);
    assert!(double_click_at(&mut d, pic, gap).contains(&graphic), "the blur of both shapes meets there");
}

/// The rendered clip at the playhead, in the sequence's pixels.
fn rendered_clip(d: &mut Driver, clip: u64) -> filmcraft_render::Image {
    let session = &d.app().session;
    let sources = session.media.provider(session.project.clone(), session.services.clone());
    let sequence = session.state.active_sequence.unwrap();
    filmcraft_render::render_clip(&session.project, sequence, ClipId(clip), session.playhead(), Default::default(), &sources).unwrap()
}

/// A graphic stretched four times as wide as high: a click past the end of its soft shadow goes through it.
#[test]
fn a_double_click_past_the_shadow_of_a_stretched_graphic_goes_through_it() {
    let mut d = Driver::demo();
    let (video, _) = d.first_clip();
    let shape = json!({"shape": "rectangle", "position": [840, 540], "size": [80, 400], "seconds": 1});
    let graphic = d.exec("graphics.newShape", shape)["clip"].as_u64().unwrap();
    d.exec("effects.apply", json!({"clips": [graphic], "effect": "drop_shadow"}));
    for (effect, param, value) in [
        ("motion", "uniform_scale", json!(false)),
        ("motion", "scale", json!(50.0)),
        ("motion", "scale_width", json!(200.0)),
        ("drop_shadow", "direction", json!(90.0)),
        ("drop_shadow", "distance", json!(120.0)),
        ("drop_shadow", "softness", json!(40.0)),
        ("drop_shadow", "opacity", json!(100.0)),
        ("drop_shadow", "only", json!(true)),
    ] {
        d.exec("effects.setParam", json!({"clip": graphic, "effect": effect, "param": param, "value": value}));
    }
    d.frames(3);
    let picture = rendered_clip(&mut d, graphic);
    let row = picture.h / 2;
    let drawn: Vec<usize> = (0..picture.w).filter(|x| picture.get(*x, row)[3] >= 1.0 / 255.0).collect();
    let (first, last) = (drawn[0], *drawn.last().unwrap());
    let pic = d.rect("program.picture");
    let at = |x: usize| [x as f64 / picture.w as f64, 0.5];
    assert!(double_click_at(&mut d, pic, at((first + last) / 2)).contains(&graphic), "on the shadow at x {first} to {last}");
    // A click counts up to 18 px from the picture; the stretch must not widen that.
    for x in [first - 24, last + 24] {
        assert!(double_click_at(&mut d, pic, at(x)).contains(&video), "at x {x}, past the shadow at x {first} to {last}");
    }
}

/// Small text with Echo is still drawn in the picture the click is checked against. The flip takes it out of its box,
/// where a click finds the text without that picture.
#[test]
fn a_double_click_on_small_text_with_echo_selects_the_title() {
    let mut d = Driver::demo();
    let title = d.exec("graphics.newText", json!({"text": "small", "position": [400, 540], "size": 12, "seconds": 1}))["clip"].as_u64().unwrap();
    d.exec("effects.setParam", json!({"clip": title, "effect": "motion", "param": "scale", "value": 20.0}));
    d.exec("effects.apply", json!({"clips": [title], "effect": "horizontal_flip"}));
    d.exec("effects.apply", json!({"clips": [title], "effect": "echo"}));
    d.exec("effects.setParam", json!({"clip": title, "effect": "echo", "param": "count", "value": 30.0}));
    d.frames(3);
    let picture = rendered_clip(&mut d, title);
    let ink = (0..picture.h).flat_map(|y| (0..picture.w).map(move |x| (x, y)));
    let (x, y) = ink.max_by(|a, b| picture.get(a.0, a.1)[3].total_cmp(&picture.get(b.0, b.1)[3])).unwrap();
    assert!(picture.get(x, y)[3] > 0.0);
    let at = [x as f64 / picture.w as f64, y as f64 / picture.h as f64];
    let pic = d.rect("program.picture");
    assert!(double_click_at(&mut d, pic, at).contains(&title), "at {at:?}");
}

/// The top of a slanted last letter leans out of the text's box, and it can be clicked too.
#[test]
fn a_double_click_on_the_overhang_of_a_slanted_letter_selects_the_title() {
    let mut d = Driver::demo();
    let title = d.exec("graphics.newText", json!({"text": "l", "position": [600, 900], "size": 800, "seconds": 1}))["clip"].as_u64().unwrap();
    d.exec("effects.setParam", json!({"clip": title, "effect": "graphic_text", "param": "faux_italic", "value": true}));
    d.frames(3);
    let picture = rendered_clip(&mut d, title);
    let ink = (0..picture.h).flat_map(|y| (0..picture.w).map(move |x| (x, y))).filter(|(x, y)| picture.get(*x, *y)[3] > 0.9);
    let (x, y) = ink.max_by_key(|(x, _)| *x).unwrap();
    let at = [x as f64 / picture.w as f64, y as f64 / picture.h as f64];
    let pic = d.rect("program.picture");
    assert!(double_click_at(&mut d, pic, at).contains(&title), "at {at:?}");
}

/// Corner Pin gets a handle on each corner while it is the selected effect, on the corners of the
/// picture; dragging one moves only that corner, and dragging inside the outline moves all four,
/// each drag in one undo step (#776).
#[test]
fn corner_pin_handles_move_its_corners() {
    let mut d = Driver::demo();
    let (clip, _) = d.first_clip();
    // half size, so every corner is on the monitor
    d.exec("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale", "value": 50.0}));
    d.exec("effects.apply", json!({"clips": [clip], "effect": "corner_pin"}));
    d.frames(2);
    d.click("effectControls.effect.motion");
    let box_corners: Vec<(f64, f64)> = CORNERS.iter().map(|n| d.center(&format!("program.transform.handle.{n}"))).collect();
    assert!(d.find("program.cornerPin").is_none(), "no corner handles while Motion is selected");
    d.exec("effects.select", json!({"clip": clip, "effect": "corner_pin"}));
    d.frames(2);
    assert!(d.find("program.transform").is_none(), "Corner Pin has no transform box");
    for (n, c) in CORNERS.iter().zip(&box_corners) {
        let at = d.center(&format!("program.cornerPin.handle.{n}"));
        assert!(near(at, *c), "corner {n} starts on the picture's corner: {at:?} vs {c:?}");
    }
    d.shot("corner-pin-selected");

    let others: Vec<(f64, f64)> = ["upper_right", "lower_right", "lower_left"].iter().map(|p| d.point(clip, "corner_pin", p)).collect();
    let undo = d.undo_len();
    let at = d.center("program.cornerPin.handle.0");
    d.drag("program.cornerPin.handle.0", 40.0, 20.0);
    assert!(near(d.center("program.cornerPin.handle.0"), (at.0 + 40.0, at.1 + 20.0)), "the handle follows the pointer");
    let ul = d.point(clip, "corner_pin", "upper_left");
    assert!(ul.0 > 1.0 && ul.1 > 1.0, "the upper-left corner moves in: {ul:?}");
    let now: Vec<(f64, f64)> = ["upper_right", "lower_right", "lower_left"].iter().map(|p| d.point(clip, "corner_pin", p)).collect();
    // (auto points are NaN, which never equal themselves: compare their bits)
    let bits = |v: &[(f64, f64)]| v.iter().map(|(x, y)| (x.to_bits(), y.to_bits())).collect::<Vec<_>>();
    assert_eq!(bits(&now), bits(&others), "the other corners stay put");
    assert_eq!(d.undo_len(), undo + 1, "one undo step per drag");
    d.shot("corner-pin-dragged");
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert!(near(d.center("program.cornerPin.handle.0"), at), "undo puts the corner back");

    // a drag inside the outline (away from the handles) moves every corner by the same amount
    let before: Vec<(f64, f64)> = CORNERS.iter().map(|n| d.center(&format!("program.cornerPin.handle.{n}"))).collect();
    let undo = d.undo_len();
    let b = d.rect("program.cornerPin.box");
    d.drag_from((b[0] + b[2] * 0.4, b[1] + b[3] * 0.4), 30.0, -15.0);
    for (n, c) in CORNERS.iter().zip(&before) {
        let now = d.center(&format!("program.cornerPin.handle.{n}"));
        assert!(near(now, (c.0 + 30.0, c.1 - 15.0)), "corner {n} moves with the drag: {c:?} → {now:?}");
    }
    assert_eq!(d.undo_len(), undo + 1, "the four corners move in one undo step");
    d.shot("corner-pin-moved");
    // a drag beside the outline (outside the picture) moves nothing
    let pins: Vec<(f64, f64)> = ["upper_left", "upper_right", "lower_right", "lower_left"].iter().map(|p| d.point(clip, "corner_pin", p)).collect();
    let b = d.rect("program.cornerPin.box");
    d.drag_from((b[0] - 40.0, b[1] + b[3] / 2.0), 20.0, 0.0);
    let after: Vec<(f64, f64)> = ["upper_left", "upper_right", "lower_right", "lower_left"].iter().map(|p| d.point(clip, "corner_pin", p)).collect();
    assert_eq!(after, pins);
}
