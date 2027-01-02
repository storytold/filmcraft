//! Time Remapping in Effect Controls, driven headless the way a person drags the Speed value: a
//! drag edits one keyframe (each step retimes the clip, which moved the frame under the playhead and
//! wrote a keyframe per step), the value only follows the pointer, and the playhead stays on the
//! keyframe, so the next drag or the ◆ acts on that keyframe again.

use crate::support::{Drive, Launch, SystemPointer, builder, demo_session, driver, reveal_in_effect_controls};
use filmcraft_project::{ClipId, Param};
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo project with its first video clip selected and Effect Controls showing.
    fn demo() -> (Self, Clip) {
        let mut d = Driver::open(demo_session(), builder());
        let seq = d.exec("sequence.inspect", json!({}));
        let clip = Clip { id: seq["video"][0]["items"][0]["clip"].as_u64().unwrap() };
        d.exec("timeline.select", json!({"clips": [clip.id]}));
        d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
        d.frames(3);
        (d, clip)
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.frames(2);
        self.element_rect(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    fn reveal(&mut self, id: &str) {
        reveal_in_effect_controls(self, id, Self::rect);
    }
    fn click(&mut self, id: &str) {
        self.rect(id);
        self.ok("ui.click", json!({"id": id}));
        self.frames(3);
    }
    fn seek(&mut self, seconds: f64) {
        self.exec("playhead.set", json!({"seconds": seconds}));
        self.frames(2);
    }
    fn parameter(&self, clip: &Clip, effect: &str, param: &str) -> Param {
        self.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip.id)).unwrap().1.effect(effect).unwrap().param(param).unwrap().clone()
    }
    fn undo_len(&mut self) -> usize {
        self.exec("history.list", json!({}))["undo"].as_array().unwrap().len()
    }
}

struct Clip {
    id: u64,
}

const VALUE: &str = "effectControls.time_remap.speed";

fn speed(d: &Driver, clip: &Clip) -> Param {
    d.parameter(clip, "time_remap", "speed")
}

/// Whether the playhead is on one of the Speed keyframes (on a remapped clip: within half a frame).
fn on_keyframe(d: &Driver, clip: &Clip) -> bool {
    let s = &d.harness.state().session;
    let q = s.active_sequence().unwrap();
    let it = q.find_item(ClipId(clip.id)).unwrap().1;
    let p = it.effect("time_remap").unwrap().param("speed").unwrap();
    it.keyframe_near(p, it.source_time_at(s.playhead()), q.settings.frame_rate.frame_duration()).is_some()
}

/// Press on the Speed value and drag it `px` to the left in `steps` moves, checking after every move
/// that the speed being dragged, the last keyframe's, only went down from `from_value`; returns the
/// values seen.
fn drag_speed_left(d: &mut Driver, clip: &Clip, from_value: f64, px: f32, steps: usize) -> Vec<f64> {
    let r = d.rect(VALUE);
    let from = egui::pos2((r[0] + r[2] / 2.0) as f32, (r[1] + r[3] / 2.0) as f32);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    // the scrub holds the pointer, each system in its own way: the hand moves one that obeys
    let mut system = SystemPointer::at(from);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    system.frame(d);
    d.harness.input_mut().events.push(button(from, true));
    system.frame(d);
    let mut seen: Vec<f64> = Vec::new();
    for i in 1..=steps {
        system.hand(d, egui::vec2(-px / steps as f32, 0.0));
        system.frame(d);
        system.frame(d);
        let p = speed(d, clip);
        let now = p.keyframes.last().and_then(|k| k.value.as_f64()).unwrap();
        let last = seen.last().copied().unwrap_or(from_value);
        assert!(now <= last + 1e-9, "step {i}: the speed went back up from {last} to {now}");
        seen.push(now);
    }
    d.harness.input_mut().events.push(button(system.pos, false));
    for _ in 0..4 {
        system.frame(d);
    }
    seen
}

#[test]
fn dragging_the_speed_edits_one_keyframe_and_keeps_the_playhead_on_it() {
    let (mut d, clip) = Driver::demo();
    // a keyframe at 0.5 s (100 %), then the playhead at 2 s, where the drag writes its own
    d.seek(0.5);
    d.reveal("effectControls.time_remap.speed.stopwatch");
    d.click("effectControls.time_remap.speed.stopwatch");
    assert_eq!(speed(&d, &clip).keyframes.len(), 1);
    d.seek(2.0);
    let undo = d.undo_len();
    let seen = drag_speed_left(&mut d, &clip, 100.0, 120.0, 12);
    let p = speed(&d, &clip);
    assert_eq!(p.keyframes.len(), 2, "one keyframe for the whole drag: {:?}", p.keyframes);
    assert!(*seen.last().unwrap() < 60.0, "the drag slowed it down: {seen:?}");
    assert_eq!(d.undo_len(), undo + 1, "one undo step");
    assert!(on_keyframe(&d, &clip), "the playhead stayed on the keyframe it changed");
    // a second drag carries on from that keyframe's value instead of starting a new keyframe
    let before = p.keyframes[1].value.as_f64().unwrap();
    let seen = drag_speed_left(&mut d, &clip, before, 40.0, 4);
    let p = speed(&d, &clip);
    assert_eq!(p.keyframes.len(), 2, "{:?}", p.keyframes);
    assert!(seen.len() == 4 && p.keyframes[1].value.as_f64().unwrap() < before);
    assert!(on_keyframe(&d, &clip));
    // and the ◆ there removes it rather than adding one beside it
    d.click("effectControls.time_remap.speed.addKeyframe");
    assert_eq!(speed(&d, &clip).keyframes.len(), 1);
}

#[test]
fn the_keyframe_arrows_land_on_a_remapped_clips_keyframes() {
    let (mut d, clip) = Driver::demo();
    // keyframes at 0.5 s and 2 s of the clip; the second one's speed puts it more than half a
    // frame past a frame (the playhead used to snap down to the frame before it, off the keyframe)
    d.seek(0.5);
    d.reveal("effectControls.time_remap.speed.stopwatch");
    d.click("effectControls.time_remap.speed.stopwatch");
    d.seek(2.0);
    d.click("effectControls.time_remap.speed.addKeyframe");
    let second = speed(&d, &clip).keyframes[1].time;
    let past_half = |d: &Driver| {
        let s = &d.harness.state().session;
        let q = s.active_sequence().unwrap();
        let frame = q.settings.frame_rate.frame_duration().0;
        let t = q.find_item(ClipId(clip.id)).unwrap().1.timeline_time_of(second).0;
        let f = t.rem_euclid(frame) as f64 / frame as f64;
        f > 0.6 && f < 0.95
    };
    let mut found = false;
    for v in 20..95 {
        d.exec("effects.setKeyframe", json!({"clip": clip.id, "effect": "time_remap", "param": "speed", "mediaTime": second.0, "value": v}));
        if past_half(&d) {
            found = true;
            break;
        }
    }
    assert!(found, "a speed that puts the keyframe past half a frame");
    d.seek(0.0);
    for _ in 0..2 {
        d.click("effectControls.time_remap.speed.nextKeyframe");
        assert!(on_keyframe(&d, &clip), "▶ lands on the keyframe");
    }
    d.click("effectControls.time_remap.speed.prevKeyframe");
    assert!(on_keyframe(&d, &clip), "◀ lands on the keyframe");
    d.click("effectControls.time_remap.speed.nextKeyframe");
    assert!(on_keyframe(&d, &clip));
}

/// A clip saved before Remap Audio existed shows its check box, off, without being rewritten; turned on, the sound's
/// copy of the curve is the picture's to edit and shows no rows of its own.
#[test]
fn an_older_clip_shows_remap_audio_and_the_sounds_copy_stays_hidden() {
    const REMAP_AUDIO: &str = "effectControls.time_remap.audio";
    let (mut d, clip) = Driver::demo();
    let app = d.app();
    let seq = app.session.state.active_sequence.unwrap();
    let project = std::sync::Arc::make_mut(&mut app.session.project);
    let item = project.sequence_mut(seq).unwrap().find_item_mut(ClipId(clip.id)).unwrap().1;
    item.effect_mut("time_remap").unwrap().params.remove("audio");
    d.frames(2);
    d.reveal(REMAP_AUDIO);
    let stored = |d: &Driver| {
        let seq = d.harness.state().session.active_sequence().unwrap();
        seq.find_item(ClipId(clip.id)).unwrap().1.effect("time_remap").unwrap().param("audio").and_then(|p| p.value.as_bool())
    };
    assert_eq!(stored(&d), None, "showing it stores nothing");
    d.click(REMAP_AUDIO);
    assert_eq!(stored(&d), Some(true));
    d.seek(0.5);
    d.reveal("effectControls.time_remap.speed.stopwatch");
    d.click("effectControls.time_remap.speed.stopwatch");
    let seq = d.harness.state().session.active_sequence().unwrap();
    let sounds = seq.audio_tracks.iter().flat_map(|t| &t.items).filter(|i| i.is_remapped()).count();
    assert_eq!(sounds, 1, "the linked sound follows");
    d.ok("ui.key", json!({"key": "A", "command": true}));
    d.frames(2);
    assert!(!d.app().ui.keyframe_selection.is_empty(), "Select All selects the picture's keyframes");
    assert!(d.app().ui.keyframe_selection.iter().all(|k| k.clip == clip.id), "Select All leaves the sound's copy alone");
}

/// A sound unlinked from its remapped picture keeps the speed curve as its own, so Effect Controls shows it; it has no
/// Remap Audio, which is a picture's choice about its sound.
#[test]
fn an_unlinked_sound_shows_its_speed_curve() {
    const GROUP: &str = "effectControls.effect.time_remap";
    let (mut d, clip) = Driver::demo();
    d.exec("effects.setParam", json!({"clip": clip.id, "effect": "time_remap", "param": "audio", "value": true}));
    d.seek(0.5);
    d.exec("effects.setParam", json!({"clip": clip.id, "effect": "time_remap", "param": "speed", "value": 80.0, "keyframe": true}));
    let sound = {
        let q = d.harness.state().session.active_sequence().unwrap();
        q.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.is_remapped()).expect("the sound follows").id.0
    };
    // only the sound selected, still linked: its copy is the picture's to edit
    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [sound]}));
    d.frames(3);
    assert!(d.element_rect(GROUP).is_none(), "a linked sound's copy is hidden");
    d.exec("clip.link", json!({"clips": [clip.id, sound]}));
    d.exec("timeline.select", json!({"clips": [sound]}));
    d.frames(3);
    d.reveal(VALUE);
    assert!(d.element_rect(GROUP).is_some(), "an unlinked sound's curve is shown");
    assert!(d.element_rect("effectControls.time_remap.audio").is_none(), "no Remap Audio on a sound");
}

/// A sound given a curve of its own while unlinked keeps it when linked again, and Effect Controls shows it, also while
/// the picture has Remap Audio on.
#[test]
fn a_relinked_sound_shows_a_curve_of_its_own() {
    const GROUP: &str = "effectControls.effect.time_remap";
    let (mut d, clip) = Driver::demo();
    d.exec("effects.setParam", json!({"clip": clip.id, "effect": "time_remap", "param": "audio", "value": true}));
    d.seek(0.5);
    d.exec("effects.setParam", json!({"clip": clip.id, "effect": "time_remap", "param": "speed", "value": 80.0, "keyframe": true}));
    let sound = {
        let q = d.harness.state().session.active_sequence().unwrap();
        q.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.is_remapped()).expect("the sound follows").id.0
    };
    d.exec("sequence.linkedSelection", json!({"on": false}));
    // unlinked, changed, linked again
    d.exec("clip.link", json!({"clips": [clip.id, sound]}));
    d.exec("effects.setParam", json!({"clip": sound, "effect": "time_remap", "param": "speed", "value": 90.0}));
    d.exec("clip.link", json!({"clips": [clip.id, sound]}));
    let link = |id: u64| d.harness.state().session.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.link;
    assert!(link(sound).is_some() && link(sound) == link(clip.id), "linked again");
    d.exec("timeline.select", json!({"clips": [sound]}));
    d.frames(3);
    d.reveal(VALUE);
    assert!(d.element_rect(GROUP).is_some(), "the sound's own curve is shown");
    d.ok("ui.key", json!({"key": "A", "command": true}));
    d.frames(2);
    assert!(d.app().ui.keyframe_selection.iter().any(|k| k.clip == sound), "and Select All selects its keyframes");
}

/// The arrows go through keyframes that share the playhead's frame one by one, the panel shows the value of the one
/// they are on, and an edit changes that one.
#[test]
fn the_keyframe_arrows_go_through_keyframes_on_one_frame() {
    const OPACITY: &str = "effectControls.opacity.opacity";
    let (mut d, clip) = Driver::demo();
    let id = ClipId(clip.id);
    let app = d.app();
    let seq = app.session.state.active_sequence.unwrap();
    let frame = app.session.sequence_rate().frame_duration().0;
    let item = std::sync::Arc::make_mut(&mut app.session.project).sequence_mut(seq).unwrap().find_item_mut(id).unwrap().1;
    // at 400 % four frames of the media play in one of the timeline
    let first = item.source_in;
    let mut put = |effect: &str, param: &str, value: f64, at: i64| {
        let p = item.effect_mut(effect).unwrap().param_mut(param).unwrap();
        p.put_keyframe(first + filmcraft_time::Tick(at), filmcraft_project::ParamValue::Float(value));
    };
    put("time_remap", "speed", 400.0, 0);
    let keys = [(10.0, 0), (20.0, 40 * frame), (30.0, 40 * frame + frame / 2), (40.0, 41 * frame), (50.0, 80 * frame)];
    for (value, at) in keys {
        put("opacity", "opacity", value, at);
    }
    let start = item.start.0;
    d.exec("playhead.set", json!({"time": start}));
    d.reveal(&format!("{OPACITY}.nextKeyframe"));
    let shown = |d: &Driver| {
        let s = &d.harness.state().session;
        let it = s.active_sequence().unwrap().find_item(id).unwrap().1;
        let p = it.effect("opacity").unwrap().param("opacity").unwrap();
        let key = s.keyframe_at_playhead(it, p, it.source_time_at(s.playhead())).expect("on a keyframe");
        p.value_at(key).as_f64().unwrap()
    };
    for value in [20.0, 30.0, 40.0, 50.0] {
        d.click(&format!("{OPACITY}.nextKeyframe"));
        assert_eq!(shown(&d), value, "Next");
    }
    for value in [40.0, 30.0] {
        d.click(&format!("{OPACITY}.prevKeyframe"));
        assert_eq!(shown(&d), value, "Previous");
    }
    // the ◆ there removes that keyframe
    d.click(&format!("{OPACITY}.addKeyframe"));
    let left: Vec<f64> = d.parameter(&clip, "opacity", "opacity").keyframes.iter().map(|k| k.value.as_f64().unwrap()).collect();
    assert_eq!(left, [10.0, 20.0, 40.0, 50.0]);
}
