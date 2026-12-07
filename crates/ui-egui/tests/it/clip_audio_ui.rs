//! Audio of video clips (#223): a selected video clip shows the Volume, Channel Volume and Panner
//! of the audio linked to it as well, as in Premiere, and the Volume line on audio clips in the
//! timeline can be dragged and keyframed.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_shot, with_shots};
use filmcraft_project::{ClipId, TrackItem};
use serde_json::json;

driver!(Driver);

/// The demo's first clip: its video on V1 and the audio linked to it on A1.
struct Pair {
    video: u64,
    audio: u64,
}

impl Driver {
    fn demo(panels: &[&str]) -> (Self, Pair) {
        let mut d = Driver::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0))));
        let seq = d.exec("sequence.inspect", json!({}));
        let v = &seq["video"][0]["items"][0];
        let a = seq["audio"][0]["items"].as_array().unwrap().iter().find(|a| a["link"] == v["link"]).expect("linked audio").clone();
        let pair = Pair { video: v["clip"].as_u64().unwrap(), audio: a["clip"].as_u64().unwrap() };
        for panel in panels {
            d.ok("ui.panel.show", json!({"panel": panel}));
        }
        d.frames(3);
        (d, pair)
    }
    fn find(&mut self, id: &str) -> Option<[f64; 4]> {
        self.frames(2);
        self.element_rect(id)
    }
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.find(id).unwrap_or_else(|| panic!("no element {id}"))
    }
    fn click(&mut self, id: &str) {
        self.rect(id);
        self.ok("ui.click", json!({"id": id}));
        self.frames(3);
    }
    fn item(&self, clip: u64) -> TrackItem {
        self.harness.state().session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone()
    }
    /// The clip's Volume level: its value and its keyframes (media time, dB).
    fn level(&self, clip: u64) -> (f64, Vec<(i64, f64)>) {
        let it = self.item(clip);
        let p = it.effect("volume").unwrap().param("level").unwrap().clone();
        (p.value.as_f64().unwrap(), p.keyframes.iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect())
    }
    fn drag(&mut self, from: (f64, f64), by: (f64, f64)) {
        self.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": from.0 + by.0, "y": from.1 + by.1}, "steps": 6}));
        self.frames(3);
    }
    fn shot(&mut self, name: &str) {
        save_shot(self, 10, &format!("{name}.png"));
    }
}

fn centre(r: [f64; 4]) -> (f64, f64) {
    (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

#[test]
fn effect_controls_show_the_audio_of_a_video_clip() {
    let (mut d, pair) = Driver::demo(&["EffectControls"]);
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    let motion = d.rect("effectControls.effect.motion");
    let volume = d.rect("effectControls.effect.volume");
    assert!(volume[1] > motion[1], "Audio comes after Video: {volume:?} {motion:?}");
    d.rect("effectControls.effect.channel_volume");
    d.rect("effectControls.effect.panner");

    // the audio rows edit the audio clip
    for fx in ["motion", "opacity", "time_remap"] {
        d.click(&format!("effectControls.effect.{fx}.twirl"));
    }
    d.click("effectControls.volume.level.stopwatch");
    assert!(d.item(pair.audio).effect("volume").unwrap().param("level").unwrap().is_animated());
    assert!(d.item(pair.video).effect("volume").is_none());

    // only the video selected: no audio
    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    assert!(d.find("effectControls.effect.volume").is_none());
    d.rect("effectControls.effect.motion");
}

/// #696: Parametric EQ on a linked A/V pair shows in Effect Controls (and Custom Setup) while the
/// video clip is selected — Effect Controls used to keep only the picture clip.
#[test]
fn effect_controls_show_audio_fx_on_a_linked_pair() {
    let (mut d, pair) = Driver::demo(&["EffectControls"]);
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    d.exec("effects.apply", json!({"clips": [pair.video], "effect": "parametric_eq"}));
    assert_eq!(d.item(pair.audio).effects.last().map(|e| e.effect.as_str()), Some("parametric_eq"));
    for fx in ["motion", "opacity", "time_remap", "volume", "channel_volume", "panner"] {
        d.click(&format!("effectControls.effect.{fx}"));
    }
    d.rect("effectControls.effect.parametric_eq");
    d.rect("effectControls.effect.parametric_eq.edit");
}

#[test]
fn properties_show_the_audio_of_a_video_clip() {
    let (mut d, pair) = Driver::demo(&["Properties"]);
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    let scale = d.rect("properties.motion.scale.addKeyframe");
    let level = d.rect("properties.volume.level.addKeyframe");
    assert!(level[1] > scale[1]);
    d.click("properties.volume.level.addKeyframe");
    assert_eq!(d.item(pair.audio).effect("volume").unwrap().param("level").unwrap().keyframes.len(), 1);

    d.exec("sequence.linkedSelection", json!({"on": false}));
    d.exec("timeline.select", json!({"clips": [pair.audio]}));
    d.rect("properties.volume.level.addKeyframe");
    assert!(d.find("properties.motion.scale.addKeyframe").is_none());
}

#[test]
fn dragging_the_volume_line_changes_the_level() {
    let (mut d, pair) = Driver::demo(&[]);
    let start = d.item(pair.audio).start;
    let (before, _) = d.level(pair.audio);
    d.shot("volume-line");
    let line = d.rect(&format!("timeline.clip.{}.volume", pair.audio));
    d.drag(centre(line), (0.0, -12.0));
    let (after, keys) = d.level(pair.audio);
    assert!(after > before + 1.0, "{before} dB → {after} dB");
    assert!(keys.is_empty());
    assert_eq!(d.item(pair.audio).start, start, "the clip did not move");
    let moved = d.rect(&format!("timeline.clip.{}.volume", pair.audio));
    assert!(moved[1] < line[1] - 8.0, "the line went up with the pointer: {line:?} → {moved:?}");
    d.shot("volume-line-dragged");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.level(pair.audio).0, before, "the drag was one undo step");
}

/// The line belongs to the clip: a click on it selects the clip and a right-click opens the clip
/// menu, only a drag (or the Pen tool) edits the level.
#[test]
fn clicks_on_the_volume_line_still_reach_the_clip() {
    let (mut d, pair) = Driver::demo(&[]);
    let (x, y) = centre(d.rect(&format!("timeline.clip.{}.volume", pair.audio)));
    assert_eq!(d.ok("ui.timeline.hit", json!({"x": x, "y": y}))["kind"], "volume");
    d.ok("ui.click", json!({"x": x, "y": y}));
    d.frames(3);
    assert!(d.harness.state().session.state.selection.contains(&ClipId(pair.audio)));
    d.ok("ui.click", json!({"x": x, "y": y, "button": "right"}));
    d.frames(3);
    d.rect("timeline.clipMenu.clip.link");
    assert!(d.level(pair.audio).1.is_empty());
}

#[test]
fn volume_keyframes_on_the_timeline() {
    let (mut d, pair) = Driver::demo(&[]);
    let id = format!("timeline.clip.{}.volume", pair.audio);
    let clip = d.rect(&format!("timeline.clip.{}", pair.audio));
    let (_, y) = centre(d.rect(&id));
    // the Pen tool adds keyframes on the line
    d.ok("ui.set", json!({"tool": "Pen"}));
    for f in [0.3, 0.7] {
        d.ok("ui.click", json!({"x": clip[0] + clip[2] * f, "y": y}));
        d.frames(3);
    }
    let (_, keys) = d.level(pair.audio);
    assert_eq!(keys.len(), 2, "{keys:?}");
    d.ok("ui.set", json!({"tool": "Selection"}));

    // the line between them takes both down
    d.drag((clip[0] + clip[2] * 0.5, y), (0.0, 10.0));
    let (_, low) = d.level(pair.audio);
    assert_eq!(low.iter().map(|k| k.0).collect::<Vec<_>>(), keys.iter().map(|k| k.0).collect::<Vec<_>>());
    assert!(low[0].1 < keys[0].1 - 1.0 && (low[0].1 - low[1].1).abs() < 1e-9, "{keys:?} → {low:?}");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.level(pair.audio).1, keys);

    // a keyframe moves in time and level
    let k = d.rect(&format!("{id}.kf.1"));
    d.drag(centre(k), (40.0, -10.0));
    let (_, moved) = d.level(pair.audio);
    assert_eq!(moved[0], keys[0]);
    assert!(moved[1].0 > keys[1].0 && moved[1].1 > keys[1].1, "{keys:?} → {moved:?}");
    d.shot("volume-keyframes");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.level(pair.audio).1, keys, "the keyframe drag was one undo step");

    // right-click ▸ Delete
    d.ok("ui.click", json!({"id": format!("{id}.kf.0"), "button": "right"}));
    d.frames(3);
    d.click(&format!("{id}.kf.0.delete"));
    assert_eq!(d.level(pair.audio).1, keys[1..]);
}

fn double_click_pos(d: &mut Driver, pos: egui::Pos2) {
    d.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
    d.frames(1);
    for _ in 0..2 {
        for pressed in [true, false] {
            d.harness.input_mut().events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            d.frames(1);
        }
    }
    d.frames(2);
}

fn double_click_drag_pos(d: &mut Driver, from: egui::Pos2, to: egui::Pos2) {
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    d.frames(1);
    for pressed in [true, false, true] {
        d.harness.input_mut().events.push(egui::Event::PointerButton {
            pos: from,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        d.frames(1);
    }
    for i in 1..=6 {
        let f = i as f32 / 6.0;
        let p = egui::pos2(from.x + (to.x - from.x) * f, from.y + (to.y - from.y) * f);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(p));
        d.frames(1);
    }
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(2);
}

fn cmd_drag_pos(d: &mut Driver, from: egui::Pos2, to: egui::Pos2) {
    let mods = egui::Modifiers::COMMAND;
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(mods));
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: mods });
    d.frames(1);
    for i in 1..=5 {
        let f = i as f32 / 5.0;
        let p = egui::pos2(from.x + (to.x - from.x) * f, from.y + (to.y - from.y) * f);
        d.harness.input_mut().events.push(egui::Event::PointerMoved(p));
        d.frames(1);
    }
    d.harness.input_mut().events.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: mods });
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    d.frames(2);
}

/// On-timeline keyframing: double-click adds a keyframe directly on the curve, Cmd-click+drag adds
/// and pulls only the new keyframe, track-header `‹ ◆ ›` & lane bar work on both Audio and Video,
/// Left/Right arrows step across keyframes, and Delete removes only the selected keyframe.
#[test]
fn timeline_keyframes_double_click_arrow_nav_and_delete() {
    let mut d = Driver::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0)).with_step_dt(1.0 / 60.0)));
    let seq = d.exec("sequence.inspect", json!({}));
    let v = &seq["video"][0]["items"][0];
    let a = seq["audio"][0]["items"].as_array().unwrap().iter().find(|a| a["link"] == v["link"]).expect("linked audio").clone();
    let pair = Pair { video: v["clip"].as_u64().unwrap(), audio: a["clip"].as_u64().unwrap() };
    d.ok("ui.set", json!({"timeline": {"pps": 80.0, "videoTrackHeight": 56.0, "audioTrackHeight": 56.0}, "focused": "Timeline"}));
    d.frames(3);

    // 1. Double-click the audio Volume line -> adds 1 keyframe and activates timeline keyframe focus.
    let clip_r = d.rect(&format!("timeline.clip.{}", pair.audio));
    let vol_line = d.rect(&format!("timeline.clip.{}.volume", pair.audio));
    let line_y = centre(vol_line).1;
    double_click_pos(&mut d, egui::pos2((clip_r[0] + clip_r[2] * 0.25) as f32, line_y as f32));
    assert_eq!(d.level(pair.audio).1.len(), 1, "double-click on Volume line added 1st keyframe");
    assert!(d.harness.state().ui.timeline_keyframe_focus, "adding a keyframe activates timeline keyframe focus");

    // 2. Select audio clip; track-header faded diamond illuminates on click (revealing ‹ ◆ › and
    // Volume bar), and clicking the illuminated ◆ adds a 2nd keyframe at playhead (at 50% of clip).
    d.exec("timeline.select", json!({"clips": [pair.audio], "linked": false}));
    d.frames(2);
    assert!(d.find("timeline.track.A1.kfPrev").is_none(), "A1 header shows only faded diamond until clicked");
    assert!(d.find("timeline.track.A1.clipLane").is_none(), "A1 lane bar hidden until illuminated");
    let a_start = d.item(pair.audio).start;
    let a_dur = d.item(pair.audio).duration;
    let rate = d.harness.state().session.sequence_rate();
    let mid_tick = rate.snap_nearest(a_start + filmcraft_time::Tick(a_dur.0 / 2));
    d.exec("playhead.set", json!({"time": mid_tick.0}));
    d.frames(2);
    d.click("timeline.track.A1.kfToggle");
    assert!(d.find("timeline.track.A1.kfPrev").is_some(), "illuminating A1 reveals ‹ › arrows");
    assert!(d.find("timeline.track.A1.clipLane").is_some(), "illuminating A1 reveals Volume bar underneath");
    d.click("timeline.track.A1.kfAdd");
    let keys_two = d.level(pair.audio).1;
    assert_eq!(keys_two.len(), 2, "illuminated header ◆ added 2nd keyframe at playhead");

    // 3. Cmd-click + drag on the Volume line adds a 3rd keyframe and pulls ONLY that new keyframe down.
    let from = egui::pos2((clip_r[0] + clip_r[2] * 0.78) as f32, line_y as f32);
    cmd_drag_pos(&mut d, from, egui::pos2(from.x, from.y + 18.0));
    let keys_three = d.level(pair.audio).1;
    assert_eq!(keys_three.len(), 3, "Cmd-drag added a 3rd keyframe instead of shifting the flat line");
    assert!((keys_three[0].1 - keys_two[0].1).abs() < 0.05, "earlier keyframe untouched by Cmd-drag");
    assert!(keys_three[2].1 < keys_three[0].1 - 1.0, "newly added keyframe was pulled down: {keys_three:?}");

    // 4. Left/Right arrow keys step playhead & selection through keyframes on the Timeline.
    let ph_last = d.harness.state().session.playhead();
    d.ok("ui.key", json!({"key": "Left"}));
    d.frames(2);
    let ph_mid = d.harness.state().session.playhead();
    assert!(ph_mid <= ph_last && ph_mid == mid_tick, "Left arrow stepped to middle keyframe: {ph_mid:?} vs {mid_tick:?}");
    d.ok("ui.key", json!({"key": "Left"}));
    d.frames(2);
    let ph_first = d.harness.state().session.playhead();
    assert!(ph_first < ph_mid, "Left arrow stepped backward through keyframes: {ph_mid:?} -> {ph_first:?}");
    d.ok("ui.key", json!({"key": "Right"}));
    d.frames(2);
    assert_eq!(d.harness.state().session.playhead(), ph_mid, "Right arrow stepped forward back to middle keyframe");

    // 5. Delete removes the selected timeline keyframe WITHOUT deleting the audio clip.
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(2);
    assert_eq!(d.level(pair.audio).1.len(), 2, "Timeline Delete removed only the selected keyframe");
    assert!(d.harness.state().session.active_sequence().unwrap().find_item(ClipId(pair.audio)).is_some(), "clip stays intact");

    // 6. Video track header illuminates ‹ ◆ › + Opacity bar; double-click+drag adds & lowers an
    // Opacity keyframe; Delete removes only the keyframe; deselecting collapses the header.
    assert!(d.find("timeline.track.V1.clipLane").is_none(), "V1 lane bar hidden until illuminated");
    d.exec("timeline.select", json!({"clips": [pair.video]}));
    d.frames(2);
    d.click("timeline.track.V1.kfToggle");
    assert!(d.find("timeline.track.V1.kfPrev").is_some(), "illuminated V1 shows ‹ › arrows");
    assert!(d.find("timeline.track.V1.clipLane").is_some(), "illuminated V1 shows Opacity bar");
    assert!(d.find(&format!("timeline.clip.{}.opacity", pair.video)).is_some(), "illuminating V1 enabled Opacity curve");
    let v_op_line = d.rect(&format!("timeline.clip.{}.opacity", pair.video));
    let v_clip_r = d.rect(&format!("timeline.clip.{}", pair.video));
    let v_from = egui::pos2((v_clip_r[0] + v_clip_r[2] * 0.45) as f32, centre(v_op_line).1 as f32);
    double_click_drag_pos(&mut d, v_from, egui::pos2(v_from.x, v_from.y + 18.0));
    let v_kfs = d.item(pair.video).effect("opacity").unwrap().param("opacity").unwrap().keyframes.clone();
    assert_eq!(v_kfs.len(), 1, "double-click+drag on video Opacity line added 1 keyframe");
    assert!(v_kfs[0].value.as_f64().unwrap() < 85.0, "double-click+drag pulled Opacity below 100%: {v_kfs:?}");
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(2);
    let v_keys_after = d.item(pair.video).effect("opacity").unwrap().param("opacity").unwrap().keyframes.len();
    assert_eq!(v_keys_after, 0, "Timeline Delete removed the video Opacity keyframe without deleting clip");
    d.exec("timeline.select", json!({"clips": []}));
    d.frames(2);
    assert!(d.find("timeline.track.V1.clipLane").is_none(), "deselecting collapses V1 back to faded diamond");
}

/// Audio Panner keyframing, single audio header diamond (no duplicate when clip is selected), and
/// unified "Keyframes" clip right-click menu for both Audio and Video clips.
#[test]
fn audio_panner_keyframes_and_clip_keyframes_context_menu() {
    let mut d = Driver::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0)).with_step_dt(1.0 / 60.0)));
    let seq = d.exec("sequence.inspect", json!({}));
    let v = &seq["video"][0]["items"][0];
    let a = seq["audio"][0]["items"].as_array().unwrap().iter().find(|a| a["link"] == v["link"]).expect("linked audio").clone();
    let pair = Pair { video: v["clip"].as_u64().unwrap(), audio: a["clip"].as_u64().unwrap() };
    d.ok("ui.set", json!({"timeline": {"pps": 80.0, "videoTrackHeight": 56.0, "audioTrackHeight": 56.0}, "focused": "Timeline"}));
    d.frames(3);

    // 1. Selecting an audio clip shows only the single clip-keyframe diamond (no duplicate track diamond).
    d.exec("timeline.select", json!({"clips": [pair.audio], "linked": false}));
    d.frames(2);
    assert!(d.find("timeline.track.A1.keyframes").is_none(), "no duplicate track diamond when audio clip is selected");
    assert!(d.find("timeline.track.A1.kfToggle").is_some(), "single faded white diamond shown for selected audio clip");

    // 2. Right-clicking an unlinked audio clip opens "Keyframes" with Volume & Panner, illuminates A1, and shows Panner curve.
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", pair.audio), "button": "right"}));
    d.frames(3);
    let menu = d.rect("timeline.clipMenu.clip.showKeyframes");
    d.ok("ui.move", json!({"x": menu[0] + menu[2] / 2.0, "y": menu[1] + menu[3] / 2.0}));
    d.frames(4);
    d.click("timeline.clipMenu.clipKeyframes.panner");
    d.frames(3);
    assert!(d.find("timeline.track.A1.clipLane").is_some(), "choosing Keyframes -> Panner illuminated A1 header");
    let pan_line = d.rect(&format!("timeline.clip.{}.panner", pair.audio));
    let clip_r = d.rect(&format!("timeline.clip.{}", pair.audio));

    // 3. Double-click+drag on the Panner curve adds a panner balance keyframe and pulls it right (+R).
    let p_from = egui::pos2((clip_r[0] + clip_r[2] * 0.4) as f32, centre(pan_line).1 as f32);
    double_click_drag_pos(&mut d, p_from, egui::pos2(p_from.x, p_from.y + 12.0));
    let pan_kfs = d.item(pair.audio).effect("panner").unwrap().param("balance").unwrap().keyframes.clone();
    assert_eq!(pan_kfs.len(), 1, "double-click+drag on Panner line added 1 keyframe");
    assert!(pan_kfs[0].value.as_f64().unwrap() > 10.0, "pulling Panner curve down panned Right (+): {pan_kfs:?}");

    // 4. Delete removes only the selected Panner keyframe without deleting the clip.
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(2);
    assert_eq!(d.item(pair.audio).effect("panner").unwrap().param("balance").unwrap().keyframes.len(), 0);
    assert!(d.harness.state().session.active_sequence().unwrap().find_item(ClipId(pair.audio)).is_some());

    // 5. Clicking the A1 single lane bar cycles Panner ▾ back to Volume ▾.
    d.click("timeline.track.A1.clipLane");
    assert!(d.find(&format!("timeline.clip.{}.volume", pair.audio)).is_some(), "single bar cycled back to Volume");
}
