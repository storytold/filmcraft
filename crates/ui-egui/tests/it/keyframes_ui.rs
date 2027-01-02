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

#[test]
fn legacy_blur_keeps_distinct_typed_strengths_above_3000() {
    let (mut d, clip) = Driver::demo();
    let effect = "gaussian_blur_legacy";
    let field = "effectControls.gaussian_blur_legacy.blurriness";
    d.exec("effects.apply", json!({"clips": [clip.id], "effect": effect}));
    let start = d.seek(0.0);
    d.exec("effects.toggleAnimation", json!({"clip": clip.id, "effect": effect, "param": "blurriness", "time": start}));
    for (time, value) in [(start, 25), (d.seek(2.0), 100)] {
        d.exec("effects.setParam", json!({"clip": clip.id, "effect": effect, "param": "blurriness", "time": time, "value": value}));
    }
    d.reveal(field);
    let check = |d: &Driver, expected| {
        let p = d.parameter(&clip, effect, "blurriness");
        assert_eq!(p.keyframes.len(), 2);
        assert_eq!(p.keyframes[0].value.as_f64(), Some(25.0));
        assert_eq!(p.keyframes[1].value.as_f64(), Some(expected));
    };
    check(&d, 100.0);
    for (text, expected) in [("3001", 3001.0), ("9999", 9999.0), ("-1", 0.0)] {
        d.click(field);
        d.ok("ui.key", json!({"key": "A", "command": true}));
        d.frames(2);
        d.ok("ui.type", json!({"text": text}));
        d.frames(2);
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(3);
        check(&d, expected);
    }
    for expected in [9999.0, 3001.0, 100.0] {
        d.exec("edit.undo", json!({}));
        check(&d, expected);
    }
    for expected in [3001.0, 9999.0, 0.0] {
        d.exec("edit.redo", json!({}));
        check(&d, expected);
    }
}

/// Cycle length stays visible while inactive. Its field and keys become editable together.
#[test]
fn cycle_length_follows_cycle_evolution_without_losing_keys() {
    let (mut d, clip) = Driver::demo();
    let effect = "turbulent_displace";
    let cycle = "effectControls.turbulent_displace.cycle";
    let length = "effectControls.turbulent_displace.cycle_revs";
    let stopwatch = "effectControls.turbulent_displace.cycle_revs.stopwatch";
    d.exec("effects.apply", json!({"clips": [clip.id], "effect": effect}));
    d.reveal(length);
    let edit = |d: &mut Driver| {
        d.click(length);
        d.ok("ui.key", json!({"key": "A", "command": true}));
        d.frames(2);
        d.ok("ui.type", json!({"text": "3"}));
        d.frames(2);
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(3);
        d.click(stopwatch);
    };
    let state = |d: &Driver| {
        let p = d.parameter(&clip, effect, "cycle_revs");
        (p.value.as_f64(), p.keyframes.len())
    };

    let start = d.undo_len();
    edit(&mut d);
    assert_eq!(state(&d), (Some(1.0), 0));
    assert_eq!(d.undo_len(), start);

    d.click(cycle);
    edit(&mut d);
    assert_eq!(state(&d), (Some(3.0), 1));
    d.click("effectControls.turbulent_displace.cycle.reset");
    let after_reset = d.undo_len();
    d.click("effectControls.turbulent_displace.cycle_revs.reset");
    d.click(stopwatch);
    assert_eq!(state(&d), (Some(3.0), 1));
    assert_eq!(d.undo_len(), after_reset);

    d.ok("ui.key", json!({"key": "Z", "command": true}));
    d.frames(3);
    assert_eq!(d.parameter(&clip, effect, "cycle").value.as_bool(), Some(true));
    assert_eq!(state(&d), (Some(3.0), 1));
    d.exec("edit.redo", json!({}));
    d.frames(3);
    assert_eq!(d.parameter(&clip, effect, "cycle").value.as_bool(), Some(false));
    assert_eq!(state(&d), (Some(3.0), 1));

    // Even when the only keys are inactive, Select All must not spread to the Timeline.
    d.exec("timeline.select", json!({"clips": [clip.id]}));
    d.frames(3);
    let clips = d.ok("ui.inspect", json!({}))["selection"].clone();
    let select_all = |d: &mut Driver| {
        d.ok("ui.set", json!({"focused": "EffectControls"}));
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        d.frames(3);
    };
    select_all(&mut d);
    assert_eq!(d.ok("ui.inspect", json!({}))["selection"], clips);
    assert!(d.harness.state().ui.keyframe_selection.is_empty());

    d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": effect, "param": "seed"}));
    select_all(&mut d);
    let selected = &d.harness.state().ui.keyframe_selection;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].param, "seed");
}

struct Clip {
    id: u64,
}

const SCALE: &str = "properties.motion.scale";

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

/// #5979: the forward Delete key is also Project ▸ Clear, application-wide. In 0.21.1, Delete with
/// Effect Controls focused ran that Clear, removing the sequence still selected in the Project panel
/// instead of the keyframes. Delete and Backspace in Effect Controls leave the Project panel's items alone.
#[test]
fn delete_in_effect_controls_keeps_the_sequence_selected_in_project() {
    let (mut d, clip) = Driver::demo();
    three_keyframes_first_easing_in(&mut d, &clip);
    let seq = d.harness.state().session.state.active_sequence.unwrap();
    d.exec("project.select", json!({"items": [seq.0]}));
    d.ok("ui.set", json!({"focused": "EffectControls"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(2);
    assert!(d.harness.state().session.state.project_selection.contains(&seq), "the sequence is still selected in Project");
    for key in ["Delete", "Backspace"] {
        d.ok("ui.key", json!({"key": key}));
        d.frames(2);
        let s = &d.harness.state().session;
        assert!(s.project.item(seq).is_some(), "{key} in Effect Controls removed the sequence selected in Project");
        assert_eq!(s.state.active_sequence, Some(seq), "{key} in Effect Controls closed the open sequence");
    }
    // The same key with the Project panel focused is its Clear, so the Delete press above reached the keymap.
    d.ok("ui.set", json!({"focused": "Project"}));
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(2);
    assert!(d.harness.state().session.project.item(seq).is_none(), "Delete in the Project panel clears the selected sequence");
}

/// Select All from the Motion heading selects keys across lanes without giving the
/// lane widget keyboard focus. The panel must handle the next key itself.
#[test]
fn delete_after_select_all_from_motion_clears_the_keys_in_one_edit() {
    for key in ["Delete", "Backspace"] {
        let (mut d, clip) = Driver::demo();
        three_keyframes_first_easing_in(&mut d, &clip);
        let seq = d.harness.state().session.state.active_sequence.unwrap();
        d.exec("project.select", json!({"items": [seq.0]}));
        d.click("effectControls.effect.motion");
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        d.frames(3);
        assert_eq!(d.harness.state().ui.keyframe_selection.len(), 3);
        let undo = d.undo_len();
        d.ok("ui.key", json!({"key": key}));
        d.frames(3);
        let s = &d.harness.state().session;
        assert!(s.project.item(seq).is_some() && s.state.project_selection.contains(&seq));
        assert!(d.scale(&clip).0.is_empty(), "{key} left the Scale keys");
        assert!(d.parameter(&clip, "motion", "position").keyframes.is_empty());
        assert!(d.harness.state().ui.keyframe_selection.is_empty());
        assert_eq!(d.undo_len(), undo + 1);
        d.exec("edit.undo", json!({}));
        assert_eq!((d.scale(&clip).0.len(), d.parameter(&clip, "motion", "position").keyframes.len()), (2, 1));
    }
}

/// Pressing an effect or mask row replaces the earlier lane target, so Delete acts on that row.
#[test]
fn selecting_an_effect_or_mask_row_supersedes_old_keyframe_selection() {
    // Reproduce the reported case: a Motion key is selected, then Blur is explicitly selected.
    let (mut effect_driver, clip) = Driver::demo();
    effect_driver.exec("effects.apply", json!({"clips": [clip.id], "effect": "gaussian_blur_legacy"}));
    effect_driver.exec("effects.select", json!({"clip": clip.id, "effect": "motion"}));
    let keys = lane_keys(&mut effect_driver, &clip, &[("scale", 1.0)]);
    select_keys(&mut effect_driver, &keys);
    effect_driver.reveal("effectControls.effect.gaussian_blur_legacy");
    effect_driver.click("effectControls.effect.gaussian_blur_legacy");
    assert!(effect_driver.harness.state().ui.keyframe_selection.is_empty());

    let undo = effect_driver.undo_len();
    effect_driver.ok("ui.key", json!({"key": "Delete"}));
    effect_driver.frames(3);
    let item = effect_driver.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
    assert!(item.effect("gaussian_blur_legacy").is_none(), "Delete removes the explicitly selected effect");
    assert_eq!(effect_driver.scale(&clip).0.len(), 1, "the previous Motion key remains");
    assert_eq!(effect_driver.undo_len(), undo + 1);
    effect_driver.exec("edit.undo", json!({}));
    effect_driver.frames(2);
    let item = effect_driver.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
    assert!(item.effect("gaussian_blur_legacy").is_some(), "Undo restores the effect");
    assert_eq!(effect_driver.scale(&clip).0.len(), 1, "Undo does not change the earlier Motion key");

    // The same rule applies to an explicit mask-row selection and preserves mask deletion routing.
    let (mut mask_driver, clip) = Driver::demo();
    mask_driver.exec("effects.apply", json!({"clips": [clip.id], "effect": "transform"}));
    mask_driver.exec("masks.add", json!({"clip": clip.id, "effect": "transform", "shape": "ellipse"}));
    mask_driver.exec("masks.select", json!({"none": true}));
    let keys = lane_keys(&mut mask_driver, &clip, &[("scale", 1.0)]);
    select_keys(&mut mask_driver, &keys);
    mask_driver.reveal("effectControls.transform.mask0");
    mask_driver.click("effectControls.transform.mask0");
    assert!(mask_driver.harness.state().ui.keyframe_selection.is_empty());
    assert!(mask_driver.harness.state().session.state.selected_mask.is_some());

    let undo = mask_driver.undo_len();
    mask_driver.ok("ui.key", json!({"key": "Delete"}));
    mask_driver.frames(3);
    let item = mask_driver.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
    assert!(item.effect("transform").unwrap().masks.is_empty(), "Delete removes the explicitly selected mask");
    assert_eq!(mask_driver.scale(&clip).0.len(), 1, "the previous Motion key remains");
    assert_eq!(mask_driver.undo_len(), undo + 1);
    mask_driver.exec("edit.undo", json!({}));
    mask_driver.frames(2);
    let item = mask_driver.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1;
    assert_eq!(item.effect("transform").unwrap().masks.len(), 1, "Undo restores the mask");
    assert_eq!(mask_driver.scale(&clip).0.len(), 1, "Undo does not change the earlier Motion key");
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
        // A Shift-click is a pointer click with Shift held, at the key's point.
        let at = center(d.rect(&id));
        d.ok("ui.click", json!({"x":at.x,"y":at.y,"modifiers":{"shift":i>0}}));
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
    let moved = selected.clone();
    let after = serde_json::to_value(&d.harness.state().session.project).unwrap();
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.keyframe_selection, keys);
    assert_eq!(serde_json::to_value(&d.harness.state().session.project).unwrap(), before);
    d.exec("edit.redo", json!({}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.keyframe_selection, moved);
    assert_eq!(serde_json::to_value(&d.harness.state().session.project).unwrap(), after);

    d.app().ui.keyframe_selection.clear();
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert!(d.harness.state().ui.keyframe_selection.is_empty(), "undo respects a later deselection");
}

#[test]
fn redoing_rotation_keeps_the_explicitly_selected_scale_key() {
    let (mut d, clip) = Driver::demo();
    let keys = lane_keys(&mut d, &clip, &[("scale", 1.0), ("scale", 2.0), ("rotation", 1.5)]);
    select_keys(&mut d, &keys[..1]);
    let (first, second) = (key_id(&mut d, &keys[0]), key_id(&mut d, &keys[1]));
    let (from, to) = (center(d.rect(&first)), center(d.rect(&second)));
    d.gesture(from, to, egui::Modifiers::NONE, None);
    assert_eq!(d.harness.state().ui.keyframe_selection, keys[1..2]);

    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.keyframe_selection, keys[..1]);
    // The restored second key has the same identity as the moved first key.
    select_keys(&mut d, &keys[1..2]);
    d.exec("edit.undo", json!({}));
    d.frames(3);
    assert!(d.parameter(&clip, "motion", "rotation").keyframes.is_empty());
    assert_eq!(d.harness.state().ui.keyframe_selection, keys[1..2]);
    d.exec("edit.redo", json!({}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.keyframe_selection, keys[1..2]);
}

#[test]
fn jumping_over_two_moves_in_history_keeps_the_same_keys_selected() {
    let (mut d, clip) = Driver::demo();
    let keys = lane_keys(&mut d, &clip, &[("scale", 1.0), ("scale", 2.0)]);
    select_keys(&mut d, &keys);
    let mut moved = keys.clone();
    for _ in 0..2 {
        let (first, second) = (key_id(&mut d, &moved[0]), key_id(&mut d, &moved[1]));
        let from = center(d.rect(&second));
        let to = from + egui::vec2(half_gap(&mut d, &first, &second), 0.0);
        d.gesture(from, to, egui::Modifiers::NONE, None);
        let selected = &d.harness.state().ui.keyframe_selection;
        assert_eq!(selected.len(), keys.len());
        assert!(selected[0].time > moved[0].time);
        moved.clone_from(selected);
    }

    // The History panel executes every step of a jump before the next frame.
    for _ in 0..2 {
        d.app().session.undo().unwrap();
    }
    d.frames(3);
    assert_eq!(d.harness.state().ui.keyframe_selection, keys);
    for _ in 0..2 {
        d.app().session.redo().unwrap();
    }
    d.frames(3);
    assert_eq!(d.harness.state().ui.keyframe_selection, moved);
}

/// Alt-drag duplicates the selected keyframes as in Premiere: the originals stay, the drop
/// creates copies with the same values, the copies become the selection, one undo reverts.
#[test]
fn alt_drag_copies_keyframes_in_effect_controls() {
    let (mut d, clip) = Driver::demo();
    let keys = lane_keys(&mut d, &clip, &[("scale", 1.0), ("scale", 2.0)]);
    select_keys(&mut d, &keys);
    let (first, second) = (key_id(&mut d, &keys[0]), key_id(&mut d, &keys[1]));
    let from = center(d.rect(&first));
    let undo = d.harness.state().session.history.undo.len();
    let before = serde_json::to_value(&d.harness.state().session.project).unwrap();
    let to = from + egui::vec2(half_gap(&mut d, &first, &second), 0.0);
    let alt = egui::Modifiers { alt: true, ..egui::Modifiers::NONE };
    d.press_drag(from, to, alt);
    assert_eq!(serde_json::to_value(&d.harness.state().session.project).unwrap(), before, "the preview does not edit the project");
    d.release(to, alt);
    let selected = d.harness.state().ui.keyframe_selection.clone();
    assert_eq!(selected.len(), 2, "the copied keyframes become the new selection");
    let delta = selected[0].time - keys[0].time;
    assert!(delta > Tick::ZERO);
    for (old, new) in keys.iter().zip(&selected) {
        assert_eq!(new.time, old.time + delta);
        assert_eq!(new.param, old.param);
    }
    let motion = d.parameter(&clip, "motion", "scale");
    assert_eq!(motion.keyframes.len(), 4, "both originals and copies are present");
    for orig in &keys {
        assert!(motion.keyframes.iter().any(|k| k.time == orig.time), "original {orig:?} stays");
    }
    for copied in &selected {
        assert!(motion.keyframes.iter().any(|k| k.time == copied.time), "copy {copied:?} lands");
    }
    assert_eq!(d.harness.state().session.history.undo.len(), undo + 1);
    let after = serde_json::to_value(&d.harness.state().session.project).unwrap();
    d.exec("edit.undo", json!({}));
    assert_eq!(serde_json::to_value(&d.harness.state().session.project).unwrap(), before);
    assert_eq!(d.parameter(&clip, "motion", "scale").keyframes.len(), 2);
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

const ZOOM_BAR: &str = "effectControls.zoomBar";

impl Driver {
    /// Drags the zoom bar's `end` handle (0 the left one, 1 the right one) to `share` of the track.
    fn drag_zoom_handle(&mut self, end: f64, share: f64) {
        let (thumb, track) = (self.rect(ZOOM_BAR), self.rect("effectControls.zoomBar.track"));
        let (x, y) = (thumb[0] + 2.0 + (thumb[2] - 4.0) * end, thumb[1] + thumb[3] / 2.0);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": track[0] + track[2] * share, "y": y}, "steps": 8}));
        self.frames(4);
    }
    /// The x of the keyframe `id` in its lane.
    fn key_x(&mut self, id: &str) -> f32 {
        center(self.rect(id)).x
    }
    /// How far into its track the zoom bar's thumb starts and ends, 0 to 1.
    fn zoomed(&mut self) -> (f64, f64) {
        let (thumb, track) = (self.rect(ZOOM_BAR), self.rect("effectControls.zoomBar.track"));
        ((thumb[0] - track[0]) / track[2], (thumb[0] + thumb[2] - track[0]) / track[2])
    }
}

/// The demo clip with a Scale keyframe at each of `seconds`, and their ids.
fn scale_keys(seconds: &[f64]) -> (Driver, Clip, Vec<String>) {
    let (mut d, clip) = Driver::demo();
    let specs: Vec<_> = seconds.iter().map(|s| ("scale", *s)).collect();
    let keys = lane_keys(&mut d, &clip, &specs);
    let ids: Vec<_> = keys.iter().map(|key| key_id(&mut d, key)).collect();
    d.reveal(&ids[0]);
    (d, clip, ids)
}

/// #645: the zoom bar under the keyframes zooms, scrolls and jumps as the Timeline's does, and the ruler keeps to it.
#[test]
fn the_zoom_bar_zooms_and_scrolls_the_keyframes() {
    let (mut d, _, ids) = scale_keys(&[1.0, 1.2]);
    d.seek(0.0);
    let (first, gap) = (d.key_x(&ids[0]), d.key_x(&ids[1]) - d.key_x(&ids[0]));
    assert_eq!(d.zoomed(), (0.0, 1.0), "a newly selected clip shows its whole length");
    d.drag_zoom_handle(1.0, 0.4);
    let (zoomed, wide) = (d.key_x(&ids[0]), d.key_x(&ids[1]) - d.key_x(&ids[0]));
    assert!(wide > gap * 2.0, "the keyframes stand further apart: {gap} to {wide}");
    d.shot("effect-controls-zoomed");

    // the ruler shows the times the lanes do
    let ruler = d.rect("effectControls.ruler");
    d.ok("ui.click", json!({"x": zoomed, "y": ruler[1] + 4.0}));
    d.frames(3);
    let (at, frame) = (d.playhead(), d.harness.state().session.sequence_rate().frame_duration().0);
    assert!((at - Tick::from_seconds_f64(1.0).0).abs() <= frame, "the ruler over the keyframe is at its time: {at}");

    let thumb = d.rect(ZOOM_BAR);
    let y = thumb[1] + thumb[3] / 2.0;
    d.ok("ui.drag", json!({"from": {"x": thumb[0] + thumb[2] / 2.0, "y": y}, "to": {"x": thumb[0] + thumb[2] * 0.6, "y": y}, "steps": 8}));
    d.frames(4);
    assert!(d.key_x(&ids[0]) < zoomed, "dragged right, later times come into view");
    assert!((d.key_x(&ids[1]) - d.key_x(&ids[0]) - wide).abs() < 1.0, "at the same zoom");
    let (start, _) = d.zoomed();
    let track = d.rect("effectControls.zoomBar.track");
    d.ok("ui.click", json!({"x": track[0] + track[2] * 0.95, "y": y}));
    d.frames(4);
    assert!(d.zoomed().0 > start, "a click beside the thumb jumps");

    // Alt and the wheel zoom about the pointer, and leave the rows where they are
    let lane = d.rect("effectControls.motion.scale.lane");
    let (from, zoom) = (lane[1], d.zoomed());
    d.ok("ui.scroll", json!({"x": lane[0] + lane[2] / 2.0, "y": lane[1] + lane[3] / 2.0, "dy": 60.0, "modifiers": {"alt": true}}));
    d.frames(10);
    let zoomed = d.zoomed();
    assert!(zoomed.0 > zoom.0 && zoomed.1 < zoom.1, "{zoom:?} to {zoomed:?}");
    assert_eq!(d.rect("effectControls.motion.scale.lane")[1], from);

    // back out to the whole clip, which is as far as it goes
    d.drag_zoom_handle(1.0, 1.2);
    d.drag_zoom_handle(0.0, -0.2);
    assert_eq!(d.zoomed(), (0.0, 1.0));
    assert!((d.key_x(&ids[0]) - first).abs() < 1.0);
}

/// #1533: with the keyframe area in use, Zoom In and Zoom Out zoom it, about the playhead, and leave the Timeline alone.
#[test]
fn zoom_in_and_out_zoom_the_keyframes_about_the_playhead() {
    let (mut d, _, ids) = scale_keys(&[1.0, 2.0]);
    let ruler = d.rect("effectControls.ruler");
    let x = d.key_x(&ids[0]);
    d.ok("ui.click", json!({"x": x, "y": ruler[1] + 4.0}));
    d.frames(3);
    let timeline = |d: &mut Driver| d.ok("ui.inspect", json!({}))["ui"]["timeline"].clone();
    let before = timeline(&mut d);
    for _ in 0..3 {
        d.ok("ui.key", json!({"key": "="}));
        d.frames(3);
    }
    assert!(d.zoomed().1 - d.zoomed().0 < 0.5, "zoomed in: {:?}", d.zoomed());
    assert!((d.key_x(&ids[0]) - x).abs() < 3.0, "the keyframe at the playhead stays where it was");
    assert_eq!(timeline(&mut d), before);

    // the playhead outside the clip: about the middle of what shows, which neither key changes
    d.seek(20.0);
    let middle = |d: &mut Driver| d.zoomed().0 + d.zoomed().1;
    let (from, zoomed) = (middle(&mut d), d.zoomed());
    d.ok("ui.key", json!({"key": "="}));
    d.frames(3);
    assert!(d.zoomed().1 - d.zoomed().0 < zoomed.1 - zoomed.0);
    assert!((middle(&mut d) - from).abs() < 0.05, "{from} to {}", middle(&mut d));
    for _ in 0..8 {
        d.ok("ui.key", json!({"key": "-"}));
        d.frames(3);
    }
    assert_eq!(d.zoomed(), (0.0, 1.0));
}

/// A playhead outside the clip leaves the keyframes in view: showing it would scroll them out.
#[test]
fn the_keyframes_stay_while_the_playhead_is_outside_the_clip() {
    let (mut d, _, ids) = scale_keys(&[1.0, 2.0]);
    let whole = d.key_x(&ids[0]);
    d.seek(20.0);
    assert!((d.key_x(&ids[0]) - whole).abs() < 1.0);
    d.drag_zoom_handle(1.0, 0.6);
    let zoomed = d.key_x(&ids[0]);
    d.seek(21.0);
    assert!((d.key_x(&ids[0]) - zoomed).abs() < 1.0);
    assert!(zoomed > whole);
}

/// Zoomed in, a dragged keyframe keeps under the pointer up to the lane's edge, and a drag covers less time.
#[test]
fn a_keyframe_drags_at_the_zoom() {
    let (mut d, clip, ids) = scale_keys(&[1.0, 1.1]);
    d.drag_zoom_handle(1.0, 0.4);
    let (lane, before) = (d.rect("effectControls.motion.scale.lane"), d.scale(&clip).0);
    let from = center(d.rect(&ids[1]));
    let to = egui::pos2((lane[0] + lane[2]) as f32 - 4.0, from.y);
    let zoom = d.zoomed();
    d.press_drag(from, to, egui::Modifiers::NONE);
    d.frames(20);
    assert_eq!(d.zoomed(), zoom, "the view keeps still under the drag");
    d.release(to, egui::Modifiers::NONE);
    let after = d.scale(&clip).0;
    assert_eq!(after[0], before[0]);
    let shown = Tick(d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1.duration.0);
    let moved = f64::from(to.x - from.x) / lane[2] * (zoom.1 - zoom.0) * shown.seconds();
    let frame = d.harness.state().session.sequence_rate().frame_duration().seconds();
    assert!((Tick(after[1] - before[1]).seconds() - moved).abs() <= frame, "moved by {moved} s: {before:?} to {after:?}");
    assert_eq!(d.harness.state().ui.key_drag, Tick::ZERO);
}

/// Another clip starts on its whole length; the zoom is the first clip's.
#[test]
fn a_zoom_belongs_to_its_clip() {
    let (mut d, clip, _) = scale_keys(&[1.0]);
    d.drag_zoom_handle(1.0, 0.4);
    let other = d.exec("sequence.inspect", json!({}))["video"][0]["items"][1]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [other]}));
    assert_eq!(d.zoomed(), (0.0, 1.0));
    d.exec("timeline.select", json!({"clips": [clip.id]}));
    assert!(d.zoomed().1 < 0.6, "the first clip keeps its zoom: {:?}", d.zoomed());
}

/// Clicks `{row}.nextKeyframe` (or `.prevKeyframe` going back) while it is enabled, at most `most` times: the playhead
/// after each click.
fn step_keys(d: &mut Driver, row: &str, forward: bool, most: usize) -> Vec<i64> {
    let button = format!("{row}.{}", if forward { "nextKeyframe" } else { "prevKeyframe" });
    if row.starts_with("effectControls.") {
        d.reveal(&button);
    }
    let mut stops = Vec::new();
    while stops.len() < most && d.find_element(&button).is_some_and(|button| button["enabled"] == json!(true)) {
        d.click(&button);
        stops.push(d.playhead());
    }
    stops
}

/// The demo project's music clip, its track and its start on a frame.
fn music(d: &Driver) -> (Clip, u64, i64) {
    let session = &d.harness.state().session;
    let rate = session.sequence_rate();
    let seq = session.active_sequence().unwrap();
    let track = seq.audio_tracks.iter().find(|t| t.items.iter().any(|i| i.name == "Ambient_Score.wav")).expect("the music's track");
    let it = track.items.iter().find(|i| i.name == "Ambient_Score.wav").unwrap();
    (Clip { id: it.id.0 }, track.id.0, rate.snap(it.start).0)
}

/// An audio clip moved by part of a frame puts its keys between frames, where the playhead never stands: Next still
/// steps from key to key, Previous is there on a key's frame, and Add/Remove on a key's frame removes that key instead
/// of adding a twin beside it.
#[test]
fn the_navigator_steps_through_keys_between_frames() {
    const LEVEL: &str = "effectControls.volume.level";
    let (mut d, _) = Driver::demo();
    let (clip, track, start) = music(&d);
    let rate = d.harness.state().session.sequence_rate();
    let frame = rate.frame_duration().0;
    for n in [10, 20, 30] {
        d.exec("playhead.set", json!({"time": start + n * frame}));
        d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "volume", "param": "level"}));
    }
    d.exec("timeline.move", json!({"moves": [{"clip": clip.id, "track": track, "time": start + frame * 2 / 5}], "insert": false, "linked": false}));
    let moved = d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1.start;
    assert_ne!(rate.snap(moved), moved, "premise: the music stands between two frames");
    d.exec("timeline.select", json!({"clips": [clip.id], "linked": false}));
    d.seek(0.0);
    let stops = step_keys(&mut d, LEVEL, true, 4);
    assert!(stops.len() == 3 && stops.windows(2).all(|w| w[0] < w[1]), "each Next goes on to the next key: {stops:?}");
    assert_eq!(d.find_element(&format!("{LEVEL}.prevKeyframe")).expect("Previous")["enabled"], json!(true), "Previous steps back from the last key");
    let before = d.parameter(&clip, "volume", "level").keyframes.iter().map(|k| k.time).collect::<Vec<_>>();
    d.click(&format!("{LEVEL}.addKeyframe"));
    let after = d.parameter(&clip, "volume", "level").keyframes.iter().map(|k| k.time).collect::<Vec<_>>();
    assert!(after.len() < before.len() && after.iter().all(|k| before.contains(k)), "Add/Remove on a key's frame removes it: {before:?} to {after:?}");
}

/// Regression: at 23.976 fps a key made on a frame of a slowed clip that starts between frames came back from its media
/// time a tick early, so Next put the playhead on the frame before the key, did not see it there and stepped to the
/// same key again on every press. Next and Previous land on each key's own frame and the next press goes on.
#[test]
fn the_navigator_lands_on_each_keys_frame_at_23_976_on_a_slowed_clip() {
    const LEVEL: &str = "effectControls.volume.level";
    let (mut d, _) = Driver::demo();
    d.exec("sequence.settings", json!({"fps": 23.976}));
    let rate = d.harness.state().session.sequence_rate();
    assert_eq!((rate.num, rate.den), (24000, 1001), "premise: the sequence runs at 23.976");
    let (clip, track, start) = music(&d);
    let frame = rate.frame_duration().0;
    d.exec("timeline.move", json!({"moves": [{"clip": clip.id, "track": track, "time": start + frame * 2 / 5}], "insert": false, "linked": false}));
    d.exec("clip.speedDuration", json!({"clips": [clip.id], "speed": 33.3, "ripple": false}));
    let it = d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1.clone();
    assert!(rate.snap(it.start) != it.start && it.speed < 1.0, "premise: a slowed clip between frames");
    let first = rate.frame_at(it.start) + 1;
    let mut made = Vec::new();
    for n in [10, 20, 30] {
        let at = rate.tick_of(first + n).0;
        d.exec("playhead.set", json!({"time": at}));
        d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "volume", "param": "level"}));
        made.push(at);
    }
    assert_eq!(d.parameter(&clip, "volume", "level").keyframes.len(), 3, "premise: three keys");
    d.exec("timeline.select", json!({"clips": [clip.id], "linked": false}));
    d.seek(0.0);
    assert_eq!(step_keys(&mut d, LEVEL, true, 4), made, "Next stops on each key's frame, then has none left");
    assert_eq!(step_keys(&mut d, LEVEL, false, 4)[..], [made[1], made[0]], "Previous stops on each key's frame back");
}

/// Regression: a key past the clip's end (left there by a trim) held Next or Previous on it: the navigator read the
/// keys from the clip's last frame, so the key it stood on came first again, and the keys beyond it could not be
/// reached. Each press goes on to the next key, in Effect Controls and in Properties.
#[test]
fn the_navigator_steps_on_through_keys_outside_the_clip() {
    let (mut d, clip) = Driver::demo();
    let rate = d.harness.state().session.sequence_rate();
    let it = d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1.clone();
    let (first, last) = (rate.frame_at(it.start), rate.frame_at(it.end()));
    let made: Vec<i64> = [first + 5, last + 5, last + 10].iter().map(|&f| rate.tick_of(f).0).collect();
    for at in &made {
        d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "motion", "param": "scale", "time": at}));
    }
    assert_eq!(d.scale(&clip).0.len(), 3, "premise: three keys, two past the clip's end");
    for row in ["effectControls.motion.scale", "properties.motion.scale"] {
        d.exec("playhead.set", json!({"time": it.start.0}));
        d.frames(2);
        assert_eq!(step_keys(&mut d, row, true, 4), made, "{row}: Next goes on to each key, then has none left");
        assert_eq!(step_keys(&mut d, row, false, 4)[..], [made[1], made[0]], "{row}: Previous goes back to each key");
    }
}

/// In a reversed clip the lane draws the keys at the times the clip shows them, so Next steps right along the lane to
/// each key in turn and Previous steps back left, as in any other clip.
#[test]
fn the_navigator_steps_along_the_lane_in_a_reversed_clip() {
    let (mut d, clip) = Driver::demo();
    d.exec("clip.speedDuration", json!({"clips": [clip.id], "speed": 100, "reverse": true, "ripple": false}));
    let rate = d.harness.state().session.sequence_rate();
    let it = d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1.clone();
    assert!(it.reverse, "premise: the clip plays backwards");
    let first = rate.frame_at(it.start);
    let made: Vec<i64> = [first + 5, first + 10, first + 15].iter().map(|&f| rate.tick_of(f).0).collect();
    for at in &made {
        d.exec("playhead.set", json!({"time": at}));
        d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "motion", "param": "scale"}));
    }
    assert_eq!(d.scale(&clip).0.len(), 3, "premise: three keys");
    d.exec("playhead.set", json!({"time": it.start.0}));
    d.frames(2);
    let row = "effectControls.motion.scale";
    assert_eq!(step_keys(&mut d, row, true, 4), made, "Next goes right to each key, then has none left");
    assert_eq!(step_keys(&mut d, row, false, 4)[..], [made[1], made[0]], "Previous goes back left to each key");
}

/// Regression: a key on the clip's very last tick (the first frame's key of a clip reversed afterwards, or a key added
/// with the playhead past the end) was not seen on the clip's last frame: Add/Remove there added a second key, and in
/// a forward clip Next stayed on it. Next lands on that frame and goes no further, and Add/Remove removes the key.
#[test]
fn the_navigator_keeps_a_key_at_the_clips_end_on_its_last_frame() {
    const SCALE: &str = "effectControls.motion.scale";
    for (speed, reverse) in [(100.0, true), (100.0, false), (200.0, true), (33.3, false), (33.3, true)] {
        let (mut d, clip) = Driver::demo();
        let rate = d.harness.state().session.sequence_rate();
        let item = |d: &Driver| d.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1.clone();
        let key = |d: &mut Driver, time: i64| {
            d.exec("playhead.set", json!({"time": time}));
            d.exec("effects.addKeyframe", json!({"clip": clip.id, "effect": "motion", "param": "scale"}));
        };
        d.exec("clip.speedDuration", json!({"clips": [clip.id], "speed": speed, "ripple": false}));
        let it = item(&d);
        let (first, last) = (rate.frame_at(it.start), rate.frame_at(it.end() - Tick(1)));
        if reverse {
            key(&mut d, it.start.0);
            d.exec("clip.speedDuration", json!({"clips": [clip.id], "speed": speed, "reverse": true, "ripple": false}));
        } else {
            key(&mut d, rate.tick_of(last + 1).0);
        }
        key(&mut d, rate.tick_of(first + 5).0);
        assert_eq!(d.scale(&clip).0.len(), 2, "premise: two keys ({speed} %, reverse {reverse})");
        d.exec("playhead.set", json!({"time": it.start.0}));
        d.frames(2);
        let stops = step_keys(&mut d, SCALE, true, 4);
        assert_eq!(stops, [rate.tick_of(first + 5).0, rate.tick_of(last).0], "{speed} %, reverse {reverse}: Next ends on the last frame");
        d.click(&format!("{SCALE}.addKeyframe"));
        assert_eq!(d.scale(&clip).0.len(), 1, "{speed} %, reverse {reverse}: Add/Remove on the last frame removes the key");
    }
}
