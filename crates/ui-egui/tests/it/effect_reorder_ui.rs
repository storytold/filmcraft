//! Reordering effects: Move Up and Move Down on the right-click menu and dragging, for a clip's
//! effects in Effect Controls and for a strip's inserts in the Audio Track Mixer.

use serde_json::json;

use crate::support::{Drive, Launch, driver, pointer_drag};

driver!(Driver);

const EFFECTS: [&str; 3] = ["hard_limiter", "parametric_eq", "distortion"];

impl Driver {
    fn chain(&mut self, clip: u64) -> Vec<String> {
        let seq = self.harness.state().session.active_sequence().unwrap();
        let (_, item) = seq.find_item(filmcraft_project::ClipId(clip)).unwrap();
        item.effects.iter().filter(|e| EFFECTS.contains(&e.effect.as_str())).map(|e| e.effect.clone()).collect()
    }

    fn strip(&mut self, strip: &str) -> Vec<String> {
        let m = self.exec("mixer.inspect", json!({}));
        let strip = m["strips"].as_array().unwrap().iter().find(|s| s["ref"] == strip).unwrap().clone();
        strip["inserts"].as_array().into_iter().flatten().map(|e| e["effect"].as_str().unwrap().to_owned()).collect()
    }

    fn right_click(&mut self, id: &str) {
        self.ok("ui.click", json!({"id": id, "button": "right"}));
        self.frames(3);
    }

    /// One pass with a key press in it: the command it fires waits for the next logic pass.
    fn press_now(&mut self, key: egui::Key) {
        let event = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        self.parts().0.input_mut().events.push(event);
        self.frames(1);
    }

    fn escape(&mut self) {
        self.ok("ui.key", json!({"key": "Escape"}));
        self.frames(3);
    }

    fn centre(&mut self, id: &str) -> egui::Pos2 {
        let r = self.element(id).unwrap_or_else(|| panic!("no {id}"));
        egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }

    fn drag_to(&mut self, from: &str, to: &str) {
        let (from, to) = (self.centre(from), self.centre(to));
        pointer_drag(self, from, to, 6);
        self.frames(3);
    }

    /// Drags, presses Escape before letting go.
    fn drag_and_escape(&mut self, from: &str, to: &str) {
        let (from, to) = (self.centre(from), self.centre(to));
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let escape = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        let mut events = vec![egui::Event::PointerMoved(from), button(from, true)];
        events.extend((1..=6).map(|step| egui::Event::PointerMoved(from.lerp(to, step as f32 / 6.0))));
        events.extend([escape, button(to, false)]);
        for event in events {
            self.parts().0.input_mut().events.push(event);
            self.frames(1);
        }
        self.frames(3);
    }
}

fn names(ids: &[usize]) -> Vec<String> {
    ids.iter().map(|&i| EFFECTS[i].to_owned()).collect()
}

#[test]
fn a_clip_effect_moves_by_its_menu_and_by_dragging() {
    let mut d = <Driver as Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let clip = d.exec("sequence.inspect", json!({}))["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [clip]}));
    for effect in EFFECTS {
        d.exec("effects.apply", json!({"clips": [clip], "effect": effect}));
    }
    d.frames(3);
    // fold everything, so that the three headers are all in view
    for fx in ["volume", "channel_volume", "panner"].into_iter().chain(EFFECTS) {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    let header = |fx: &str| format!("effectControls.effect.{fx}.drag");
    for (at, up, down) in [(0, false, true), (1, true, true), (2, true, false)] {
        let fx = EFFECTS[at];
        d.right_click(&format!("effectControls.effect.{fx}"));
        assert_eq!(d.element(&format!("effectControls.effect.{fx}.moveUp")).is_some(), up, "{fx}: {:?}", d.ids("effectControls."));
        assert_eq!(d.element(&format!("effectControls.effect.{fx}.moveDown")).is_some(), down, "{fx}");
        d.escape();
    }
    d.right_click("effectControls.effect.parametric_eq");
    d.click("effectControls.effect.parametric_eq.moveUp");
    d.frames(3);
    assert_eq!(d.chain(clip), names(&[1, 0, 2]));
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert_eq!(d.chain(clip), names(&[0, 1, 2]));

    // drag from the first place to the last and back
    let steps = d.harness.state().session.history.undo.len();
    d.drag_and_escape(&header("hard_limiter"), &header("distortion"));
    assert_eq!((d.chain(clip), d.harness.state().session.history.undo.len()), (names(&[0, 1, 2]), steps));
    d.drag_to(&header("hard_limiter"), &header("distortion"));
    assert_eq!(d.chain(clip), names(&[1, 2, 0]));
    assert_eq!(d.harness.state().session.history.undo.len(), steps + 1);
    d.drag_to(&header("hard_limiter"), &header("parametric_eq"));
    assert_eq!(d.chain(clip), names(&[0, 1, 2]));
}

#[test]
fn an_insert_moves_by_its_menu_and_by_dragging() {
    let mut d = <Driver as Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.click("mixer.showEffects");
    for strip in ["A1", "Mix"] {
        for effect in EFFECTS {
            d.exec("mixer.addInsert", json!({"strip": strip, "effect": effect}));
        }
        d.frames(3);
        let slot = |n: usize| format!("mixer.{strip}.fx.{n}");
        for (at, up, down) in [(0, false, true), (1, true, true), (2, true, false)] {
            d.right_click(&slot(at));
            assert_eq!(d.element(&format!("{}.moveUp", slot(at))).is_some(), up, "{strip} {at}");
            assert_eq!(d.element(&format!("{}.moveDown", slot(at))).is_some(), down, "{strip} {at}");
            d.escape();
        }
        d.right_click(&slot(0));
        d.click(&format!("{}.moveDown", slot(0)));
        d.frames(3);
        assert_eq!(d.strip(strip), names(&[1, 0, 2]), "{strip}");
        d.exec("edit.undo", json!({}));
        d.frames(3);
        assert_eq!(d.strip(strip), names(&[0, 1, 2]), "{strip}");
        let steps = d.harness.state().session.history.undo.len();
        // a plain click on a slot that can be dragged still opens its menu
        d.click(&slot(1));
        assert!(d.element(&format!("{}.bypass", slot(1))).is_some(), "{strip}: {:?}", d.ids("mixer."));
        d.escape();
        d.drag_and_escape(&slot(0), &slot(2));
        assert_eq!((d.strip(strip), d.harness.state().session.history.undo.len()), (names(&[0, 1, 2]), steps), "{strip}");
        d.drag_to(&slot(0), &slot(2));
        assert_eq!(d.strip(strip), names(&[1, 2, 0]), "{strip}");
        // the press that began the drag neither opened the slot's menu nor edited an insert
        assert!(d.element(&format!("{}.bypass", slot(0))).is_none(), "{:?}", d.ids("mixer."));
        assert_eq!(d.harness.state().session.history.undo.len(), steps + 1, "{strip}");
    }
}

#[test]
fn delete_right_after_a_reorder_removes_the_selected_effects_keyframe() {
    let mut d = <Driver as Launch>::demo_snap_off();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let clip = d.exec("sequence.inspect", json!({}))["video"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    let item = |d: &mut Driver| d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    let start = item(&mut d).start.0;
    d.exec("playhead.set", json!({"time": start}));
    for _ in 0..2 {
        d.exec("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"}));
    }
    let first = item(&mut d).effects.iter().position(|e| e.effect == "gaussian_blur").unwrap();
    for (effect, value) in [(first, 5.0), (first + 1, 10.0)] {
        d.exec("effects.setParam", json!({"clip": clip, "effect": effect, "param": "blurriness", "value": value}));
        d.exec("effects.toggleAnimation", json!({"clip": clip, "effect": effect, "param": "blurriness"}));
    }
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.frames(3);
    let time = item(&mut d).effects[first].params["blurriness"].keyframes[0].time;
    let app = d.harness.state_mut();
    app.ui.keyframe_selection = vec![filmcraft_ui_egui::state::KeyframeRef { clip, effect: first, param: "blurriness".into(), mask: None, time }];
    // the pass that draws takes the key; the move lands before the next logic pass runs its command
    d.press_now(egui::Key::Delete);
    d.harness.state_mut().session.execute("effects.move", json!({"clip": clip, "from": first, "to": first + 1})).unwrap();
    d.frames(3);
    let effects = item(&mut d).effects;
    let left: Vec<(f64, usize)> = effects[first..first + 2]
        .iter()
        .map(|e| {
            let p = &e.params["blurriness"];
            (p.keyframes.first().map_or(p.value.as_f64().unwrap(), |k| k.value.as_f64().unwrap()), p.keyframes.len())
        })
        .collect();
    assert_eq!(left, [(10.0, 1), (5.0, 0)]);
}

#[test]
fn a_timeline_automation_lane_follows_its_insert() {
    let mut d = <Driver as Launch>::demo_snap_off();
    for _ in 0..2 {
        d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "hard_limiter"}));
    }
    d.exec("mixer.setInsert", json!({"strip": "A1", "slot": 1, "params": {"boost": 4.0}}));
    d.frames(3);
    let a1 = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].id.0;
    d.harness.state_mut().ui.timeline.track_lanes.insert(a1, "fx.0.boost".into());
    d.frames(3);
    d.exec("mixer.moveInsert", json!({"strip": "A1", "from": 0, "to": 1}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.timeline.track_lanes[&a1], "fx.1.boost");
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.timeline.track_lanes[&a1], "fx.0.boost");
}
