//! #4603: with several clips selected in the Timeline (a box selection), dragging Position in the
//! Properties panel moves every selected video clip by the same amount, as one undo step, not only
//! the clip the panel shows.

use std::sync::mpsc::{Sender, channel};

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_engine::Session;
use filmcraft_project::{ClipId, ParamValue};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
}

impl Driver {
    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            let ctx = self.harness.ctx.clone();
            let mut raw = std::mem::take(self.harness.input_mut());
            eframe::App::raw_input_hook(self.harness.state_mut(), &ctx, &mut raw);
            *self.harness.input_mut() = raw;
            self.harness.step();
        }
    }
    fn ok(&mut self, method: &str, params: Value) -> Value {
        let (req, reply) = ControlRequest::new(method, params.clone());
        self.tx.send(req).expect("control channel");
        for _ in 0..600 {
            self.frames(1);
            if let Ok(r) = reply.try_recv() {
                assert_eq!(r["ok"], true, "{method} {params}: {r}");
                self.frames(2);
                return r["result"].clone();
            }
        }
        panic!("no reply to {method} {params}");
    }
    fn rect(&mut self, id: &str) -> [f32; 4] {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().expect("elements").iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}")).clone();
        let r: Vec<f32> = e["rect"].as_array().expect("rect").iter().map(|x| x.as_f64().expect("number") as f32).collect();
        [r[0], r[1], r[2], r[3]]
    }
    fn send(&mut self, e: egui::Event) {
        self.harness.input_mut().events.push(e);
        self.frames(1);
    }
    fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        self.send(egui::Event::PointerMoved(from));
        self.send(button(from, true));
        for k in 1..=12 {
            self.send(egui::Event::PointerMoved(from.lerp(to, k as f32 / 12.0)));
        }
        self.send(button(to, false));
        self.frames(4);
    }
    /// The Motion Position of each clip.
    fn positions(&self, clips: &[u64]) -> Vec<(f64, f64)> {
        let s = &self.harness.state().session;
        let seq = s.active_sequence().expect("sequence");
        clips
            .iter()
            .map(|c| {
                let (_, it) = seq.find_item(ClipId(*c)).expect("clip");
                let p = it.effect("motion").and_then(|e| e.param("position")).expect("position");
                assert!(p.keyframes.is_empty(), "the demo's Position is static");
                match p.value {
                    ParamValue::Vec2(v) => (v.x, v.y),
                    ref other => panic!("Position is a point, got {other:?}"),
                }
            })
            .collect()
    }
}

fn selected_demo() -> (Driver, Vec<u64>) {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).expect("demo project");
    let (tx, rx) = channel();
    let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
    let harness = crate::support::build(crate::support::builder(), app);
    let mut d = Driver { harness, tx };
    d.frames(4);
    let seq = d.ok("engine.execute", json!({"command": "sequence.inspect", "params": {}}));
    let clips: Vec<u64> = seq["video"]
        .as_array()
        .expect("video tracks")
        .iter()
        .flat_map(|t| t["items"].as_array().into_iter().flatten())
        .filter_map(|i| i["clip"].as_u64())
        .take(3)
        .collect();
    assert!(clips.len() >= 2, "the demo has several video clips: {clips:?}");
    // what a box selection over them leaves selected
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": clips}}));
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(4);
    (d, clips)
}

#[test]
fn a_position_drag_in_properties_moves_every_selected_clip() {
    let (mut d, clips) = selected_demo();
    let before = d.positions(&clips);
    let undo = d.harness.state().session.history.undo.len();
    // Position X: the first value in the Position row
    let x = d.rect("properties.motion.position.value.x");
    let from = egui::pos2(x[0] + x[2] / 2.0, x[1] + x[3] / 2.0);
    d.drag(from, from + egui::vec2(40.0, 0.0));
    let after = d.positions(&clips);
    let dx = after[0].0 - before[0].0;
    assert!(dx.abs() > 1.0, "the drag moved the shown clip: {before:?} -> {after:?}");
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        assert!((a.0 - b.0 - dx).abs() < 1e-6, "clip {} moved by the same X: {before:?} -> {after:?}", clips[i]);
        assert!((a.1 - b.1).abs() < 1e-6, "clip {} kept its Y: {before:?} -> {after:?}", clips[i]);
    }
    assert_eq!(d.harness.state().session.history.undo.len(), undo + 1, "the drag is one undo step");
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    assert_eq!(d.positions(&clips), before, "one undo puts every clip back");
}

#[test]
fn transform_diamond_matches_the_shown_action_on_each_clips_own_frame() {
    let (mut d, clips) = selected_demo();
    let diamond = "properties.motion.position.addKeyframe";
    let keyed = |d: &Driver| {
        let s = &d.harness.state().session;
        let seq = s.active_sequence().expect("sequence");
        clips
            .iter()
            .map(|id| {
                let item = seq.find_item(ClipId(*id)).expect("clip").1;
                let time = item.effect_time_at(item.playhead_edit_time(s.playhead(), s.sequence_rate()));
                let p = item.effect("motion").unwrap().param("position").unwrap();
                p.keyframes.iter().any(|k| k.time == time)
            })
            .collect::<Vec<_>>()
    };
    // Remove must leave the unkeyed companions alone, even after undo restores the primary key.
    let primary = json!({"clip": clips[0], "effect": "motion", "param": "position"});
    d.ok("engine.execute", json!({"command": "effects.addKeyframe", "params": primary}));
    let only_primary = keyed(&d);
    assert!(only_primary[0] && !only_primary[1..].iter().any(|k| *k));
    d.ok("ui.click", json!({"id": diamond}));
    assert!(keyed(&d).iter().all(|k| !*k));
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    assert_eq!(keyed(&d), only_primary);
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));

    // The primary has no key but the second clip already does. Adding must keep that key.
    let params = json!({"clip": clips[1], "effect": "motion", "param": "position"});
    d.ok("engine.execute", json!({"command": "effects.addKeyframe", "params": params}));
    let mixed = keyed(&d);
    assert!(!mixed[0] && mixed[1]);
    d.ok("ui.click", json!({"id": diamond}));
    assert!(keyed(&d).iter().all(|k| *k));
    d.ok("ui.click", json!({"id": diamond}));
    assert!(keyed(&d).iter().all(|k| !*k));
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    assert!(keyed(&d).iter().all(|k| *k));
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    assert_eq!(keyed(&d), mixed);
}

#[test]
fn adding_motion_keys_restores_missing_effects_and_undo_removes_them_together() {
    let (mut d, clips) = selected_demo();
    // Simulate a project missing Motion on the displayed clip and a companion.
    let session = &mut d.harness.state_mut().session;
    session
        .edit_sequence("Missing Motion", |seq, _, _| {
            for &id in &clips[..2] {
                let item = seq.find_item_mut(ClipId(id)).expect("clip").1;
                item.effects.retain(|e| e.effect != "motion");
            }
            Ok(())
        })
        .expect("fixture");
    let undo = session.history.undo.len();
    d.frames(4);
    d.ok("ui.click", json!({"id": "properties.motion.position.addKeyframe"}));
    let s = &d.harness.state().session;
    let seq = s.active_sequence().expect("sequence");
    for &id in &clips {
        let item = seq.find_item(ClipId(id)).expect("clip").1;
        let time = item.effect_time_at(item.playhead_edit_time(s.playhead(), s.sequence_rate()));
        let p = item.effect("motion").expect("Motion applied").param("position").expect("Position");
        assert!(p.keyframes.iter().any(|k| k.time == time), "clip {id} has its own Position key");
    }
    assert_eq!(s.history.undo.len(), undo + 1);
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    let seq = d.harness.state().session.active_sequence().expect("sequence");
    for &id in &clips[..2] {
        assert!(seq.find_item(ClipId(id)).expect("clip").1.effect("motion").is_none());
    }
}

#[test]
fn transform_reset_restores_the_selection_in_one_step() {
    let (mut d, clips) = selected_demo();
    let scope = "Reset, value edits, and keyframe diamonds use the video selection. Previous and Next use the displayed clip.";
    assert!(d.harness.get_by_label(scope).rect().is_positive());
    let before = d.positions(&clips);
    for &clip in &clips {
        let params = json!({"clip": clip, "effect": "motion", "param": "position", "value": [42.0, 73.0]});
        d.ok("engine.execute", json!({"command": "effects.setParam", "params": params}));
    }
    let changed = d.positions(&clips);
    assert_ne!(changed, before);
    d.ok("ui.click", json!({"id": "properties.motion.reset"}));
    assert_eq!(d.positions(&clips), before);
    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    assert_eq!(d.positions(&clips), changed);
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clips[0]]}}));
    assert!(d.harness.query_by_label(scope).is_none());
}
