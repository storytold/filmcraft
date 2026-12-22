//! Audio Track Mixer commands and automation recording.

use super::mixer::strip_ref;
use super::*;
use filmcraft_project::mixer::{LANE_VOLUME, MASTER_STRIP};
use filmcraft_project::{AutomationMode, ParamValue};
use filmcraft_time::TICKS_PER_SECOND;
use serde_json::json;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn sec(x: f64) -> i64 {
    (x * TICKS_PER_SECOND as f64) as i64
}

fn a1(s: &Session) -> &filmcraft_project::Track {
    &s.active_sequence().unwrap().audio_tracks[0]
}

fn vol_at(s: &Session, x: f64) -> f64 {
    a1(s).lane_value(LANE_VOLUME, Tick(sec(x)))
}

fn set_mode(s: &mut Session, strip: &str, mode: &str) {
    s.execute("mixer.setStrip", json!({"strip": strip, "mode": mode})).unwrap();
}

#[test]
fn every_mixer_command_is_registered_with_a_label() {
    for id in [
        "mixer.inspect",
        "mixer.setStrip",
        "mixer.setValue",
        "mixer.touch",
        "mixer.release",
        "mixer.recordStart",
        "mixer.recordStop",
        "mixer.addSubmix",
        "mixer.deleteSubmix",
        "mixer.addInsert",
        "mixer.removeInsert",
        "mixer.setInsert",
        "mixer.addSend",
        "mixer.setSend",
        "mixer.removeSend",
        "mixer.setKeyframe",
        "mixer.deleteKeyframe",
        "mixer.moveKeyframe",
        "mixer.clearLane",
        "mixer.writeAutomation",
        "mixer.setDucking",
        "mixer.removeDucking",
    ] {
        let c = commands::find(id).unwrap_or_else(|| panic!("{id} missing"));
        assert!(!c.label.is_empty() && !c.params.is_empty());
    }
    let s = Session::default();
    assert!(s.clone_disabled("mixer.setStrip"), "needs a sequence");
}

impl Session {
    fn clone_disabled(&self, id: &str) -> bool {
        !self.is_enabled(id)
    }
}

/// An insert carrying a hidden per-instance flag (`reference_sign`, as new instances of some
/// effects do), which is not a declared parameter of the effect.
fn insert_with_hidden_flag() -> Session {
    let mut s = demo();
    s.execute("mixer.addInsert", json!({"strip": "A1", "effect": "dynamics_rack"})).unwrap();
    let id = a1(&s).id;
    s.edit_sequence("Test", move |q, _, _| {
        q.with_strip_mut(id, |t| {
            t.effects[0].params.insert("reference_sign".to_string(), filmcraft_project::Param::new(ParamValue::Bool(true)));
        });
        Ok(())
    })
    .unwrap();
    s
}

#[test]
fn set_insert_refuses_a_hidden_flag() {
    // a hidden per-instance flag is not a parameter: an insert edit must not be able to flip it, as
    // `effects.setParam` already refuses it
    let mut s = insert_with_hidden_flag();
    let err = s.execute("mixer.setInsert", json!({"strip": "A1", "slot": 0, "params": {"reference_sign": false}}));
    assert!(err.is_err(), "the hidden flag was accepted as a parameter");
    s.execute("mixer.setInsert", json!({"strip": "A1", "slot": 0, "params": {"comp_on": true}})).unwrap();
}

#[test]
fn automation_lanes_refuse_a_hidden_flag() {
    // a hidden flag has no automation lane (a Float written into it would replace its Bool), and
    // `mixer.inspect` doesn't list it as a parameter
    let mut s = insert_with_hidden_flag();
    for cmd in ["mixer.setValue", "mixer.setKeyframe"] {
        let r = s.execute(cmd, json!({"strip": "A1", "lane": "fx.0.reference_sign", "time": 0, "value": 0.0}));
        assert!(r.is_err(), "{cmd} wrote the hidden flag");
    }
    s.execute("mixer.setValue", json!({"strip": "A1", "lane": "fx.0.comp_threshold", "value": -30.0})).unwrap();
    let v = s.execute("mixer.inspect", json!({})).unwrap();
    let params = &v["strips"][0]["inserts"][0]["params"];
    assert!(params.get("comp_threshold").is_some() && params.get("reference_sign").is_none(), "{params}");
}

#[test]
fn strip_settings_undo_redo_and_inspect() {
    let mut s = demo();
    s.execute("mixer.setStrip", json!({"strip": "A1", "volumeDb": -6.0, "pan": -30.0, "mode": "Touch", "recordArm": true, "solo": true})).unwrap();
    let t = a1(&s);
    assert_eq!((t.volume_db, t.pan, t.mixer.mode, t.mixer.record_arm, t.solo), (-6.0, -30.0, AutomationMode::Touch, true, true));
    s.execute("mixer.setStrip", json!({"strip": "Mix", "volumeDb": -3.0})).unwrap();
    assert_eq!(s.active_sequence().unwrap().master_volume_db, -3.0);
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(a1(&s).volume_db, 0.0);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(a1(&s).volume_db, -6.0);
    let v = s.execute("mixer.inspect", json!({})).unwrap();
    let strips = v["strips"].as_array().unwrap();
    assert_eq!(strips.last().unwrap()["ref"], "Mix");
    assert_eq!(strips[0]["ref"], "A1");
    assert_eq!(strips[0]["mode"], "Touch");
    // errors
    assert!(s.execute("mixer.setStrip", json!({"strip": "A99"})).is_err());
    assert!(s.execute("mixer.setValue", json!({"strip": "Mix", "lane": "pan", "value": 3})).is_err(), "Mix has no pan");
}

#[test]
fn submixes_sends_and_inserts() {
    let mut s = demo();
    let r = s.execute("mixer.addSubmix", json!({"name": "Reverb"})).unwrap();
    assert_eq!(r["ref"], "S1");
    s.execute("mixer.addSubmix", json!({})).unwrap();
    s.execute("mixer.addSend", json!({"strip": "A1", "target": "S1", "levelDb": -6.0, "preFader": true})).unwrap();
    s.execute("mixer.addInsert", json!({"strip": "S1", "effect": "studio_reverb"})).unwrap();
    s.execute("mixer.addInsert", json!({"strip": "A1", "effect": "dynamics", "postFader": true})).unwrap();
    s.execute("mixer.setInsert", json!({"strip": "A1", "slot": 0, "params": {"threshold": -30.0}})).unwrap();
    s.execute("mixer.setStrip", json!({"strip": "S1", "output": "S2"})).unwrap();
    assert!(s.execute("mixer.setStrip", json!({"strip": "S2", "output": "S1"})).is_err(), "no feedback");
    assert!(s.execute("mixer.addSend", json!({"strip": "S2", "target": "S1"})).is_err(), "no feedback");
    assert!(s.execute("mixer.addInsert", json!({"strip": "A1", "effect": "gaussian_blur"})).is_err());
    let q = s.active_sequence().unwrap();
    assert_eq!(q.audio_tracks[0].mixer.sends[0].level_db, -6.0);
    assert!(q.audio_tracks[0].effects[0].post_fader);
    assert_eq!(q.audio_tracks[0].effects[0].param("threshold").unwrap().value, ParamValue::Float(-30.0));
    // the mix renders through the graph (the demo has audio on A1)
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let b = filmcraft_render::audio::mix_sequence(&s.project, q, 0, 4_800, &provider);
    assert_eq!(b.frames(), 4_800);
    // deleting a submix re-routes and drops sends
    let s1 = q.submix_tracks[0].id.0;
    s.execute("mixer.deleteSubmix", json!({"strip": s1})).unwrap();
    let q = s.active_sequence().unwrap();
    assert!(q.audio_tracks[0].mixer.sends.is_empty());
    assert_eq!(q.submix_tracks.len(), 1);
    s.execute("mixer.removeInsert", json!({"strip": "A1", "slot": 0})).unwrap();
    assert!(a1(&s).effects.is_empty());
}

/// #6503: the hidden `reference_stereo` flag on a new Convolution Reverb insert is not a parameter:
/// `mixer.inspect` doesn't list it, `mixer.setInsert` refuses it and `mixer.setValue` leaves it alone.
#[test]
fn convolution_reverb_insert_flag_is_not_a_parameter() {
    let mut s = demo();
    s.execute("mixer.addInsert", json!({"strip": "A1", "effect": "convolution_reverb"})).unwrap();
    let flag = |s: &Session| a1(s).effects[0].params.get("reference_stereo").map(|p| p.value.clone());
    assert_eq!(flag(&s), Some(ParamValue::Bool(true)));
    assert!(s.execute("mixer.setInsert", json!({"strip": "A1", "slot": 0, "params": {"reference_stereo": false}})).is_err());
    for cmd in ["mixer.setValue", "mixer.setKeyframe"] {
        let r = s.execute(cmd, json!({"strip": "A1", "lane": "fx.0.reference_stereo", "value": 0.0, "time": 0}));
        assert!(r.is_err(), "{cmd} took the flag");
    }
    let clip = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    s.execute("effects.apply", json!({"clips": [clip], "effect": "convolution_reverb"})).unwrap();
    assert!(s.execute("clipMixer.set", json!({"clip": clip, "effect": "convolution_reverb", "param": "reference_stereo", "value": 0.0})).is_err());
    assert_eq!(flag(&s), Some(ParamValue::Bool(true)));
    s.execute("mixer.setInsert", json!({"strip": "A1", "slot": 0, "params": {"mix": 50.0}})).unwrap();
    let r = s.execute("mixer.inspect", json!({})).unwrap();
    let params = &r["strips"][0]["inserts"][0]["params"];
    assert!(params.get("mix").is_some() && params.get("reference_stereo").is_none(), "{r}");
}

#[test]
fn keyframes_by_command_and_pen_edits() {
    let mut s = demo();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "time": sec(1.0), "value": -10.0})).unwrap();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "time": sec(2.0), "value": 0.0})).unwrap();
    assert_eq!(vol_at(&s, 0.0), -10.0);
    assert!((vol_at(&s, 1.5) + 5.0).abs() < 1e-9);
    s.execute("mixer.moveKeyframe", json!({"strip": "A1", "time": sec(2.0), "newTime": sec(3.0), "value": -20.0})).unwrap();
    assert!((vol_at(&s, 2.0) + 15.0).abs() < 1e-9);
    s.execute("mixer.deleteKeyframe", json!({"strip": "A1", "time": sec(1.0)})).unwrap();
    assert_eq!(vol_at(&s, 0.0), -20.0);
    // a fader move on an automated lane (Read, stopped) adds a keyframe at the playhead
    s.execute("playhead.set", json!({"seconds": 5.0})).unwrap();
    s.execute("mixer.setValue", json!({"strip": "A1", "value": -3.0})).unwrap();
    assert_eq!(vol_at(&s, 5.0), -3.0);
    assert_eq!(a1(&s).lane_keyframes(LANE_VOLUME).len(), 2);
    // mute keyframes hold
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "lane": "mute", "time": sec(1.0), "value": true})).unwrap();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "lane": "mute", "time": sec(2.0), "value": false})).unwrap();
    assert_eq!(a1(&s).lane_value("mute", Tick(sec(1.9))), 1.0);
    s.execute("mixer.clearLane", json!({"strip": "A1", "lane": "volume"})).unwrap();
    assert!(a1(&s).lane_keyframes(LANE_VOLUME).is_empty());
    // effect parameter lanes
    s.execute("mixer.addInsert", json!({"strip": "A1", "effect": "amplify"})).unwrap();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "lane": "fx.0.gain", "time": sec(1.0), "value": 6.0})).unwrap();
    assert!(a1(&s).automated_lanes().contains(&"fx.0.gain".to_string()));
}

/// A dragged segment writes both its ends at their own times in one step, wherever the playhead
/// is; a dragged keyframe moves to `newTime`, says where it landed, and a gesture's updates under
/// one `merge` key are one undo step.
#[test]
fn segment_and_keyframe_drags_are_one_step_each() {
    let mut s = demo();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "time": sec(1.0), "value": -10.0})).unwrap();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "time": sec(3.0), "value": -20.0})).unwrap();
    s.execute("playhead.set", json!({"seconds": 5.0})).unwrap();
    let steps = |s: &Session| s.history.undo.len();
    let before = steps(&s);
    for (n, delta) in [(0, 2.0), (1, 4.0)] {
        let keys = json!([[sec(1.0), -10.0 + delta], [sec(3.0), -20.0 + delta]]);
        s.execute("mixer.setKeyframe", json!({"strip": "A1", "keys": keys, "merge": "segment", "begin": n == 0})).unwrap();
    }
    assert_eq!(steps(&s), before + 1, "one gesture, one step");
    assert_eq!((vol_at(&s, 1.0), vol_at(&s, 3.0)), (-6.0, -16.0), "both ends moved");
    assert_eq!(a1(&s).lane_keyframes(LANE_VOLUME).len(), 2, "no keyframe at the playhead");
    assert!(s.execute("mixer.setKeyframe", json!({"strip": "A1", "keys": [[-1, 0.0]]})).is_err());
    assert!(s.execute("mixer.setKeyframe", json!({"strip": "A1", "keys": []})).is_err());

    // a keyframe dragged later over several updates: each moves on from where the last left it
    let before = steps(&s);
    let mut at = sec(3.0);
    for (n, to) in [3.5, 4.0].into_iter().enumerate() {
        let r = s.execute("mixer.moveKeyframe", json!({"strip": "A1", "time": at, "newTime": sec(to), "merge": "key", "begin": n == 0})).unwrap();
        at = r["time"].as_i64().unwrap();
        assert_eq!(at, sec(to));
    }
    assert_eq!(steps(&s), before + 1, "one gesture, one step");
    assert_eq!(vol_at(&s, 4.0), -16.0, "the keyframe sits at 4 s");
}

/// Simulate a fader gesture: `(seconds, dB)` samples as the UI would send them each frame.
fn gesture(s: &mut Session, strip: &str, pts: &[(f64, f64)]) {
    for &(t, v) in pts {
        s.execute("mixer.touch", json!({"strip": strip, "lane": "volume", "value": v, "time": sec(t)})).unwrap();
    }
}

#[test]
fn touch_records_while_held_and_returns_over_automatch() {
    let mut s = demo();
    set_mode(&mut s, "A1", "Touch");
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    assert!(s.execute("mixer.recordStart", json!({})).is_err(), "already recording");
    // hold -10 dB from 1 s to 2 s (frames every 1/30 s)
    let pts: Vec<(f64, f64)> = (0..=30).map(|i| (1.0 + i as f64 / 30.0, -10.0)).collect();
    gesture(&mut s, "A1", &pts);
    // the audio follows the fader while recording
    assert_eq!(s.previews.live.get(a1(&s).id, LANE_VOLUME).map(|o| o.value), Some(-10.0));
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(2.0)})).unwrap();
    let r = s.execute("mixer.recordStop", json!({"time": sec(5.0)})).unwrap();
    assert_eq!(r["lanes"], 1);
    assert!(!s.previews.live.is_active());
    assert_eq!(vol_at(&s, 0.5), 0.0, "before the touch: unchanged");
    assert_eq!(vol_at(&s, 1.5), -10.0);
    assert!((vol_at(&s, 2.5) + 5.0).abs() < 0.01, "halfway back after 0.5 s of the 1 s automatch: {}", vol_at(&s, 2.5));
    assert_eq!(vol_at(&s, 3.5), 0.0, "back to the old automation");
    // thinned: a held value is a few keyframes, not 31
    assert!(a1(&s).lane_keyframes(LANE_VOLUME).len() <= 5, "{:?}", a1(&s).lane_keyframes(LANE_VOLUME));
    // one undo step removes the pass
    s.execute("edit.undo", json!({})).unwrap();
    assert!(a1(&s).lane_keyframes(LANE_VOLUME).is_empty());
}

#[test]
fn touch_over_existing_automation_and_custom_automatch() {
    let mut s = demo();
    s.execute("prefs.set", json!({"key": "audio.automatchTime", "value": 2.0})).unwrap();
    s.execute("mixer.writeAutomation", json!({"strip": "A1", "points": [[0, -20.0], [sec(8.0), -20.0]]})).unwrap();
    set_mode(&mut s, "A1", "Touch");
    s.execute("mixer.recordStart", json!({"time": sec(0.5)})).unwrap();
    gesture(&mut s, "A1", &[(1.0, 0.0), (1.5, 0.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(1.5)})).unwrap();
    s.execute("mixer.recordStop", json!({"time": sec(6.0)})).unwrap();
    assert_eq!(vol_at(&s, 0.9), -20.0);
    assert_eq!(vol_at(&s, 1.25), 0.0);
    assert!((vol_at(&s, 2.5) + 10.0).abs() < 0.05, "{}", vol_at(&s, 2.5));
    assert_eq!(vol_at(&s, 4.0), -20.0);
    assert_eq!(vol_at(&s, 7.0), -20.0);
}

/// Escape on a touch takes back only that touch: its samples and its live override go, an
/// earlier touch of the same lane and other lanes stay, and nothing is committed.
#[test]
fn a_cancelled_touch_drops_only_its_own_samples() {
    let mut s = demo();
    set_mode(&mut s, "A1", "Touch");
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    // a first touch, released: kept
    gesture(&mut s, "A1", &[(1.0, -10.0), (1.5, -10.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(1.5)})).unwrap();
    // a pan touch on the same strip, still held: another lane
    s.execute("mixer.touch", json!({"strip": "A1", "lane": "pan", "value": -40.0, "time": sec(3.5)})).unwrap();
    // a second volume touch, cancelled by Escape
    gesture(&mut s, "A1", &[(4.0, -30.0), (4.5, -30.0)]);
    assert_eq!(s.previews.live.get(a1(&s).id, LANE_VOLUME).map(|o| o.value), Some(-30.0));
    let r = s.execute("mixer.release", json!({"strip": "A1", "time": sec(4.5), "cancel": true})).unwrap();
    assert_eq!(r["cancelled"], true);
    assert!(s.previews.live.get(a1(&s).id, LANE_VOLUME).is_none(), "the cancelled touch's override goes");
    s.execute("mixer.release", json!({"strip": "A1", "lane": "pan", "time": sec(4.5)})).unwrap();
    s.execute("mixer.recordStop", json!({"time": sec(8.0)})).unwrap();
    assert_eq!(vol_at(&s, 1.25), -10.0, "the earlier touch is recorded");
    assert!(vol_at(&s, 4.25) > -30.0, "the cancelled touch is not: {}", vol_at(&s, 4.25));
    assert_eq!(vol_at(&s, 6.0), 0.0);
    assert!(!a1(&s).lane_keyframes("pan").is_empty(), "the other lane is recorded");

    // a touch that started a lane's only gesture: cancelled, nothing is written for it
    let mut s = demo();
    set_mode(&mut s, "A1", "Latch");
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    gesture(&mut s, "A1", &[(1.0, -12.0), (2.0, -12.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(2.0), "cancel": true})).unwrap();
    s.execute("mixer.recordStop", json!({"time": sec(4.0)})).unwrap();
    assert!(a1(&s).lane_keyframes(LANE_VOLUME).is_empty(), "{:?}", a1(&s).lane_keyframes(LANE_VOLUME));

    // without a pass, Escape commits nothing
    let mut s = demo();
    gesture(&mut s, "A1", &[(1.0, -12.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "cancel": true})).unwrap();
    assert_eq!(a1(&s).volume_db, 0.0);
    assert!(!s.previews.live.is_active());
}

#[test]
fn latch_holds_until_stop() {
    let mut s = demo();
    s.execute("mixer.writeAutomation", json!({"strip": "A1", "points": [[0, 0.0], [sec(8.0), 0.0]]})).unwrap();
    set_mode(&mut s, "A1", "Latch");
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    gesture(&mut s, "A1", &[(1.0, -4.0), (1.5, -8.0), (2.0, -12.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(2.0)})).unwrap();
    s.execute("mixer.recordStop", json!({"time": sec(4.0)})).unwrap();
    assert_eq!(vol_at(&s, 0.5), 0.0);
    assert!((vol_at(&s, 1.25) + 6.0).abs() < 1e-6);
    assert_eq!(vol_at(&s, 3.0), -12.0, "latched");
    assert_eq!(vol_at(&s, 3.99), -12.0);
    assert!(vol_at(&s, 4.5) > -12.0, "existing automation after the stop resumes");
}

#[test]
fn write_overwrites_from_start_and_switches_to_touch() {
    let mut s = demo();
    s.execute("mixer.writeAutomation", json!({"strip": "A1", "points": [[0, -30.0], [sec(8.0), 0.0]]})).unwrap();
    s.execute("mixer.setStrip", json!({"strip": "A1", "mode": "Write"})).unwrap();
    s.execute("mixer.recordStart", json!({"time": sec(2.0)})).unwrap();
    let start_val = -30.0 + 30.0 * 2.0 / 8.0;
    // untouched until 3 s: the fader's value at the start is written
    gesture(&mut s, "A1", &[(3.0, -6.0), (3.5, -6.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(3.5)})).unwrap();
    s.execute("mixer.recordStop", json!({"time": sec(5.0)})).unwrap();
    assert!((vol_at(&s, 1.0) - (-30.0 + 30.0 / 8.0)).abs() < 0.05, "before the pass: unchanged");
    assert!((vol_at(&s, 2.5) - start_val).abs() < 0.05, "{}", vol_at(&s, 2.5));
    assert_eq!(vol_at(&s, 4.0), -6.0);
    assert_eq!(vol_at(&s, 4.9), -6.0, "Write holds the last value to the stop");
    assert_eq!(a1(&s).mixer.mode, AutomationMode::Touch, "Switch to Touch after Write");
    // pan and mute are written too
    assert!(a1(&s).lane_keyframes("pan").len() >= 2 && a1(&s).lane_keyframes("mute").len() >= 2);
    // the preference can keep Write
    s.execute("prefs.set", json!({"key": "audio.switchToTouchAfterWrite", "value": false})).unwrap();
    s.execute("mixer.setStrip", json!({"strip": "A1", "mode": "Write"})).unwrap();
    s.execute("mixer.recordStart", json!({"time": sec(6.0)})).unwrap();
    s.execute("mixer.recordStop", json!({"time": sec(7.0)})).unwrap();
    assert_eq!(a1(&s).mixer.mode, AutomationMode::Write);
}

#[test]
fn read_mode_does_not_record_and_commits_once_without_a_pass() {
    let mut s = demo();
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    gesture(&mut s, "A1", &[(1.0, -6.0), (2.0, -9.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(2.0)})).unwrap();
    let r = s.execute("mixer.recordStop", json!({"time": sec(3.0)})).unwrap();
    assert_eq!(r["lanes"], 0);
    assert!(a1(&s).lane_keyframes(LANE_VOLUME).is_empty());
    // with no automation to read, the level set during the pass is kept (#2857; see
    // fader_moves_during_playback_in_read_mode)
    assert_eq!(a1(&s).volume_db, -9.0);
    // stopped: a drag is heard live, then committed as one undo step
    let undo0 = s.history.undo.len();
    gesture(&mut s, "A1", &[(0.0, -2.0), (0.0, -4.0), (0.0, -5.0)]);
    assert_eq!(a1(&s).volume_db, -9.0);
    s.execute("mixer.release", json!({"strip": "A1"})).unwrap();
    assert_eq!(a1(&s).volume_db, -5.0);
    assert_eq!(s.history.undo.len(), undo0 + 1);
}

/// While playing in Read mode a fader move over a lane with no automation is kept (#2857), as in
/// Premiere Pro; over an automated lane it returns to the automation when let go.
#[test]
fn fader_moves_during_playback_in_read_mode() {
    let mut s = demo();
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    let undo0 = s.history.undo.len();
    gesture(&mut s, "A1", &[(1.0, -6.0), (1.1, -9.0)]);
    assert_eq!(s.previews.live.get(a1(&s).id, LANE_VOLUME).map(|o| o.value), Some(-9.0), "heard while held");
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(1.2)})).unwrap();
    assert_eq!(a1(&s).volume_db, -9.0, "no automation to return to: the level stays");
    assert!(s.previews.live.get(a1(&s).id, LANE_VOLUME).is_none());
    assert_eq!(s.history.undo.len(), undo0 + 1);
    // a second move during the same pass, and the pass ends without writing automation
    gesture(&mut s, "A1", &[(2.0, -3.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(2.0)})).unwrap();
    assert_eq!(a1(&s).volume_db, -3.0);
    let r = s.execute("mixer.recordStop", json!({"time": sec(3.0)})).unwrap();
    assert_eq!(r["lanes"], 0);
    assert!(a1(&s).lane_keyframes(LANE_VOLUME).is_empty());

    // Off ignores automation: the fader is a plain control too
    let mut s = demo();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "time": sec(1.0), "value": -10.0})).unwrap();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "time": sec(2.0), "value": 0.0})).unwrap();
    set_mode(&mut s, "A1", "Off");
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    gesture(&mut s, "A1", &[(1.0, -20.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(1.0)})).unwrap();
    assert_eq!(a1(&s).volume_db, -20.0);
    assert_eq!(a1(&s).lane_keyframes(LANE_VOLUME).len(), 2, "no keyframe added");

    // Read over an automated lane: the move is not recorded and the control returns to the automation
    let mut s = demo();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "time": sec(1.0), "value": -10.0})).unwrap();
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "time": sec(2.0), "value": 0.0})).unwrap();
    let before = s.project.clone();
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    gesture(&mut s, "A1", &[(1.0, -20.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(1.0)})).unwrap();
    assert!(s.previews.live.get(a1(&s).id, LANE_VOLUME).is_none());
    s.execute("mixer.recordStop", json!({"time": sec(3.0)})).unwrap();
    assert_eq!(*s.project, *before, "automation untouched");
}

#[test]
fn recorded_pass_plays_back_through_the_mix() {
    let mut s = demo();
    // only A1 (the demo has music on another track)
    s.execute("mixer.setStrip", json!({"strip": "A1", "solo": true})).unwrap();
    set_mode(&mut s, "A1", "Latch");
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    gesture(&mut s, "A1", &[(0.5, -96.0)]);
    s.execute("mixer.release", json!({"strip": "A1", "time": sec(0.5)})).unwrap();
    s.execute("mixer.recordStop", json!({"time": sec(2.0)})).unwrap();
    let q = s.active_sequence().unwrap();
    let seq_id = s.state.active_sequence.unwrap();
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let b = s.previews.mix(&s.project, seq_id, 48_000, 4_800, &provider);
    assert!(b.channels[0].iter().all(|x| x.abs() < 1e-6), "faded out by the recorded automation");
    let before = filmcraft_render::audio::mix_sequence(&s.project, q, 0, 4_800, &provider);
    assert!(before.channels[0].iter().any(|x| x.abs() > 1e-4), "audible before the move");
    // master strip automation
    s.execute("mixer.setKeyframe", json!({"strip": "Mix", "time": 0, "value": -6.0})).unwrap();
    assert_eq!(s.active_sequence().unwrap().master_volume_at(Tick(sec(1.0))), -6.0);
    assert!(s.active_sequence().unwrap().strip(MASTER_STRIP).is_some());
}

#[test]
fn audio_gain_modes_and_peak() {
    let mut s = demo();
    let clips: Vec<u64> = a1(&s).items.iter().take(3).map(|i| i.id.0).collect();
    s.execute("timeline.select", json!({"clips": clips})).unwrap();
    let pk = s.execute("clip.audioPeak", json!({})).unwrap();
    let peak = pk["peakDb"].as_f64().unwrap();
    assert!(peak.is_finite() && peak > -60.0, "{pk}");
    // adjust (and the old {db, relative} form)
    s.execute("clip.audioGain", json!({"mode": "adjust", "db": -2.0})).unwrap();
    assert_eq!(a1(&s).items[0].gain_db, -2.0);
    s.execute("clip.audioGain", json!({"db": 1.0, "relative": true})).unwrap();
    assert_eq!(a1(&s).items[0].gain_db, -1.0);
    s.execute("clip.audioGain", json!({"mode": "set", "db": 3.0})).unwrap();
    assert!(a1(&s).items.iter().take(3).all(|i| i.gain_db == 3.0));
    // normalize max peak: the loudest clip lands on the target, the others keep their offsets
    s.execute("clip.audioGain", json!({"mode": "normalizeMax", "db": -1.0})).unwrap();
    let pk = s.execute("clip.audioPeak", json!({})).unwrap();
    assert!((pk["peakDb"].as_f64().unwrap() + 1.0).abs() < 1e-6, "{pk}");
    let g: Vec<f64> = a1(&s).items.iter().take(3).map(|i| i.gain_db).collect();
    assert!(g.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-9), "same adjustment for all: {g:?}");
    // normalize all peaks: every clip on the target
    s.execute("clip.audioGain", json!({"mode": "normalizeAll", "db": -6.0})).unwrap();
    let pk = s.execute("clip.audioPeak", json!({})).unwrap();
    for c in pk["clips"].as_array().unwrap() {
        let total = c["sourcePeakDb"].as_f64().unwrap() + c["gainDb"].as_f64().unwrap();
        assert!((total + 6.0).abs() < 1e-6, "{c}");
    }
    assert!(s.execute("clip.audioGain", json!({"mode": "loud"})).is_err());
}

#[test]
fn audio_gain_reports_only_audio_items_it_updates() {
    for mode in ["set", "adjust"] {
        for target in [29, 30] {
            for linked in [true, false] {
                let mut s = demo();
                s.execute("sequence.linkedSelection", json!({"on": linked})).unwrap();
                let r = s.execute("clip.audioGain", json!({"clips": [target], "mode": mode, "db": -6})).unwrap();
                let applied = linked || target == 30;
                assert_eq!(r["clips"], usize::from(applied), "{mode}, target {target}, linked {linked}: {r}");
                assert_eq!(r["gainDb"], if applied { json!([{"clip": 30, "gainDb": -6.0}]) } else { json!([]) });
                let q = s.active_sequence().unwrap();
                assert_eq!(q.find_item(ClipId(29)).unwrap().1.gain_db, 0.0);
                assert_eq!(q.find_item(ClipId(30)).unwrap().1.gain_db, if applied { -6.0 } else { 0.0 });
                if applied {
                    s.execute("edit.undo", json!({})).unwrap();
                    assert_eq!(s.active_sequence().unwrap().find_item(ClipId(30)).unwrap().1.gain_db, 0.0);
                    s.execute("edit.redo", json!({})).unwrap();
                    assert_eq!(s.active_sequence().unwrap().find_item(ClipId(30)).unwrap().1.gain_db, -6.0);
                }
            }
        }
    }
}

#[test]
fn audio_gain_reports_the_clamped_stored_gain() {
    for mode in ["set", "adjust"] {
        for db in [-200.0_f64, 200.0] {
            let mut s = demo();
            s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
            let r = s.execute("clip.audioGain", json!({"clips": [30], "mode": mode, "db": db})).unwrap();
            let stored = s.active_sequence().unwrap().find_item(ClipId(30)).unwrap().1.gain_db;
            assert_eq!(stored, db.clamp(-96.0, 96.0));
            assert_eq!(r["gainDb"], json!([{"clip": 30, "gainDb": stored}]));
        }
    }
}

#[test]
fn default_audio_transition_is_used_by_apply() {
    let mut s = demo();
    s.execute("effects.setDefaultTransition", json!({"effect": "Exponential Fade"})).unwrap();
    assert_eq!(s.state.default_audio_transition, "exponential_fade");
    assert!(s.execute("effects.setDefaultTransition", json!({"effect": "amplify"})).is_err());
    let clip = a1(&s).items[1].id.0;
    s.execute("sequence.applyAudioTransition", json!({"clip": clip})).unwrap();
    let tr = &a1(&s).transitions;
    assert_eq!(tr.len(), 1);
    assert_eq!(tr[0].effect.effect, "exponential_fade");
}

// ------------------------------------------------------------------------------------- Audio Clip Mixer automation

/// The first clip on A1 and a time range well inside it.
fn a1_clip(s: &Session) -> (filmcraft_project::ClipId, Tick, Tick) {
    let c = &a1(s).items[0];
    let len = c.duration.0;
    (c.id, Tick(c.start.0 + len / 5), Tick(c.start.0 + len * 4 / 5))
}

fn clip_level(s: &Session, clip: filmcraft_project::ClipId, t: Tick) -> f64 {
    let (_, c) = s.active_sequence().unwrap().find_item(clip).unwrap();
    c.effect("volume").unwrap().f64_at("level", c.source_time_at(t))
}

fn clip_level_kfs(s: &Session, clip: filmcraft_project::ClipId) -> usize {
    let (_, c) = s.active_sequence().unwrap().find_item(clip).unwrap();
    c.effect("volume").unwrap().param("level").unwrap().keyframes.len()
}

/// Typed Clip Mixer values (no `merge`) are each their own undo step, while the updates of one drag
/// under a merge key are one step and `begin` starts the next drag's step.
#[test]
fn clip_mixer_set_merges_only_under_a_merge_key() {
    let mut s = demo();
    let (clip, t0, _) = a1_clip(&s);
    let set = |s: &mut Session, value: f64, extra: Value| {
        let mut p = json!({"clip": clip.0, "effect": "volume", "param": "level", "value": value, "time": t0.0});
        if let (Value::Object(p), Value::Object(extra)) = (&mut p, extra) {
            p.extend(extra);
        }
        s.execute("clipMixer.set", p).unwrap();
    };
    let base = s.history.undo.len();
    set(&mut s, -3.0, json!({}));
    set(&mut s, -4.0, json!({}));
    assert_eq!(s.history.undo.len(), base + 2, "two typed values, two steps");

    let typed = s.history.undo.len();
    let key = format!("clipMixer:{}:volume:level", clip.0);
    set(&mut s, -5.0, json!({"merge": key, "begin": true}));
    set(&mut s, -6.0, json!({"merge": key, "begin": false}));
    set(&mut s, -7.0, json!({"merge": key, "begin": false}));
    assert_eq!(s.history.undo.len(), typed + 1, "one drag, one step");
    set(&mut s, -8.0, json!({"merge": key, "begin": true}));
    assert_eq!(s.history.undo.len(), typed + 2, "the next drag begins its own step");
    assert!((clip_level(&s, clip, t0) + 8.0).abs() < 1e-6);
}

#[test]
fn clip_mixer_touch_writes_clip_keyframes_and_ramps_back() {
    let mut s = demo();
    s.prefs.audio.automatch_time = 0.0;
    let (clip, t0, t1) = a1_clip(&s);
    let base = clip_level(&s, clip, t0);
    let kf0 = clip_level_kfs(&s, clip);
    let mid = Tick((t0.0 + t1.0) / 2);
    assert!(s.execute("clipMixer.setMode", json!({"track": "Mix", "mode": "Touch"})).is_err(), "audio tracks only");
    s.execute("clipMixer.setMode", json!({"track": "A1", "mode": "Touch"})).unwrap();
    assert_eq!(s.execute("mixer.inspect", json!({})).unwrap()["clipModes"][0]["mode"], "Touch");
    let undo0 = s.history.undo.len();
    s.execute("mixer.recordStart", json!({"time": t0.0})).unwrap();
    // a dense linear fader move from 0 to −12 dB over [t0, mid], then let go
    let steps = 200;
    for i in 0..=steps {
        let t = Tick(t0.0 + (mid.0 - t0.0) * i / steps);
        let r = s.execute("clipMixer.touch", json!({"track": "A1", "lane": "volume", "value": -12.0 * i as f64 / steps as f64, "time": t.0})).unwrap();
        assert_eq!(r["recording"], true);
    }
    // the held value is heard live on the track
    let tid = a1(&s).id;
    assert_eq!(s.previews.live.get(tid, filmcraft_render::audio::CLIP_LANE_VOLUME).map(|o| o.value), Some(-12.0));
    s.execute("clipMixer.release", json!({"track": "A1", "lane": "volume", "time": mid.0})).unwrap();
    let r = s.execute("mixer.recordStop", json!({"time": t1.0})).unwrap();
    assert_eq!(r["lanes"], 1);
    assert_eq!(s.history.undo.len(), undo0 + 1, "one undo step");
    // thinned: the 201-point ramp is two keyframes plus the boundary keyframes
    let n = clip_level_kfs(&s, clip);
    assert!((2..=6).contains(&n), "{n} keyframes");
    assert!((clip_level(&s, clip, t0) - 0.0).abs() < 0.06);
    assert!((clip_level(&s, clip, Tick((t0.0 + mid.0) / 2)) + 6.0).abs() < 0.1, "{}", clip_level(&s, clip, Tick((t0.0 + mid.0) / 2)));
    assert!((clip_level(&s, clip, Tick(mid.0 - 1)) + 12.0).abs() < 0.1);
    // outside the gesture the clip keeps its old value; after the release (automatch 0)
    // it is back to the automation at once
    let c_start = s.active_sequence().unwrap().find_item(clip).unwrap().1.start;
    assert!((clip_level(&s, clip, Tick(c_start.0 + 1)) - base).abs() < 1e-9);
    assert!((clip_level(&s, clip, Tick(t1.0 - 1)) - base).abs() < 1e-9, "{}", clip_level(&s, clip, Tick(t1.0 - 1)));
    assert!(s.previews.live.get(tid, filmcraft_render::audio::CLIP_LANE_VOLUME).is_none(), "overrides cleared");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(clip_level_kfs(&s, clip), kf0);
}

#[test]
fn clip_mixer_latch_and_write_hold_until_stop() {
    let mut s = demo();
    let (clip, t0, t1) = a1_clip(&s);
    let mid = Tick((t0.0 + t1.0) / 2);
    let base = clip_level(&s, clip, t0);
    // Latch: from the first touch, the last value holds until playback stops
    s.execute("clipMixer.setMode", json!({"track": "A1", "mode": "Latch"})).unwrap();
    s.execute("mixer.recordStart", json!({"time": t0.0})).unwrap();
    s.execute("clipMixer.touch", json!({"track": "A1", "lane": "volume", "value": -6.0, "time": mid.0})).unwrap();
    s.execute("clipMixer.release", json!({"track": "A1", "lane": "volume", "time": mid.0 + sec(0.1)})).unwrap();
    s.execute("mixer.recordStop", json!({"time": t1.0})).unwrap();
    assert!((clip_level(&s, clip, Tick(t0.0 + sec(0.01))) - base).abs() < 1e-9, "untouched before the first touch");
    assert!((clip_level(&s, clip, Tick(t1.0 - sec(0.01))) + 6.0).abs() < 1e-6, "latched");
    // Write: records from the start of playback (pan too), even without a touch
    let mut s = demo();
    let (clip, t0, t1) = a1_clip(&s);
    s.execute("clipMixer.setMode", json!({"track": "A1", "mode": "Write"})).unwrap();
    let r = s.execute("mixer.recordStart", json!({"time": t0.0})).unwrap();
    assert_eq!(r["writing"], 2, "volume and pan");
    s.execute("clipMixer.touch", json!({"track": "A1", "lane": "pan", "value": -40.0, "time": t0.0 + sec(0.2)})).unwrap();
    s.execute("mixer.recordStop", json!({"time": t1.0})).unwrap();
    let (_, c) = s.active_sequence().unwrap().find_item(clip).unwrap();
    let bal = c.effect("panner").unwrap().f64_at("balance", c.source_time_at(Tick(t1.0 - sec(0.01))));
    assert!((bal + 40.0).abs() < 1e-6, "{bal}");
    // Read mode: touching does not record; without a pass a release commits the value once
    let mut s = demo();
    let (clip, t0, _) = a1_clip(&s);
    let kf0 = clip_level_kfs(&s, clip);
    let r = s.execute("clipMixer.touch", json!({"track": "A1", "lane": "volume", "value": -3.0, "time": t0.0})).unwrap();
    assert_eq!(r["recording"], false);
    s.execute("clipMixer.release", json!({"track": "A1", "lane": "volume", "time": t0.0})).unwrap();
    assert!((clip_level(&s, clip, t0) + 3.0).abs() < 1e-9);
    assert_eq!(clip_level_kfs(&s, clip), kf0, "static value, no keyframe");
}

/// A Clip Mixer control let go after playback crossed a clip boundary changes the clip it was
/// grabbed on, not the one now under the playhead, and letting go over a gap is not an error.
#[test]
fn clip_mixer_release_commits_to_the_clip_that_was_grabbed() {
    let mut s = demo();
    let (c0, c1) = (a1(&s).items[0].clone(), a1(&s).items[1].clone());
    let (in0, in1) = (Tick(c0.start.0 + c0.duration.0 / 2), Tick(c1.start.0 + c1.duration.0 / 2));
    let before1 = clip_level(&s, c1.id, in1);
    s.execute("clipMixer.touch", json!({"track": "A1", "lane": "volume", "value": -7.0, "time": in0.0})).unwrap();
    s.execute("clipMixer.release", json!({"track": "A1", "lane": "volume", "time": in1.0})).unwrap();
    assert!((clip_level(&s, c0.id, in0) + 7.0).abs() < 1e-9, "the grabbed clip changed");
    assert!((clip_level(&s, c1.id, in1) - before1).abs() < 1e-9, "the clip now under the playhead did not");
    // let go well past the last clip: still fine, still the grabbed clip
    let end = a1(&s).items.last().map(|c| c.end().0).unwrap_or(0) + sec(60.0);
    s.execute("clipMixer.touch", json!({"track": "A1", "lane": "volume", "value": -4.0, "time": in0.0})).unwrap();
    s.execute("clipMixer.release", json!({"track": "A1", "lane": "volume", "time": end})).unwrap();
    assert!((clip_level(&s, c0.id, in0) + 4.0).abs() < 1e-9);
}

/// In Off mode a Clip Mixer commit sets the parameter's static value even when it has keyframes,
/// instead of adding a keyframe.
#[test]
fn clip_mixer_off_mode_commits_a_static_value_over_keyframes() {
    let mut s = demo();
    let (clip, t0, _) = a1_clip(&s);
    let track = a1(&s).id;
    s.edit_sequence("keyframes", |q, _, _| {
        let c = q.mix_track_mut(track).and_then(|tr| tr.items.first_mut()).ok_or(EngineError::NoSequence)?;
        let mt = c.source_time_at(Tick(c.start.0 + 1));
        let p = c.effect_mut("volume").and_then(|e| e.param_mut("level")).ok_or(EngineError::NoSequence)?;
        p.put_keyframe(mt, ParamValue::Float(-10.0));
        Ok(())
    })
    .unwrap();
    let kf = clip_level_kfs(&s, clip);
    assert!(kf >= 1);
    s.execute("clipMixer.setMode", json!({"track": "A1", "mode": "Off"})).unwrap();
    s.execute("clipMixer.touch", json!({"track": "A1", "lane": "volume", "value": -3.0, "time": t0.0})).unwrap();
    s.execute("clipMixer.release", json!({"track": "A1", "lane": "volume", "time": t0.0})).unwrap();
    assert_eq!(clip_level_kfs(&s, clip), kf, "no keyframe added");
    let (_, c) = s.active_sequence().unwrap().find_item(clip).unwrap();
    assert_eq!(c.effect("volume").unwrap().param("level").unwrap().value, ParamValue::Float(-3.0), "the static value is set");
}

#[test]
fn clip_automation_spanning_two_clips_writes_both() {
    let mut s = demo();
    let tr = a1(&s).clone();
    if tr.items.len() < 2 {
        return;
    }
    let (c0, c1) = (&tr.items[0], &tr.items[1]);
    let (ta, tb) = (Tick(c0.end().0 - sec(0.5)), Tick(c1.start.0 + sec(0.5)));
    let base1 = clip_level(&s, c1.id, Tick(c1.start.0 + sec(1.0)));
    s.execute("clipMixer.setMode", json!({"track": "A1", "mode": "Latch"})).unwrap();
    s.execute("mixer.recordStart", json!({"time": ta.0})).unwrap();
    s.execute("clipMixer.touch", json!({"track": "A1", "lane": "volume", "value": -9.0, "time": ta.0})).unwrap();
    s.execute("mixer.recordStop", json!({"time": tb.0})).unwrap();
    assert!((clip_level(&s, c0.id, Tick(c0.end().0 - sec(0.1))) + 9.0).abs() < 1e-6);
    assert!((clip_level(&s, c1.id, Tick(c1.start.0 + sec(0.1))) + 9.0).abs() < 1e-6);
    assert!((clip_level(&s, c1.id, Tick(c1.start.0 + sec(1.0))) - base1).abs() < 1e-9, "after the range: unchanged");
}

// ------------------------------------------------------------------------------------- 5.1

#[test]
fn surround_sequence_settings_and_panner_lanes() {
    let mut s = demo();
    assert_eq!(s.execute("mixer.inspect", json!({})).unwrap()["strips"][0]["pans51"], false);
    s.execute("sequence.settings", json!({"mix": "5.1"})).unwrap();
    assert_eq!(s.active_sequence().unwrap().settings.audio_master, filmcraft_project::AudioChannels::Surround51);
    let v = s.execute("mixer.inspect", json!({})).unwrap();
    assert_eq!(v["strips"][0]["pans51"], true);
    assert_eq!(v["strips"][0]["outputChannels"], "5.1");
    assert_eq!(v["strips"].as_array().unwrap().last().unwrap()["channels"], "5.1");
    s.execute("mixer.setValue", json!({"strip": "A1", "lane": "pan51.x", "value": -50.0})).unwrap();
    s.execute("mixer.setValue", json!({"strip": "A1", "lane": "pan51.center", "value": 250.0})).unwrap();
    let v = s.execute("mixer.inspect", json!({})).unwrap();
    assert_eq!(v["strips"][0]["pan51"]["x"], -50.0);
    assert_eq!(v["strips"][0]["pan51"]["center"], 100.0, "clamped");
    assert!(s.execute("mixer.setValue", json!({"strip": "Mix", "lane": "pan51.x", "value": 1.0})).is_err());
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.execute("mixer.inspect", json!({})).unwrap()["strips"][0]["pan51"]["x"], 0.0);
    // the mix is six channels; mix_sequence folds it to stereo
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let q = s.active_sequence().unwrap();
    assert_eq!(filmcraft_render::mixer::mix_graph(&s.project, q, 0, 480, &provider, None).channels.len(), 6);
    assert_eq!(filmcraft_render::audio::mix_sequence(&s.project, q, 0, 480, &provider).channels.len(), 2);
    // a Write pass on a strip feeding 5.1 records the puck, not the stereo pan
    set_mode(&mut s, "A1", "Write");
    let r = s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    assert_eq!(r["writing"], 4);
    s.execute("mixer.recordStop", json!({"time": sec(1.0)})).unwrap();
    // New Sequence with a 5.1 Mix and 5.1 tracks
    s.execute("file.newSequence", json!({"name": "surround", "mix": "5.1", "trackType": "5.1", "audio": 2})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.settings.audio_master, filmcraft_project::AudioChannels::Surround51);
    assert!(q.audio_tracks.iter().all(|t| t.channels == filmcraft_project::AudioChannels::Surround51));
    assert!(s.execute("file.newSequence", json!({"mix": "7.1"})).is_err());
    s.execute("file.newSequence", json!({"trackType": "Standard"})).unwrap();
}

#[test]
fn audio_transition_schema_lists_edge_params_and_reverse() {
    let params = find_command("sequence.applyAudioTransition").unwrap().params;
    for key in ["\"edge\"", "\"params\"", "\"reverse\"", "constant_power"] {
        assert!(params.contains(key), "schema `{params}` is missing {key}");
    }
}

// ------------------------------------------------------------------------------------- live ducking

fn duck_of(s: &Session, track: usize) -> Option<&filmcraft_project::EffectInstance> {
    s.active_sequence().unwrap().audio_tracks[track].effects.iter().find(|e| e.effect == "ducking")
}

/// The range of a Ducking number as the effect defines it.
fn duck_range(id: &str) -> (f64, f64) {
    match filmcraft_project::find_effect("ducking").unwrap().param(id).unwrap().kind {
        filmcraft_project::ParamKind::Float { min, max, .. } => (min, max),
        ref k => panic!("{id}: {k:?}"),
    }
}

fn refused(s: &mut Session, p: Value, why: &str) {
    let before = s.project.clone();
    let undo = s.history.undo.len();
    let err = s.execute("mixer.setDucking", p.clone()).expect_err(&format!("{p} must be refused"));
    assert!(err.to_string().contains(why), "{p}: `{err}` should say `{why}`");
    assert_eq!(*s.project, *before, "{p}: the project is unchanged");
    assert_eq!(s.history.undo.len(), undo, "{p}: no undo step");
}

#[test]
fn set_ducking_creates_edits_and_reports() {
    let mut s = demo();
    let a1_id = a1(&s).id;
    // nothing to listen to yet: allowed, on, and reported as not active
    let r = s.execute("mixer.setDucking", json!({"strip": "A2"})).unwrap();
    assert_eq!((r["created"].as_bool(), r["on"].as_bool(), r["active"].as_bool()), (Some(true), Some(true), Some(false)));
    assert_eq!(r["note"], "no track to listen to");
    assert_eq!(r["listen"], json!([]));
    let slot = r["slot"].as_u64().unwrap();
    // the second call edits the same effect; values out of range come back clamped to the effect's range
    let r = s
        .execute(
            "mixer.setDucking",
            json!({"strip": "A2", "listen": ["A1"], "amountDb": 99.0, "thresholdDb": -30.0, "attackMs": 1.0, "holdMs": 400.0, "releaseMs": 1e9}),
        )
        .unwrap();
    assert_eq!((r["created"].as_bool(), r["slot"].as_u64(), r["active"].as_bool()), (Some(false), Some(slot), Some(true)));
    assert!(r.get("note").is_none(), "active: no note");
    assert_eq!(r["listen"], json!(["A1"]));
    assert_eq!(r["amountDb"].as_f64(), Some(duck_range("amount").1));
    assert_eq!(r["attackMs"].as_f64(), Some(duck_range("attack").0));
    assert_eq!(r["releaseMs"].as_f64(), Some(duck_range("release").1));
    assert_eq!((r["thresholdDb"].as_f64(), r["holdMs"].as_f64()), (Some(-30.0), Some(400.0)));
    let seq = s.active_sequence().unwrap();
    assert_eq!(seq.audio_tracks[1].effects.iter().filter(|e| e.effect == "ducking").count(), 1, "one Ducking on the strip");
    assert_eq!(filmcraft_project::mixer::ducking_listen(duck_of(&s, 1).unwrap()), vec![a1_id]);
    // mixer.inspect shows the same, and null on a strip without one
    let inspect = |s: &mut Session| s.execute("mixer.inspect", json!({})).unwrap();
    let ins = inspect(&mut s);
    let mut want = r.clone();
    want.as_object_mut().unwrap().remove("created");
    assert_eq!(ins["strips"][1]["ducking"], want);
    assert!(ins["strips"][0]["ducking"].is_null());
    assert_eq!(ins["strips"][1]["inserts"][slot as usize]["params"]["listen"], json!(a1_id.0.to_string()), "the list shows as text");
    // a wild value stored by mixer.setInsert is shown as the value in use
    s.execute("mixer.setInsert", json!({"strip": "A2", "slot": slot, "params": {"attack": 1e12}})).unwrap();
    assert_eq!(inspect(&mut s)["strips"][1]["ducking"]["attackMs"].as_f64(), Some(duck_range("attack").1));
    // off: not active, and no note (nothing is wrong)
    let r = s.execute("mixer.setDucking", json!({"strip": "A2", "on": false})).unwrap();
    assert_eq!((r["on"].as_bool(), r["active"].as_bool()), (Some(false), Some(false)));
    assert!(r.get("note").is_none());
    assert!(!duck_of(&s, 1).unwrap().enabled, "off is the slot's bypass");
    // a muted listened track: on but not active
    s.execute("mixer.setDucking", json!({"strip": "A2", "on": true})).unwrap();
    s.execute("mixer.setStrip", json!({"strip": "A1", "muted": true})).unwrap();
    let r = inspect(&mut s)["strips"][1]["ducking"].clone();
    assert_eq!((r["active"].as_bool(), r["note"].as_str()), (Some(false), Some("no track to listen to")));
    // Mute keyed off on that track, which reads its automation: the mixer hears it, so active; a live Mute held on
    // silences it throughout: not active
    s.execute("mixer.setKeyframe", json!({"strip": "A1", "lane": "mute", "value": 0.0})).unwrap();
    assert_eq!(inspect(&mut s)["strips"][1]["ducking"]["active"].as_bool(), Some(true), "Mute automation decides, as in the mixer");
    s.execute("mixer.touch", json!({"strip": "A1", "lane": "mute", "value": 1.0})).unwrap();
    assert_eq!(inspect(&mut s)["strips"][1]["ducking"]["active"].as_bool(), Some(false), "a live Mute held on");
    s.execute("mixer.release", json!({"strip": "A1", "lane": "mute", "cancel": true})).unwrap();
    // an empty list is allowed (the slot menu makes it by unchecking the last track)
    let r = s.execute("mixer.setDucking", json!({"strip": "A2", "listen": []})).unwrap();
    assert_eq!(r["listen"], json!([]));
    assert!(filmcraft_project::mixer::ducking_listen(duck_of(&s, 1).unwrap()).is_empty());
}

/// The Ducking commands and the Listen To menu address the Ducking of a strip: a strip has one.
#[test]
fn a_strip_takes_one_ducking() {
    let mut s = demo();
    s.execute("mixer.addInsert", json!({"strip": "A2", "effect": filmcraft_project::mixer::DUCKING_EFFECT})).unwrap();
    let e = s.execute("mixer.addInsert", json!({"strip": "A2", "effect": filmcraft_project::mixer::DUCKING_EFFECT})).unwrap_err().to_string();
    assert!(e.contains("already"), "{e}");
    let ducking =
        |s: &Session| s.active_sequence().unwrap().audio_tracks[1].effects.iter().filter(|e| e.effect == filmcraft_project::mixer::DUCKING_EFFECT).count();
    assert_eq!(ducking(&s), 1);
    // another strip still takes its own
    s.execute("mixer.addInsert", json!({"strip": "A1", "effect": filmcraft_project::mixer::DUCKING_EFFECT})).unwrap();
}

#[test]
fn set_ducking_refusals() {
    let mut s = demo();
    s.execute("mixer.addSubmix", json!({})).unwrap();
    refused(&mut s, json!({"strip": "A2", "listen": ["A2"]}), "itself");
    for not_audio in [json!("S1"), json!("Mix"), json!("A9"), json!(987_654_321u64), json!(true)] {
        refused(&mut s, json!({"strip": "A2", "listen": [not_audio]}), "audio track");
    }
    refused(&mut s, json!({"strip": "A2", "listen": "A1"}), "list");
    refused(&mut s, json!({"strip": "A2", "listen": vec!["A1"; 17]}), "16");
    for key in ["amountDb", "thresholdDb", "attackMs", "holdMs", "releaseMs"] {
        refused(&mut s, json!({"strip": "A2", key: "loud"}), key);
    }
    refused(&mut s, json!({"strip": "A2", "on": "yes"}), "`on`");
    refused(&mut s, json!({"strip": "A9"}), "no strip");
    // no free effect slot
    for _ in 0..filmcraft_project::mixer::MAX_INSERTS {
        s.execute("mixer.addInsert", json!({"strip": "A3", "effect": "amplify"})).unwrap();
    }
    refused(&mut s, json!({"strip": "A3", "listen": ["A1"]}), "slot");
    // the same checks hold when the strip already has one: nothing changes
    s.execute("mixer.setDucking", json!({"strip": "A2", "listen": ["A1"], "amountDb": 20.0})).unwrap();
    refused(&mut s, json!({"strip": "A2", "listen": ["A1"], "amountDb": 6.0, "holdMs": "long"}), "holdMs");
    assert_eq!(duck_of(&s, 1).unwrap().param("amount").unwrap().value, ParamValue::Float(20.0));
}

/// "-12 dB" is the natural way to ask for a cut; clamped into the range it became 0 dB, an "ok" that ducked nothing.
#[test]
fn set_ducking_refuses_a_negative_amount() {
    let mut s = demo();
    let (min, max) = duck_range("amount");
    let range = format!("{min} to {max}");
    // on a strip without Ducking: nothing is added
    refused(&mut s, json!({"strip": "A2", "listen": ["A1"], "amountDb": -12.0}), &range);
    assert!(duck_of(&s, 1).is_none());
    // on a strip with one: its amount stays
    s.execute("mixer.setDucking", json!({"strip": "A2", "listen": ["A1"], "amountDb": 20.0})).unwrap();
    refused(&mut s, json!({"strip": "A2", "amountDb": -12.0}), &range);
    // a positive amount still ducks
    let r = s.execute("mixer.setDucking", json!({"strip": "A2", "amountDb": 12.0})).unwrap();
    assert!(r["amountDb"].as_f64().unwrap() > min, "{r}");
}

#[test]
fn ducking_is_one_undo_step_and_remove_takes_it_away() {
    let mut s = demo();
    let a1_id = a1(&s).id;
    let n = s.active_sequence().unwrap().audio_tracks[1].effects.len();
    let undo = s.history.undo.len();
    s.execute("mixer.setDucking", json!({"strip": "A2", "listen": ["A1"], "amountDb": 20.0})).unwrap();
    assert_eq!(s.history.undo.len(), undo + 1, "added with its settings in one step");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(duck_of(&s, 1).is_none());
    assert_eq!(s.active_sequence().unwrap().audio_tracks[1].effects.len(), n);
    s.execute("edit.redo", json!({})).unwrap();
    let e = duck_of(&s, 1).unwrap();
    assert_eq!((filmcraft_project::mixer::ducking_listen(e), e.param("amount").unwrap().value.clone()), (vec![a1_id], ParamValue::Float(20.0)));
    let r = s.execute("mixer.removeDucking", json!({"strip": "A2"})).unwrap();
    assert_eq!(r["slot"].as_u64(), Some(n as u64));
    assert!(duck_of(&s, 1).is_none());
    let err = s.execute("mixer.removeDucking", json!({"strip": "A2"})).unwrap_err();
    assert!(err.to_string().contains("no ducking on this strip"), "{err}");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(duck_of(&s, 1).is_some(), "removing is undone");
}

#[test]
fn set_insert_cannot_wipe_the_listen_list() {
    let mut s = demo();
    let a1_id = a1(&s).id;
    let slot = s.execute("mixer.setDucking", json!({"strip": "A2", "listen": ["A1"]})).unwrap()["slot"].as_u64().unwrap();
    for wild in [json!(12), json!("1,2")] {
        let err = s.execute("mixer.setInsert", json!({"strip": "A2", "slot": slot, "params": {"listen": wild}})).unwrap_err();
        assert!(err.to_string().contains("mixer.setDucking"), "{err}");
        assert_eq!(filmcraft_project::mixer::ducking_listen(duck_of(&s, 1).unwrap()), vec![a1_id], "{wild}: the list is kept");
    }
    s.execute("mixer.setInsert", json!({"strip": "A2", "slot": slot, "params": {"amount": 18.0}})).unwrap();
    assert_eq!(duck_of(&s, 1).unwrap().param("amount").unwrap().value, ParamValue::Float(18.0), "numbers still go through");
}

/// The level of the music (A2, soloed) in a window of the mix, from `from` seconds for one second.
fn music_rms(s: &Session, from: f64) -> f64 {
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let b = filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), (from * 48_000.0) as i64, 48_000, &provider);
    let sq: f64 = b.channels[0].iter().map(|x| (*x as f64) * (*x as f64)).sum();
    (sq / b.frames() as f64).sqrt()
}

#[test]
fn the_dip_follows_a_clip_moved_by_command() {
    let mut s = demo();
    // A1 keeps only its first clip (0 s … 5 s); A2 is the music, soloed so only it is heard (solo does not change
    // what Ducking hears)
    let a1_items: Vec<u64> = a1(&s).items.iter().map(|i| i.id.0).collect();
    s.execute("timeline.delete", json!({"clips": a1_items[1..].to_vec()})).unwrap();
    assert_eq!(a1(&s).items.len(), 1);
    let voice = a1_items[0];
    s.execute("mixer.setStrip", json!({"strip": "A2", "solo": true})).unwrap();
    let (under, gap) = (music_rms(&s, 2.0), music_rms(&s, 16.0));
    assert!(under > 0.0 && gap > 0.0, "the music sounds in both places");
    s.execute("mixer.setDucking", json!({"strip": "A2", "listen": ["A1"], "amountDb": 12.0})).unwrap();
    let (under_d, gap_d) = (music_rms(&s, 2.0), music_rms(&s, 16.0));
    let db = |a: f64, b: f64| 20.0 * (a / b).log10();
    assert!((db(under, under_d) - 12.0).abs() < 0.5, "{} dB down under the voice", db(under, under_d));
    assert!(db(gap, gap_d).abs() < 0.01, "untouched in the gap ({} dB)", db(gap, gap_d));
    // move the voice clip into the gap by command: the dip goes with it, with no other command
    s.execute("timeline.move", json!({"moves": [{"clip": voice, "track": "A1", "time": sec(15.0)}], "linked": false})).unwrap();
    assert_eq!(a1(&s).items[0].start, Tick(sec(15.0)));
    let (old, new) = (music_rms(&s, 2.0), music_rms(&s, 16.0));
    assert!(db(under, old).abs() < 0.01, "the old place is at full level ({} dB)", db(under, old));
    assert!((db(gap, new) - 12.0).abs() < 0.5, "{} dB down at the new place", db(gap, new));
}

/// Ducking's settings take no automation: moved in a Write pass, Attack keeps its new value when the pass stops (as
/// outside a pass) and no keyframes are written; `mixer.setKeyframe` refuses it.
#[test]
fn a_write_pass_keeps_a_fixed_setting_as_its_value() {
    let mut s = demo();
    let slot = s.execute("mixer.setDucking", json!({"strip": "A2", "listen": ["A1"]})).unwrap()["slot"].as_u64().unwrap();
    let lane = format!("fx.{slot}.attack");
    let attack = |s: &Session| duck_of(s, 1).unwrap().param("attack").unwrap().clone();
    let before = attack(&s).value.as_f64().unwrap();
    let moved = duck_range("attack").1;
    assert!(moved > before, "the premise: the move changes it");
    set_mode(&mut s, "A2", "Write");
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    for t in [1.0, 1.5] {
        s.execute("mixer.touch", json!({"strip": "A2", "lane": lane, "value": moved, "time": sec(t)})).unwrap();
    }
    s.execute("mixer.release", json!({"strip": "A2", "lane": lane, "time": sec(2.0)})).unwrap();
    s.execute("mixer.recordStop", json!({"time": sec(3.0)})).unwrap();
    assert!(attack(&s).keyframes.is_empty(), "no automation written");
    assert_eq!(attack(&s).value.as_f64(), Some(moved), "the new value is kept");
    assert!(s.execute("mixer.setKeyframe", json!({"strip": "A2", "lane": lane, "value": before})).is_err(), "no keyframes by command");
    assert!(s.execute("mixer.writeAutomation", json!({"strip": "A2", "lane": lane, "points": [[0, before], [sec(1.0), before]]})).is_err());
    assert!(attack(&s).keyframes.is_empty());
}

/// Playback stopped while a fixed setting is still held: the pass ends without it, letting go keeps the new value as the
/// setting's one value, and Escape still takes it back.
#[test]
fn a_fixed_setting_held_when_the_pass_stops_is_kept_on_release() {
    for mode in ["Write", "Latch", "Touch"] {
        for cancel in [false, true] {
            let mut s = demo();
            let slot = s.execute("mixer.setDucking", json!({"strip": "A2", "listen": ["A1"]})).unwrap()["slot"].as_u64().unwrap();
            let lane = format!("fx.{slot}.attack");
            let attack = |s: &Session| duck_of(s, 1).unwrap().param("attack").unwrap().clone();
            let before = attack(&s).value.as_f64().unwrap();
            let moved = duck_range("attack").1;
            assert!(moved > before, "the premise: the move changes it");
            set_mode(&mut s, "A2", mode);
            s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
            s.execute("mixer.touch", json!({"strip": "A2", "lane": lane, "value": moved, "time": sec(1.0)})).unwrap();
            s.execute("mixer.recordStop", json!({"time": sec(2.0)})).unwrap();
            s.execute("mixer.release", json!({"strip": "A2", "lane": lane, "time": sec(2.0), "cancel": cancel})).unwrap();
            let expected = if cancel { before } else { moved };
            assert_eq!(attack(&s).value.as_f64(), Some(expected), "{mode}, cancel {cancel}");
            assert!(attack(&s).keyframes.is_empty(), "no automation written ({mode})");
            assert!(!s.previews.live.is_active(), "nothing stays held after the release ({mode})");
        }
    }
}

/// A pass that starts while a fixed setting is still held (playback stopped and started again during the drag) leaves it
/// held: letting go keeps the new value as the setting's one value, and Escape takes it back.
#[test]
fn a_fixed_setting_held_when_the_next_pass_starts_is_kept_on_release() {
    for cancel in [false, true] {
        let mut s = demo();
        let slot = s.execute("mixer.setDucking", json!({"strip": "A2", "listen": ["A1"]})).unwrap()["slot"].as_u64().unwrap();
        let lane = format!("fx.{slot}.attack");
        let attack = |s: &Session| duck_of(s, 1).unwrap().param("attack").unwrap().clone();
        let before = attack(&s).value.as_f64().unwrap();
        let moved = duck_range("attack").1;
        assert!(moved > before, "the premise: the move changes it");
        set_mode(&mut s, "A2", "Write");
        s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
        s.execute("mixer.touch", json!({"strip": "A2", "lane": lane, "value": moved, "time": sec(1.0)})).unwrap();
        s.execute("mixer.recordStop", json!({"time": sec(2.0)})).unwrap();
        s.execute("mixer.recordStart", json!({"time": sec(2.0)})).unwrap();
        s.execute("mixer.release", json!({"strip": "A2", "lane": lane, "time": sec(3.0), "cancel": cancel})).unwrap();
        assert_eq!(attack(&s).value.as_f64(), Some(if cancel { before } else { moved }), "cancel {cancel}");
        s.execute("mixer.recordStop", json!({"time": sec(4.0)})).unwrap();
        assert_eq!(attack(&s).value.as_f64(), Some(if cancel { before } else { moved }), "cancel {cancel}: the pass changes nothing on it");
        assert!(attack(&s).keyframes.is_empty(), "no automation written");
        assert!(!s.previews.live.is_active(), "nothing stays held");
    }
}

/// Two sequences with a phaser in the first insert of `strip`; the first of them is open.
fn two_sequences_with_a_phaser(strip: &str) -> (Session, ItemId, ItemId) {
    let mut s = demo();
    let first = s.state.active_sequence.unwrap();
    s.execute("file.newSequence", json!({"name": "other", "audio": 2})).unwrap();
    let other = s.state.active_sequence.unwrap();
    assert_ne!(first, other, "the premise: a second sequence");
    for seq in [other, first] {
        s.execute("sequence.open", json!({"item": seq.0})).unwrap();
        s.execute("mixer.addInsert", json!({"strip": strip, "effect": "phaser"})).unwrap();
    }
    (s, first, other)
}

/// The phaser's Stages, a setting that takes no automation, on `strip` of `seq`.
fn stages_of(s: &Session, seq: ItemId, strip: &str) -> filmcraft_project::Param {
    let q = s.project.sequence(seq).unwrap();
    q.strip(strip_ref(q, &json!(strip)).unwrap()).unwrap().effects[0].param("stages").unwrap().clone()
}

/// A fixed setting belongs to the sequence it was grabbed in: with another sequence opened before the pass stops, letting
/// go stores it there, on a track and on the Mix, which every sequence has. The sequence now open keeps its own.
#[test]
fn a_fixed_setting_is_stored_in_the_sequence_it_was_grabbed_in() {
    for strip in ["A2", "Mix"] {
        for again in [false, true] {
            for cancel in [false, true] {
                let (mut s, first, other) = two_sequences_with_a_phaser(strip);
                let id = json!(strip_ref(s.active_sequence().unwrap(), &json!(strip)).unwrap().0);
                let stages = |s: &Session, seq: ItemId| stages_of(s, seq, strip);
                let before = stages(&s, first);
                assert_ne!(before.value.as_f64(), Some(8.0), "the premise: the move changes it");
                s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
                s.execute("mixer.touch", json!({"strip": id, "lane": "fx.0.stages", "value": 8.0, "time": sec(1.0)})).unwrap();
                s.execute("sequence.open", json!({"item": other.0})).unwrap();
                s.execute("mixer.recordStop", json!({"time": sec(2.0)})).unwrap();
                assert!(!s.previews.live.is_active(), "{strip}: the sequence now open does not play it");
                if again {
                    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
                }
                let undo = s.history.undo.len();
                s.execute("mixer.release", json!({"strip": id, "lane": "fx.0.stages", "time": sec(2.0), "cancel": cancel})).unwrap();
                let expected = if cancel { before.value.as_f64() } else { Some(8.0) };
                assert_eq!(stages(&s, first).value.as_f64(), expected, "{strip}, cancel {cancel}, another pass {again}");
                assert!(stages(&s, first).keyframes.is_empty(), "{strip}: no automation written");
                assert_eq!(stages(&s, other), before, "{strip}: the other sequence keeps its own");
                assert_eq!(s.history.undo.len(), undo + usize::from(!cancel), "{strip}: one undo step");
            }
        }
    }
}

/// A fixed setting changed while the pass of another sequence still runs goes to the sequence that is open, where the
/// control is, not to the one being recorded: with a drag let go during the pass or after it, and set at once.
#[test]
fn a_fixed_setting_changed_during_the_pass_of_another_sequence_stays_in_the_open_one() {
    for strip in ["Mix", "A2"] {
        for way in ["release", "stop, release", "set"] {
            let (mut s, first, other) = two_sequences_with_a_phaser(strip);
            let before = stages_of(&s, first, strip);
            assert_ne!(stages_of(&s, other, strip).value.as_f64(), Some(8.0), "the premise: the move changes it");
            s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
            s.execute("sequence.open", json!({"item": other.0})).unwrap();
            let control = json!({"strip": strip, "lane": "fx.0.stages", "value": 8.0, "time": sec(1.0)});
            if way == "set" {
                s.execute("mixer.setValue", control).unwrap();
            } else {
                s.execute("mixer.touch", control).unwrap();
                if way == "stop, release" {
                    s.execute("mixer.recordStop", json!({"time": sec(2.0)})).unwrap();
                }
                s.execute("mixer.release", json!({"strip": strip, "lane": "fx.0.stages", "time": sec(2.0)})).unwrap();
            }
            assert_eq!(stages_of(&s, other, strip).value.as_f64(), Some(8.0), "{strip}, {way}: the open sequence has it");
            assert_eq!(stages_of(&s, first, strip), before, "{strip}, {way}: the recorded one keeps its own");
            assert!(!s.previews.live.is_active(), "{strip}, {way}: nothing stays held");
        }
    }
}

/// A drag that goes on after another sequence was opened is still the drag of the sequence it began in, on the Mix, which
/// both have. A touch with `begin` is a new drag, of the sequence that is open.
#[test]
fn a_fixed_setting_dragged_on_after_a_switch_keeps_its_sequence_until_a_new_drag() {
    for stop in [true, false] {
        for begin in [false, true] {
            let (mut s, first, other) = two_sequences_with_a_phaser("Mix");
            let before = [first, other].map(|seq| stages_of(&s, seq, "Mix"));
            let control = |value: f64, begin: bool| json!({"strip": "Mix", "lane": "fx.0.stages", "value": value, "time": sec(1.0), "begin": begin});
            s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
            s.execute("mixer.touch", control(6.0, true)).unwrap();
            s.execute("sequence.open", json!({"item": other.0})).unwrap();
            if stop {
                s.execute("mixer.recordStop", json!({"time": sec(2.0)})).unwrap();
            }
            s.execute("mixer.touch", control(8.0, begin)).unwrap();
            let plays = s.previews.live.is_active();
            s.execute("mixer.release", json!({"strip": "Mix", "lane": "fx.0.stages", "time": sec(2.0)})).unwrap();
            let (changed, kept, was) = if begin { (other, first, &before[0]) } else { (first, other, &before[1]) };
            assert_eq!(stages_of(&s, changed, "Mix").value.as_f64(), Some(8.0), "stopped {stop}, begin {begin}");
            assert_eq!(&stages_of(&s, kept, "Mix"), was, "stopped {stop}, begin {begin}: the other one keeps its own");
            assert_eq!(plays, begin || !stop, "stopped {stop}, begin {begin}: it is heard only while its sequence is open or recorded");
            assert!(!s.previews.live.is_active(), "nothing stays held");
        }
    }
}

/// A setting that takes no automation can carry keyframes from a file or an older build, and the renderer plays them.
/// Setting it by any way leaves one value that plays at every time, in one undo step.
#[test]
fn setting_a_fixed_setting_replaces_its_old_keyframes() {
    for mode in ["Read", "Latch", "Off"] {
        for way in ["setValue", "setValue in a pass", "touch", "touch in a pass", "touch past the pass", "setInsert"] {
            let mut s = demo();
            let a2 = s.active_sequence().unwrap().audio_tracks[1].id;
            let slot = s.execute("mixer.addInsert", json!({"strip": "A2", "effect": "phaser"})).unwrap()["slot"].as_u64().unwrap();
            let lane = format!("fx.{slot}.stages");
            set_mode(&mut s, "A2", mode);
            s.edit_sequence("old keyframes", |q, _, _| {
                let e = q.mix_track_mut(a2).and_then(|tr| tr.effects.get_mut(slot as usize)).ok_or(EngineError::NoSequence)?;
                let p = e.param_mut("stages").ok_or(EngineError::NoSequence)?;
                p.put_keyframe(Tick::ZERO, ParamValue::Float(4.0));
                p.put_keyframe(Tick(sec(5.0)), ParamValue::Float(4.0));
                Ok(())
            })
            .unwrap();
            let stages = |s: &Session| s.active_sequence().unwrap().audio_tracks[1].effects[slot as usize].param("stages").unwrap().clone();
            let undo = s.history.undo.len();
            let value = json!({"strip": "A2", "lane": lane, "value": 8.0, "time": sec(1.0)});
            let release = json!({"strip": "A2", "lane": lane, "time": sec(2.0)});
            let pass = way.contains("pass");
            if pass {
                s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
            }
            if way.starts_with("setValue") {
                s.execute("mixer.setValue", value).unwrap();
            } else if way == "setInsert" {
                s.execute("mixer.setInsert", json!({"strip": "A2", "slot": slot, "params": {"stages": 8.0}})).unwrap();
            } else {
                s.execute("mixer.touch", value).unwrap();
                if way == "touch past the pass" {
                    s.execute("mixer.recordStop", json!({"time": sec(1.5)})).unwrap();
                }
                s.execute("mixer.release", release).unwrap();
            }
            if pass {
                s.execute("mixer.recordStop", json!({"time": sec(3.0)})).unwrap();
            }
            for t in [0.0, 1.0, 7.0] {
                assert_eq!(stages(&s).scalar_at(Tick(sec(t))), 8.0, "{way}, {mode}: at {t} s");
            }
            assert_eq!(s.history.undo.len(), undo + 1, "{way}, {mode}: one undo step");
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(stages(&s).keyframes.len(), 2, "{way}, {mode}: undo brings the keyframes back");
        }
    }
}

/// A fixed setting (`animatable` off) of any track effect takes no automation, not only Ducking's.
#[test]
fn a_fixed_setting_of_any_insert_refuses_keyframes() {
    let mut s = demo();
    let slot = s.execute("mixer.addInsert", json!({"strip": "A2", "effect": "phaser"})).unwrap()["slot"].as_u64().unwrap();
    let mut key = |cmd: &str, param: &str| {
        let lane = format!("fx.{slot}.{param}");
        s.execute(cmd, json!({"strip": "A2", "lane": lane, "time": 0, "value": 4.0, "points": [[0, 4.0], [sec(1.0), 6.0]]}))
    };
    for cmd in ["mixer.setKeyframe", "mixer.writeAutomation"] {
        assert!(key(cmd, "stages").is_err(), "{cmd}: Stages is fixed");
        key(cmd, "rate").unwrap();
    }
    // the Mute effect's switch is the one switch that is automated
    let slot = s.execute("mixer.addInsert", json!({"strip": "A2", "effect": "mute"})).unwrap()["slot"].as_u64().unwrap();
    s.execute("mixer.setKeyframe", json!({"strip": "A2", "lane": format!("fx.{slot}.mute"), "time": 0, "value": 1.0})).unwrap();
}

/// `mixer.inspect` reports the Ducking numbers that play, also for a file with keyframes on them.
#[test]
fn a_keyed_ducking_amount_plays_the_value_inspect_reports() {
    let mut s = demo();
    s.execute("mixer.setStrip", json!({"strip": "A2", "solo": true})).unwrap();
    let plain = music_rms(&s, 2.0);
    let slot = s.execute("mixer.setDucking", json!({"strip": "A2", "listen": ["A1"], "amountDb": 20.0})).unwrap()["slot"].as_u64().unwrap();
    let a2 = s.active_sequence().unwrap().audio_tracks[1].id;
    s.edit_sequence("keyframes from a file", |q, _, _| {
        let e = q.mix_track_mut(a2).and_then(|tr| tr.effects.get_mut(slot as usize)).ok_or(EngineError::NoSequence)?;
        e.param_mut("amount").ok_or(EngineError::NoSequence)?.put_keyframe(Tick::ZERO, ParamValue::Float(0.0));
        Ok(())
    })
    .unwrap();
    let shown = s.execute("mixer.inspect", json!({})).unwrap()["strips"][1]["ducking"]["amountDb"].as_f64().unwrap();
    let played = 20.0 * (plain / music_rms(&s, 2.0)).log10();
    assert_eq!(shown, 20.0);
    assert!((played - shown).abs() < 0.5, "{played} dB down, inspect says {shown}");
}
