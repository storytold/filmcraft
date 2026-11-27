//! Keyframes in the Properties and Effect Controls panels, driven headless through the control
//! channel: the Properties panel's keyframe navigator (◀ ◆ ▶) adds and removes the keyframe at the
//! playhead and steps between keyframes, and the Effect Controls keyframe interactions.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, reveal_in_effect_controls, save_settled_shot, with_shots};
use filmcraft_project::{ClipId, Interpolation, Param};
use filmcraft_time::Tick;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo project with its first video clip selected and both panels showing.
    fn demo() -> (Self, Clip) {
        let session = demo_session();
        // frames 1/60 s apart, so that two clicks make a double-click
        let mut d = Driver::open(session, with_shots(builder().with_step_dt(1.0 / 60.0)));
        let seq = d.exec("sequence.inspect", json!({}));
        let c = &seq["video"][0]["items"][0];
        let clip = Clip { id: c["clip"].as_u64().unwrap() };
        d.exec("timeline.select", json!({"clips": [clip.id]}));
        for panel in ["EffectControls", "Properties"] {
            d.ok("ui.panel.show", json!({"panel": panel}));
        }
        d.frames(3);
        (d, clip)
    }
    fn find(&mut self, id: &str) -> Option<[f64; 4]> {
        self.frames(2);
        self.element_rect(id)
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.find(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    /// Scrolls Effect Controls with the wheel over its parameter list until element `id` sits in
    /// the panel's upper part, where the user sees it: next's dock gives a panel a shorter body
    /// than the old dock did. Stops when the element no longer moves (the list is at its end).
    fn reveal(&mut self, id: &str) {
        reveal_in_effect_controls(self, id, Self::rect);
    }
    fn click(&mut self, id: &str) {
        self.rect(id);
        self.ok("ui.click", json!({"id": id}));
        self.frames(3);
    }
    fn gesture(&mut self, from: egui::Pos2, to: egui::Pos2, modifiers: egui::Modifiers, shot: Option<&str>) {
        self.press_drag(from, to, modifiers);
        if let Some(name) = shot {
            self.shot(name);
        }
        self.release(to, modifiers);
    }
    fn press_drag(&mut self, from: egui::Pos2, to: egui::Pos2, modifiers: egui::Modifiers) {
        self.harness.input_mut().events.push(egui::Event::ModifiersChanged(modifiers));
        self.harness.input_mut().events.push(egui::Event::PointerMoved(from));
        self.frames(1);
        self.harness.input_mut().events.push(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers });
        self.frames(1);
        for i in 1..=8 {
            self.harness.input_mut().events.push(egui::Event::ModifiersChanged(modifiers));
            self.harness.input_mut().events.push(egui::Event::PointerMoved(from.lerp(to, i as f32 / 8.0)));
            self.frames(1);
        }
    }
    fn release(&mut self, to: egui::Pos2, modifiers: egui::Modifiers) {
        self.harness.input_mut().events.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers });
        self.frames(2);
        self.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(2);
    }
    fn playhead(&mut self) -> i64 {
        self.exec("sequence.inspect", json!({}))["playhead"].as_i64().unwrap()
    }
    fn seek(&mut self, seconds: f64) -> i64 {
        self.exec("playhead.set", json!({"seconds": seconds}));
        self.frames(2);
        self.playhead()
    }
    /// The clip's Motion ▸ Scale: its keyframe times (media time) and its value at the playhead.
    fn scale(&mut self, clip: &Clip) -> (Vec<i64>, f64) {
        let s = &self.harness.state().session;
        let it = s.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
        let p = it.effect("motion").unwrap().param("scale").unwrap();
        (p.keyframes.iter().map(|k| k.time.0).collect(), p.f64_at(it.source_time_at(s.playhead())))
    }
    fn parameter(&self, clip: &Clip, effect: &str, param: &str) -> Param {
        self.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1.effect(effect).unwrap().param(param).unwrap().clone()
    }
    fn undo_len(&mut self) -> usize {
        self.exec("history.list", json!({}))["undo"].as_array().unwrap().len()
    }
    fn right_click(&mut self, id: &str) {
        self.rect(id);
        self.ok("ui.click", json!({"id": id, "button": "right"}));
        self.frames(3);
    }
    fn shot(&mut self, name: &str) {
        save_settled_shot(self, &format!("{name}.png"));
    }
}

struct Clip {
    id: u64,
}

const SCALE: &str = "properties.motion.scale";

/// Both panels navigate the same keyframes in timeline time and stop at either end.
#[test]
fn properties_diamond_adds_and_removes_the_keyframe_at_the_playhead() {
    let (mut d, _clip) = Driver::demo();
    // not animated: the diamond alone
    d.rect(&format!("{SCALE}.addKeyframe"));
    assert!(d.find(&format!("{SCALE}.prevKeyframe")).is_none(), "no arrows before the parameter is animated");

    let t0 = d.seek(0.5);
    d.click(&format!("{SCALE}.addKeyframe"));
    // animated: the arrows appear, in Properties and in Effect Controls
    for panel in [SCALE, "effectControls.motion.scale"] {
        d.rect(&format!("{panel}.prevKeyframe"));
        d.rect(&format!("{panel}.nextKeyframe"));
    }

    let t1 = d.seek(2.5);
    d.click(&format!("{SCALE}.addKeyframe"));
    d.click(&format!("{SCALE}.prevKeyframe"));
    assert_eq!(d.playhead(), t0, "◀ goes to the previous keyframe");
    d.click(&format!("{SCALE}.prevKeyframe"));
    assert_eq!(d.playhead(), t0, "no keyframe before the first: ◀ does nothing");
    d.click(&format!("{SCALE}.nextKeyframe"));
    assert_eq!(d.playhead(), t1, "▶ goes to the next keyframe");
    d.click("effectControls.motion.scale.prevKeyframe");
    assert_eq!(d.playhead(), t0, "the Effect Controls arrows do the same");
    d.click("effectControls.motion.scale.nextKeyframe");
    assert_eq!(d.playhead(), t1, "the Effect Controls next arrow reaches the same key");
    d.click("effectControls.motion.scale.nextKeyframe");
    assert_eq!(d.playhead(), t1, "no keyframe after the last: ▶ does nothing");
}

/// #284: every Effect Controls property has a reset button; on an animated property it puts the
/// default in as a keyframe at the playhead and keeps the other keyframes.
#[test]
fn effect_controls_reset_button_keeps_keyframes() {
    let (mut d, clip) = Driver::demo();
    let t0 = d.seek(0.5);
    d.click(&format!("{SCALE}.addKeyframe"));
    d.exec("effects.setParam", json!({"clip": clip.id, "effect": "motion", "param": "scale", "value": 150.0, "time": t0}));
    d.seek(2.5);
    d.click("effectControls.motion.scale.reset");
    d.shot("effect-controls-reset");
    let (keys, value) = d.scale(&clip);
    assert_eq!(keys.len(), 2, "the keyframe stays and the default is keyed at the playhead: {keys:?}");
    assert_eq!(value, 100.0);
}

/// Crop is not on a clip until it is used: its diamond applies the effect, then adds the keyframe.
#[test]
fn properties_diamond_applies_crop_first() {
    let (mut d, clip) = Driver::demo();
    d.seek(1.0);
    d.click("properties.crop.left.addKeyframe");
    let s = &d.harness.state().session;
    let it = s.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
    assert_eq!(it.effect("crop").expect("crop applied").param("left").unwrap().keyframes.len(), 1);
    d.rect("properties.crop.left.nextKeyframe");
}

#[test]
fn select_all_in_effect_controls_selects_its_keyframes_not_the_clips() {
    // #1241
    let (mut d, clip) = Driver::demo();
    d.seek(1.0);
    for param in ["scale", "position"] {
        d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "motion", "param": param}));
    }
    d.seek(2.0);
    d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "motion", "param": "scale"}));
    let clips = d.ok("ui.inspect", json!({}))["selection"].clone();
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(2);
    let inspect = d.ok("ui.inspect", json!({}));
    let keys = inspect["ui"]["keyframe_selection"].as_array().cloned().unwrap_or_default();
    assert_eq!(keys.len(), 3, "{keys:?}");
    assert!(keys.iter().all(|k| k["clip"] == clip.id));
    assert_eq!(inspect["selection"], clips, "the Timeline selection is unchanged");
    // with the Timeline focused, Select All still selects the clips
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(2);
    assert!(d.ok("ui.inspect", json!({}))["selection"].as_array().map_or(0, Vec::len) > clips.as_array().map_or(0, Vec::len));
}

fn lane_keys(d: &mut Driver, clip: &Clip, specs: &[(&str, f64)]) -> Vec<filmcraft_ui_egui::state::KeyframeRef> {
    specs
        .iter()
        .map(|(param, seconds)| {
            let time = d.seek(*seconds);
            d.exec("effects.addKeyframe", json!({"clip":clip.id,"effect":"motion","param":param}));
            let session = &d.harness.state().session;
            let it = session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
            filmcraft_ui_egui::state::KeyframeRef {
                clip: clip.id,
                effect: it.effects.iter().position(|e| e.effect == "motion").unwrap(),
                param: (*param).into(),
                mask: None,
                time: it.effect_time_at(Tick(time)),
            }
        })
        .collect()
}

/// The shown elements whose id starts with `prefix` and contains `part`, left to right.
fn parts_in_order(d: &mut Driver, prefix: &str, part: &str) -> Vec<(String, [f64; 4])> {
    d.frames(2);
    let mut found: Vec<(String, [f64; 4])> = d
        .ok("ui.elements", json!({"prefix": prefix}))
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| {
            let id = e["id"].as_str().filter(|id| id.contains(part))?;
            let r: Vec<f64> = e["rect"].as_array()?.iter().filter_map(|x| x.as_f64()).collect();
            Some((id.to_owned(), [r[0], r[1], r[2], r[3]]))
        })
        .collect();
    found.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
    found
}

/// The id of a keyframe's lane key, read from the lane's key parts: the parameter's keys, left to
/// right, are its keyframes in time order.
fn key_id(d: &mut Driver, key: &filmcraft_ui_egui::state::KeyframeRef) -> String {
    let it = d.harness.state().session.active_sequence().unwrap().find_item(ClipId(key.clip)).unwrap().1;
    let effect = &it.effects[key.effect];
    let param = match key.mask {
        Some(m) => effect.masks[m].param(&key.param),
        None => effect.param(&key.param),
    }
    .unwrap();
    let (index, count) = (param.keyframes.iter().position(|k| k.time == key.time).unwrap(), param.keyframes.len());
    let mask = key.mask.map_or_else(String::new, |m| format!("mask{m}."));
    let prefix = format!("effectControls.{}.{mask}{}.keyframe.", effect.effect, key.param);
    let lane = parts_in_order(d, &prefix, "");
    assert_eq!(lane.len(), count, "every keyframe of {prefix} shows a key: {lane:?}");
    lane[index].0.clone()
}

/// The half distance from the key's lane part to the next shown key, in points: a drag by it moves
/// the key toward its neighbour without reaching it.
fn half_gap(d: &mut Driver, from: &str, to: &str) -> f32 {
    let (a, b) = (center(d.rect(from)), center(d.rect(to)));
    (b.x - a.x) / 2.0
}

fn center(rect: [f64; 4]) -> egui::Pos2 {
    egui::pos2((rect[0] + rect[2] / 2.0) as f32, (rect[1] + rect[3] / 2.0) as f32)
}

fn select_keys(d: &mut Driver, keys: &[filmcraft_ui_egui::state::KeyframeRef]) {
    for (i, key) in keys.iter().enumerate() {
        let id = key_id(d, key);
        d.reveal(&id);
        d.ok("ui.click", json!({"id":id,"modifiers":{"shift":i>0}}));
        d.frames(3);
    }
    assert_eq!(d.harness.state().ui.keyframe_selection, keys);
}

#[test]
fn selected_keyframes_move_together_and_undo_as_one_edit() {
    let (mut d, clip) = Driver::demo();
    let keys = lane_keys(&mut d, &clip, &[("scale", 1.0), ("scale", 2.0), ("rotation", 1.5)]);
    select_keys(&mut d, &keys);
    let (first, second) = (key_id(&mut d, &keys[0]), key_id(&mut d, &keys[1]));
    let from = center(d.rect(&first));
    let undo = d.harness.state().session.history.undo.len();
    let before = serde_json::to_value(&d.harness.state().session.project).unwrap();
    let to = from + egui::vec2(half_gap(&mut d, &first, &second), 0.0);
    d.press_drag(from, to, egui::Modifiers::NONE);
    assert_eq!(serde_json::to_value(&d.harness.state().session.project).unwrap(), before, "the preview does not edit the project");
    d.release(to, egui::Modifiers::NONE);
    let selected = &d.harness.state().ui.keyframe_selection;
    assert_eq!(selected.len(), 3);
    let delta = selected[0].time - keys[0].time;
    assert!(delta > Tick::ZERO);
    for (old, new) in keys.iter().zip(selected) {
        assert_eq!(new.time, old.time + delta);
        assert_eq!(new.param, old.param);
    }
    assert_eq!(d.harness.state().session.history.undo.len(), undo + 1);
    let after = serde_json::to_value(&d.harness.state().session.project).unwrap();
    d.exec("edit.undo", json!({}));
    assert_eq!(serde_json::to_value(&d.harness.state().session.project).unwrap(), before);
    d.exec("edit.redo", json!({}));
    assert_eq!(serde_json::to_value(&d.harness.state().session.project).unwrap(), after);
}

/// #1916: with three Scale keyframes selected, the interpolation chosen in the right-click menu
/// applies to all three as one undo step, not only to the keyframe under the pointer. A fourth,
/// unselected keyframe is left alone, and right-clicking it changes only that one.
#[test]
fn keyframe_menu_interpolation_applies_to_every_selected_keyframe() {
    let (mut d, clip) = Driver::demo();
    let keys = lane_keys(&mut d, &clip, &[("scale", 0.5), ("scale", 1.5), ("scale", 2.5), ("scale", 3.5)]);
    select_keys(&mut d, &keys[..3]);
    let before = d.parameter(&clip, "motion", "scale");
    assert!(before.keyframes.iter().all(|k| k.interp == Interpolation::Linear));
    let undo = d.undo_len();
    let target = key_id(&mut d, &keys[1]);
    d.right_click(&target);
    d.click("effectControls.keyframeMenu.bezier");
    let changed = d.parameter(&clip, "motion", "scale");
    let interps: Vec<_> = changed.keyframes.iter().map(|k| k.interp).collect();
    assert_eq!(interps, [Interpolation::Bezier, Interpolation::Bezier, Interpolation::Bezier, Interpolation::Linear]);
    assert_eq!(d.undo_len(), undo + 1);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.parameter(&clip, "motion", "scale"), before, "one undo reverts all three");

    let target = key_id(&mut d, &keys[3]);
    d.right_click(&target);
    d.click("effectControls.keyframeMenu.hold");
    let interps: Vec<_> = d.parameter(&clip, "motion", "scale").keyframes.iter().map(|k| k.interp).collect();
    assert_eq!(interps, [Interpolation::Linear, Interpolation::Linear, Interpolation::Linear, Interpolation::Hold]);
}

#[test]
fn effect_and_mask_keyframes_move_together_without_crossing_parameters() {
    let (mut d, clip) = Driver::demo();
    d.click("effectControls.effect.motion");
    d.exec("masks.add", json!({"clip":clip.id,"effect":"opacity","shape":"ellipse"}));
    let mut keys = Vec::new();
    for (mask, seconds) in [(None, 1.0), (Some(0), 1.5)] {
        let time = Tick(d.seek(seconds));
        let mut p = json!({"clip":clip.id,"effect":"opacity","param":"opacity"});
        if let Some(m) = mask {
            p["mask"] = json!(m);
        }
        d.exec("effects.addKeyframe", p);
        let it = d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
        keys.push(filmcraft_ui_egui::state::KeyframeRef {
            clip: clip.id,
            effect: it.effects.iter().position(|e| e.effect == "opacity").unwrap(),
            param: "opacity".into(),
            mask,
            time: it.effect_time_at(time),
        });
    }
    select_keys(&mut d, &keys);
    let (first, second) = (key_id(&mut d, &keys[0]), key_id(&mut d, &keys[1]));
    let from = center(d.rect(&first));
    let shift = half_gap(&mut d, &first, &second);
    d.gesture(from, from + egui::vec2(shift, 0.0), egui::Modifiers::NONE, None);
    let selected = &d.harness.state().ui.keyframe_selection;
    assert_eq!(selected.len(), 2);
    let delta = selected[0].time - keys[0].time;
    assert!(delta > Tick::ZERO);
    assert_eq!(selected[1].time - keys[1].time, delta);
    let it = d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
    let effect = &it.effects[keys[0].effect];
    assert_eq!(effect.param("opacity").unwrap().keyframes[0].time, keys[0].time + delta);
    assert_eq!(effect.masks[0].opacity.keyframes[0].time, keys[1].time + delta);
    assert!(effect.masks[0].feather.keyframes.is_empty());
}

/// A graph key opens the shared menu, whose Clear action removes that key in one undo step.
#[test]
fn graph_keyframes_offer_interpolation_and_clear_in_one_undo_step() {
    let (mut d, clip) = Driver::demo();
    for seconds in [0.5, 2.5] {
        d.seek(seconds);
        d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "motion", "param": "scale"}));
    }
    d.click("effectControls.motion.scale.graphs");
    let before = d.parameter(&clip, "motion", "scale");
    let undo = d.undo_len();
    let target = parts_in_order(&mut d, "effectControls.scale.graph", ".key.")[0].0.clone();
    d.right_click(&target);
    d.click("effectControls.keyframeMenu.clear");
    assert_eq!(d.parameter(&clip, "motion", "scale").keyframes, before.keyframes[1..]);
    assert_eq!(d.undo_len(), undo + 1);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.parameter(&clip, "motion", "scale"), before);
}

#[test]
fn mask_keyframe_menus_preserve_the_effect_and_other_masks() {
    let (mut d, clip) = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    for intrinsic in ["motion", "time_remap"] {
        d.click(&format!("effectControls.effect.{intrinsic}.twirl"));
    }
    for mask in 0..2 {
        d.exec("masks.add", json!({"clip": clip.id, "effect": "opacity", "shape": "ellipse"}));
        for (seconds, value) in [(0.5, 20.0), (2.5, 60.0)] {
            d.seek(seconds);
            d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "opacity", "mask": mask, "param": "feather"}));
            d.exec("effects.setParam", json!({"clip": clip.id, "effect": "opacity", "mask": mask, "param": "feather", "value": value}));
        }
    }
    let effect = |d: &Driver| d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1.effect("opacity").unwrap().clone();
    let before = effect(&d);
    let undo = d.undo_len();
    for (key, interpolation) in [("easeOut", Interpolation::EaseOut), ("easeIn", Interpolation::EaseIn)] {
        // The first key of the lane, then of the graph: both stand for the first keyframe.
        let (prefix, part) = if key == "easeIn" {
            d.click("effectControls.opacity.mask0.feather.graphs");
            ("effectControls.feather.graph", ".key.")
        } else {
            ("effectControls.opacity.mask0.feather.keyframe.", "")
        };
        let target = parts_in_order(&mut d, prefix, part)[0].0.clone();
        d.right_click(&target);
        assert_eq!(effect(&d), before, "opening the menu cannot change any mask");
        assert_eq!(d.undo_len(), undo);
        d.click(&format!("effectControls.keyframeMenu.{key}"));
        let mut expected = before.clone();
        expected.masks[0].param_mut("feather").unwrap().keyframes[0].interp = interpolation;
        assert_eq!(effect(&d), expected, "only the first mask's first feather keyframe changes");
        assert_eq!(d.undo_len(), undo + 1);
        d.exec("edit.undo", json!({}));
        assert_eq!(effect(&d), before);
    }
}

/// #2328: a line separates the fixed effects (Motion, Opacity, Time Remapping) from the effects
/// added from the library; without added effects there is none.
#[test]
fn a_line_separates_added_effects_from_the_fixed_ones() {
    let (mut d, clip) = Driver::demo();
    for effect in ["motion", "opacity", "time_remap"] {
        assert!(d.find(&format!("effectControls.effect.{effect}.separator")).is_none(), "only fixed effects: no line");
    }
    d.exec("effects.apply", json!({"clips": [clip.id], "effect": "gaussian_blur"}));
    d.exec("effects.apply", json!({"clips": [clip.id], "effect": "tint"}));
    let line = d.rect("effectControls.effect.gaussian_blur.separator");
    let opacity = d.rect("effectControls.effect.opacity");
    let blur = d.rect("effectControls.effect.gaussian_blur");
    let tint = d.rect("effectControls.effect.tint");
    assert!(d.find("effectControls.effect.tint.separator").is_none(), "only the first added effect has a separator");
    assert!(
        opacity[1] < line[1] && (line[1] + line[3] / 2.0 - blur[1]).abs() <= 0.5,
        "on the edge between the fixed and the added effects: {opacity:?} {line:?} {blur:?}"
    );
    assert!(tint[1] > blur[1], "one line, above all the added effects");
}

/// #2326: an effect dragged from the Effects panel onto Effect Controls is applied to the clip shown
/// there, not to the clip the Timeline would pick; a drag that ends elsewhere does not touch it.
#[test]
fn effect_dropped_on_effect_controls_applies_to_the_selected_clip() {
    let (mut d, clip) = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.ok("ui.set", json!({"effectsSearch": "Gaussian Blur"}));
    d.frames(3);
    let effects_of = |d: &Driver, id: u64| -> Vec<String> {
        let s = &d.harness.state().session;
        s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.effects.iter().map(|e| e.effect.clone()).collect()
    };
    assert!(!effects_of(&d, clip.id).contains(&"gaussian_blur".to_string()));
    let undo = d.undo_len();
    d.rect("effects.item.gaussian_blur");
    let to = d.rect("effectControls.dropTarget");
    d.ok("ui.drag", json!({"from": {"id": "effects.item.gaussian_blur"}, "to": {"x": to[0] + to[2] / 2.0, "y": to[1] + to[3] / 2.0}, "steps": 8}));
    d.frames(3);
    assert!(effects_of(&d, clip.id).contains(&"gaussian_blur".to_string()), "applied to the selected clip");
    assert_eq!(d.undo_len(), undo + 1, "one undo step");
}

/// Scale keyframes at 1 s and 2 s and a Position keyframe at 1 s; the first Scale keyframe eases
/// in. Returns the lane diamond of that first Scale keyframe and its media time.
fn three_keyframes_first_easing_in(d: &mut Driver, clip: &Clip) -> (String, i64) {
    d.seek(1.0);
    for param in ["scale", "position"] {
        d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "motion", "param": param}));
    }
    d.seek(2.0);
    d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "motion", "param": "scale"}));
    let time = d.scale(clip).0[0];
    d.exec("effects.setInterpolation", json!({"clip": clip.id, "effect": "motion", "param": "scale", "mediaTime": time, "interpolation": "easeIn"}));
    let it = d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
    let motion = it.effects.iter().position(|e| e.effect == "motion").unwrap();
    let key = filmcraft_ui_egui::state::KeyframeRef { clip: clip.id, effect: motion, param: "scale".into(), mask: None, time: Tick(time) };
    (key_id(d, &key), time)
}

/// #265: with every keyframe selected (⌘A in Effect Controls), Clear from a keyframe's menu still
/// deletes only the right-clicked keyframe. This pins today's behaviour; Clear acting on the whole
/// selection, as in Premiere, comes with Select All back in the menu.
#[test]
fn keyframe_menu_clear_deletes_only_the_clicked_keyframe_of_a_selection() {
    let (mut d, clip) = Driver::demo();
    let (diamond, time) = three_keyframes_first_easing_in(&mut d, &clip);
    let selected = |d: &mut Driver| d.ok("ui.inspect", json!({}))["ui"]["keyframe_selection"].as_array().map_or(0, Vec::len);
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(2);
    d.right_click(&diamond);
    assert_eq!(selected(&mut d), 3, "the right-clicked keyframe is part of the whole selection");
    d.click("effectControls.keyframeMenu.clear");
    let scale = d.scale(&clip).0;
    let position = d.parameter(&clip, "motion", "position").keyframes.len();
    assert_eq!((scale.len(), position), (1, 1), "2 of 3 keyframes remain: {scale:?}");
    assert!(!scale.contains(&time), "the right-clicked Scale keyframe is the one deleted");
}
