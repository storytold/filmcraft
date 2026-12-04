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

fn assert_fade_trim_razor_and_roundtrip(d: &mut Driver, video_id: u64, audio_id: u64) {
    // Edge-trimming below the top corner fade box (above transition_top) still trims normally.
    let a_rect = d.rect(&format!("timeline.clip.{audio_id}"));
    let dur0 = d.item(audio_id).duration;
    let right_edge_mid = (a_rect[0] + a_rect[2] - 2.0, a_rect[1] + 12.0);
    d.drag(right_edge_mid, (-24.0, 0.0));
    assert!(d.item(audio_id).duration < dur0, "dragging clip edge below top corner still trims normally");
    d.exec("edit.undo", json!({}));

    // Razor splits a clip cleanly: fade_in stays on left half, fade_out stays on right half.
    let v_dur = d.item(video_id).duration;
    let v_start = d.item(video_id).start;
    d.exec("clip.setFade", json!({"clip": video_id, "edge": "in", "frames": 10}));
    d.exec("clip.setFade", json!({"clip": video_id, "edge": "out", "frames": 12, "curve": "smooth"}));
    // .fcproj save + reopen round-trip preserves fades.
    let tmp = std::env::temp_dir().join("filmcraft_clip_fades_rt.fcproj");
    let expected_fades = d.item(video_id).fades;
    d.exec("file.saveAs", json!({"path": tmp.to_string_lossy()}));
    d.exec("file.open", json!({"path": tmp.to_string_lossy()}));
    let _ = std::fs::remove_file(&tmp);
    assert_eq!(d.item(video_id).fades, expected_fades, "ClipFades survive .fcproj save/open round-trip");

    let mid = v_start + filmcraft_time::Tick(v_dur.0 / 2);
    d.exec("timeline.razor", json!({"time": mid.0}));
    let seq = d.harness.state().session.active_sequence().unwrap();
    let v1 = &seq.video_tracks[0].items;
    let left = v1.iter().find(|c| c.start == v_start).unwrap();
    let right = v1.iter().find(|c| c.start == mid).unwrap();
    assert!(left.fades.fade_in > filmcraft_time::Tick::ZERO && left.fades.fade_out == filmcraft_time::Tick::ZERO);
    assert!(right.fades.fade_in == filmcraft_time::Tick::ZERO && right.fades.fade_out > filmcraft_time::Tick::ZERO);
}

/// Quick clip-corner fade handles: dragging a video or audio corner box fades only that tile
/// (even when linked), undoes in 1 step, resets on double-click, leaves edge trims below the top
/// corner intact, splits cleanly on razor, and round-trips through `.fcproj`.
#[test]
fn quick_clip_corner_fade_handles() {
    let mut d = Driver::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0)).with_step_dt(1.0 / 60.0)));
    let seq = d.exec("sequence.inspect", json!({}));
    let v = &seq["video"][0]["items"][0];
    let a = seq["audio"][0]["items"].as_array().unwrap().iter().find(|a| a["link"] == v["link"]).expect("linked audio").clone();
    let pair = Pair { video: v["clip"].as_u64().unwrap(), audio: a["clip"].as_u64().unwrap() };
    d.ok("ui.set", json!({"timeline": {"pps": 80.0, "videoTrackHeight": 56.0, "audioTrackHeight": 56.0}}));
    d.frames(3);

    // 1. Drag video clip's top-left Fade In box inward -> fades ONLY the video tile (audio untouched).
    let v_in = d.rect(&format!("timeline.clip.{}.fadeIn", pair.video));
    d.drag(centre(v_in), (48.0, 0.0));
    let v_fade_in = d.item(pair.video).fades.fade_in;
    assert!(v_fade_in > filmcraft_time::Tick::ZERO, "video fade_in set by dragging corner box");
    assert_eq!(d.item(pair.audio).fades.fade_in, filmcraft_time::Tick::ZERO, "linked audio tile stays untouched");

    // 2. Drag audio clip's top-right Fade Out box inward -> fades ONLY the audio tile (video untouched).
    let a_out = d.rect(&format!("timeline.clip.{}.fadeOut", pair.audio));
    d.drag(centre(a_out), (-48.0, 0.0));
    let a_fade_out = d.item(pair.audio).fades.fade_out;
    assert!(a_fade_out > filmcraft_time::Tick::ZERO, "audio fade_out set by dragging corner box");
    assert_eq!(d.item(pair.video).fades.fade_out, filmcraft_time::Tick::ZERO, "linked video tile stays untouched");

    // 3. Single undo clears audio fade_out; redo brings it back.
    d.exec("edit.undo", json!({}));
    assert_eq!(d.item(pair.audio).fades.fade_out, filmcraft_time::Tick::ZERO, "one undo clears fade drag");
    d.exec("edit.redo", json!({}));
    assert_eq!(d.item(pair.audio).fades.fade_out, a_fade_out, "redo restores fade");

    // 4. Double-clicking the active fade handle resets it cleanly to 0 without opening Source monitor.
    d.frames(2);
    let a_out_moved = d.rect(&format!("timeline.clip.{}.fadeOut", pair.audio));
    assert!(a_out_moved[0] < a_out[0] - 10.0, "fade handle slid inward with the fade: {a_out_moved:?} vs {a_out:?}");
    let c = centre(a_out_moved);
    let pos = egui::pos2(c.0 as f32, c.1 as f32);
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
    assert_eq!(d.item(pair.audio).fades.fade_out, filmcraft_time::Tick::ZERO, "double-click resets fade to 0");

    // 5. Edge trimming below top corner, razor split, and .fcproj round-trip.
    assert_fade_trim_razor_and_roundtrip(&mut d, pair.video, pair.audio);
}
