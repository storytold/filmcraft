//! Headless UI tests of the Audio Track Mixer, Audio Clip Mixer and timeline track keyframes: the
//! real `FilmcraftApp` under `egui_kittest`, driven by automation id and by frame-by-frame pointer
//! input (a fader drag spans several frames, as with a mouse).
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write PNGs
//! there (`mixer-*.png`); without it no GPU is needed.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, start, with_snapshots};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::demo_with_step_dt(None)
    }

    fn demo_with_step_dt(step_dt: Option<f32>) -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let mut b = builder();
        if let Some(dt) = step_dt {
            b = b.with_step_dt(dt);
        }
        let harness = build(with_snapshots(b), app);
        start(Driver { harness, tx })
    }

    /// Press on `id`, move `dy` pixels over several frames (calling `between` before each move and
    /// once more, with `steps`, before the release), release.
    fn drag_frames(&mut self, id: &str, dy: f32, steps: usize, between: impl FnMut(&mut Self, usize)) {
        self.drag_frames_by(id, egui::vec2(0.0, dy), steps, between);
    }

    /// [`drag_frames`](Self::drag_frames) moving by `delta` in both directions.
    fn drag_frames_by(&mut self, id: &str, delta: egui::Vec2, steps: usize, mut between: impl FnMut(&mut Self, usize)) {
        let r = self.element(id).unwrap_or_else(|| panic!("no element {id}"));
        let mut p = egui::pos2(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        let push = |d: &mut Self, e: egui::Event| d.harness.input_mut().events.push(e);
        push(self, egui::Event::PointerMoved(p));
        self.frames(1);
        push(self, egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        self.frames(1);
        for i in 0..steps {
            between(self, i);
            p += delta / steps as f32;
            push(self, egui::Event::PointerMoved(p));
            self.frames(1);
        }
        between(self, steps);
        push(self, egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
        self.frames(2);
    }

    fn undo_len(&mut self) -> usize {
        self.exec("history.list", json!({}))["undo"].as_array().unwrap().len()
    }

    fn strip(&mut self, r: &str) -> Value {
        let m = self.exec("mixer.inspect", json!({}));
        m["strips"].as_array().unwrap().iter().find(|s| s["ref"] == r).cloned().unwrap_or(Value::Null)
    }
}

#[test]
fn track_mixer_controls_by_id_and_by_drag() {
    use filmcraft_project::mixer::LANE_VOLUME;
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    let before = d.strip("A1")["volumeDb"].as_f64().unwrap();
    let track = d.harness.state().session.active_sequence().unwrap().audio_tracks[0].id;
    let undo = d.undo_len();
    let mut heard_live = false;
    d.drag_frames("mixer.A1.fader", 60.0, 6, |d, i| {
        if i > 0 {
            heard_live |= d.harness.state().session.previews.live.get(track, LANE_VOLUME).is_some_and(|value| value.value < before);
        }
    });
    assert!(heard_live, "the held fader must affect the live mix");
    assert!(d.strip("A1")["volumeDb"].as_f64().unwrap() < before);
    assert_eq!(d.undo_len(), undo + 1, "one undo step for the drag");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.strip("A1")["volumeDb"].as_f64().unwrap(), before);
}

#[test]
fn recording_a_touch_pass_from_the_fader() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(3);
    d.exec("mixer.setStrip", json!({"strip": "A1", "mode": "Touch"}));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.exec("mixer.recordStart", json!({}));
    // the playhead advances while the fader is held (as during playback)
    d.drag_frames("mixer.A1.fader", 80.0, 8, |d, i| {
        d.exec("playhead.set", json!({"seconds": 1.0 + 0.1 * i as f64}));
    });
    let held_lanes = d.strip("A1")["lanes"].clone();
    assert!(held_lanes.as_object().is_none_or(|m| m.is_empty()), "nothing written until the pass ends");
    d.exec("playhead.set", json!({"seconds": 3.0}));
    let r = d.exec("mixer.recordStop", json!({}));
    assert_eq!(r["lanes"], 1, "{r}");
    let a1 = d.strip("A1");
    let kfs = a1["lanes"]["volume"].as_array().unwrap().clone();
    assert!(kfs.len() >= 3, "{kfs:?}");
    // the lane in the timeline: header button → Volume
    d.click("timeline.track.A1.keyframes");
    d.click("timeline.track.A1.keyframes.volume");
    let ids = d.ids("timeline.track.A1.lane");
    assert!(ids.iter().any(|i| i == "timeline.track.A1.lane"), "{ids:?}");
    assert!(ids.iter().filter(|i| i.contains(".kf.")).count() >= 1, "diamonds: {ids:?}");
    // the pen tool adds a keyframe on the lane
    d.ok("ui.set", json!({"tool": "Pen"}));
    d.frames(2);
    let lane = d.element("timeline.track.A1.lane").unwrap();
    d.ok("ui.click", json!({"x": lane[0] + lane[2] * 0.9, "y": lane[1] + lane[3] * 0.5}));
    d.frames(3);
    let n = d.strip("A1")["lanes"]["volume"].as_array().unwrap().len();
    assert_eq!(n, kfs.len() + 1, "pen click adds a track keyframe");
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.snapshot("mixer-timeline-track-keyframes", Some("timeline.track.A"));
    d.snapshot("mixer-audio-workspace", None);
}

#[test]
fn clip_mixer_strips_follow_the_playhead() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "AudioClipMixer"}));
    d.frames(3);
    let ids = d.ids("clipMixer.");
    assert!(ids.iter().any(|i| i == "clipMixer.A1.fader"), "{ids:?}");
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.drag_frames("clipMixer.A1.fader", 40.0, 5, |_, _| {});
    let seq = d.exec("sequence.inspect", json!({}));
    let fx = &seq["audio"][0]["items"][0]["effects"];
    let vol = fx.as_array().unwrap().iter().find(|e| e["effect"] == "volume").unwrap();
    let level: f64 = vol["params"]["level"]["value"].as_str().and_then(|v| v.strip_prefix("Float(")?.strip_suffix(')')?.parse().ok()).unwrap();
    assert!(level < -8.0, "clip volume lowered from the demo's -8 dB: {level}");
    d.snapshot("mixer-clip-mixer", Some("clipMixer."));
}

#[test]
fn audio_gain_dialog_normalizes_the_selection() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = seq["audio"][0]["items"][0]["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.ok("ui.menu.invoke", json!({"id": "clip.audioGain"}));
    d.frames(3);
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "mode", "value": "normalizeMax"}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(2);
    let pk = d.exec("clip.audioPeak", json!({"clips": [clip]}));
    assert!(pk["peakDb"].as_f64().unwrap().abs() < 0.05, "normalized to 0 dB: {pk}");
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(Vec::is_empty), "dialog closed");
}

/// #1062: after Stop, the meter must finish its release without pointer events, then let the
/// window sleep. Run only frames requested by egui; forcing frames would hide the original bug.
#[test]
fn paused_meters_repaint_without_input_and_settle_after_release() {
    for workspace in ["Editing", "Audio"] {
        let mut d = Driver::demo_with_step_dt(Some(0.1));
        d.ok("ui.set", json!({"workspace": workspace}));
        d.ok("ui.playback", json!({"action": "play"}));
        d.frames(10);
        // Premise: the playback thread has fed the meters. Under a loaded full test run its first samples can arrive
        // after the tenth frame, so wait for them (up to 40 more frames) instead of assuming ten are enough.
        for _ in 0..40 {
            if d.harness.state().meters.values().flatten().any(|meter| meter.level > -90.0) {
                break;
            }
            d.frames(1);
        }
        assert!(d.harness.state().meters.values().flatten().any(|meter| meter.level > -90.0), "{workspace}: the demo must feed the meters");
        d.ok("ui.playback", json!({"action": "stop"}));
        assert!(!d.harness.state().playback.playing);
        d.snapshot(&format!("meters-{workspace}-paused-start"), None);
        // A slow release after Stop reads as audio still playing: silent within 0.4 s.
        for _ in 0..4 {
            d.harness.step();
        }
        let meters = &d.harness.state().meters;
        assert!(meters.values().flatten().all(|meter| meter.level <= -90.0 && meter.peak <= -90.0), "{workspace}: still falling 0.4 s after Stop");
        // Harness::run follows immediate repaint requests, adding no mouse or keyboard input.
        let steps = d.harness.run();
        // Inspect both values that drive the bars: a silent level alone must not strand its
        // slower peak hold. No new frames or pointer events are injected to read this state.
        let meters = &d.harness.state().meters;
        assert!(!meters.is_empty());
        assert!(
            meters.values().flatten().all(|meter| meter.level <= -90.0 && meter.peak <= -90.0),
            "{workspace}: meters stopped after {steps} requested frames"
        );
        assert_ne!(
            d.harness.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::ZERO,
            "{workspace}: silent meters must not keep repainting"
        );
        d.snapshot(&format!("meters-{workspace}-paused-silent"), None);
    }
}

/// #3765: the Mix row of the Timeline sets the Mix fader. Its level is hot text: a drag changes
/// the master in one undo step and it shows the fader at the playhead (automation included).
#[test]
fn timeline_mix_level_sets_the_master() {
    let mut d = Driver::demo();
    let mix = |d: &mut Driver| d.harness.state().session.active_sequence().unwrap().master_volume_db;
    let label = |d: &mut Driver| {
        d.frames(2);
        let v = d.ok("ui.elements", json!({"prefix": "timeline.mix.volume"}));
        v.as_array().unwrap().iter().find(|e| e["id"] == "timeline.mix.volume").expect("the Mix level is a control")["label"].as_str().unwrap().to_string()
    };
    let before = mix(&mut d);
    assert_eq!(label(&mut d), format!("{before:.1}"));
    // drag to the right: louder, one undo step
    d.ok("ui.drag", json!({"from": {"id": "timeline.mix.volume"}, "to": {"id": "timeline.mix.volume", "fx": 3.0}, "steps": 12}));
    d.frames(3);
    let up = mix(&mut d);
    assert!(up > 0.5, "the drag raised the Mix fader: {up}");
    assert_eq!(label(&mut d), format!("{up:.1}"));
    d.exec("edit.undo", json!({}));
    assert_eq!(mix(&mut d), before, "the drag is one undo step");
    assert_eq!(label(&mut d), format!("{before:.1}"));
    // automation: the row shows the fader at the playhead
    d.exec("mixer.setKeyframe", json!({"strip": "Mix", "time": 0, "value": -12.0}));
    d.exec("playhead.set", json!({"time": 0}));
    let session = &d.harness.state().session;
    let at_playhead = session.active_sequence().unwrap().master_volume_at(session.playhead());
    assert_eq!(label(&mut d), format!("{at_playhead:.1}"));
}

/// During playback (an automation pass) a drag of the Timeline's Mix level is one held gesture:
/// with nothing to record it changes the level once, as one undo step; in Touch it is written as
/// automation when the pass ends and returns from where it was let go.
#[test]
fn timeline_mix_drag_during_playback_is_one_gesture() {
    use filmcraft_project::mixer::{LANE_VOLUME, MASTER_STRIP};
    let mut d = Driver::demo();
    let mix = |d: &mut Driver| d.harness.state().session.active_sequence().unwrap().master_volume_db;
    d.frames(2);
    // Read, no automation: a plain control
    d.exec("mixer.recordStart", json!({}));
    let before = d.undo_len();
    d.drag_frames_by("timeline.mix.volume", egui::vec2(-60.0, 0.0), 6, |_, _| {});
    assert_eq!(d.undo_len(), before + 1, "one undo step for the drag");
    let down = mix(&mut d);
    assert!(down < -0.5, "the drag lowered the Mix fader: {down}");
    d.exec("mixer.recordStop", json!({}));
    d.exec("edit.undo", json!({}));
    assert_eq!(mix(&mut d), 0.0);
    // Touch: held while the playhead moves, written when the pass ends
    d.exec("mixer.setStrip", json!({"strip": "Mix", "mode": "Touch"}));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.exec("mixer.recordStart", json!({}));
    // the last call moves the playhead after the last drag update, before the release
    let (mut held, mut last_move, mut released) = (None, 0, 0);
    d.drag_frames_by("timeline.mix.volume", egui::vec2(-60.0, 0.0), 6, |d, i| {
        last_move = released;
        d.exec("playhead.set", json!({"seconds": 1.0 + 0.1 * i as f64}));
        let s = &d.harness.state().session;
        released = s.playhead().0;
        held = s.previews.live.get(MASTER_STRIP, LANE_VOLUME).map(|o| o.value);
    });
    let held = held.expect("the drag holds the Mix fader");
    assert!(held < -0.5, "{held}");
    assert!(released > last_move, "the playhead moved between the last drag update and the release");
    assert!(d.strip("Mix")["lanes"].as_object().is_none_or(|m| m.is_empty()), "nothing written until the pass ends");
    d.exec("playhead.set", json!({"seconds": 3.0}));
    let r = d.exec("mixer.recordStop", json!({}));
    assert_eq!(r["lanes"], 1, "{r}");
    let kfs = d.strip("Mix")["lanes"]["volume"].as_array().unwrap().clone();
    assert!(kfs.len() >= 3, "{kfs:?}");
    // the return starts where the control was let go: the release time holds the released value
    let at = kfs.iter().find(|k| k[0].as_i64() == Some(released)).unwrap_or_else(|| panic!("no keyframe at the release: {kfs:?}"));
    assert!((at[1].as_f64().unwrap() - held).abs() < 1e-6, "{at:?} vs {held}");
}
