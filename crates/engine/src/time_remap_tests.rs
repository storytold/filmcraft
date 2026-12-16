//! Time Remapping (#510, #1491, #1709): the clip's Speed in Effect Controls changes how the picture
//! plays, static or keyframed, through the same commands the panels, the control channel and MCP
//! use. Its linked sound follows when Remap Audio is turned on.

use filmcraft_project::{ClipId, TrackItem};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use serde_json::json;

use crate::Session;

const S: i64 = TICKS_PER_SECOND;

/// One 96-frame clip with linked sound at the start of a new sequence, then a second clip on V1
/// far enough away not to get in the way: (picture, sound).
fn one_clip(s: &mut Session) -> (ClipId, ClipId) {
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Remap", "video": 1, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    s.execute("timeline.place", json!({"item": item.0, "frame": 0, "sourceIn": rate.tick_of(24).0, "duration": rate.tick_of(96).0})).unwrap();
    let q = s.active_sequence().unwrap();
    (q.video_tracks[0].items[0].id, q.audio_tracks[0].items[0].id)
}

fn clip(s: &Session, c: ClipId) -> TrackItem {
    s.active_sequence().unwrap().find_item(c).unwrap().1.clone()
}

fn set_speed(s: &mut Session, c: ClipId, value: f64, at: Option<i64>) -> serde_json::Value {
    let mut p = json!({"clip": c.0, "effect": "time_remap", "param": "speed", "value": value});
    if let Some(t) = at {
        p["time"] = json!(t);
        p["keyframe"] = json!(true);
    }
    s.execute("effects.setParam", p).unwrap()
}

fn remap_audio(s: &mut Session, c: ClipId, on: bool) {
    s.execute("effects.setParam", json!({"clip": c.0, "effect": "time_remap", "param": "audio", "value": on})).unwrap();
}

/// Save the project to a file and open it again.
fn save_and_reopen(s: &mut Session, name: &str) {
    let path = crate::media_test_util::tmp_dir("remap-reopen").join(name);
    let path = path.to_string_lossy();
    let seq = s.state.active_sequence;
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    s.execute("file.open", json!({"path": path})).unwrap();
    // (the project opens on its first sequence)
    s.state.active_sequence = seq;
}

fn static_speed(it: &TrackItem) -> f64 {
    it.effect("time_remap").unwrap().param("speed").unwrap().value.as_f64().unwrap()
}

#[test]
fn a_static_speed_plays_the_picture_faster() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    remap_audio(&mut s, v, true);
    let (before, sound) = (clip(&s, v), clip(&s, a));
    set_speed(&mut s, v, 400.0, None);
    let it = clip(&s, v);
    // the same media in a quarter of the time
    assert_eq!(it.speed, 4.0);
    assert_eq!(it.source_out(), before.source_out());
    assert_eq!(it.duration, Tick(before.duration.0 / 4));
    assert_eq!(it.source_time_at(it.start + Tick(S / 2)), before.source_in + Tick(2 * S));
    assert_eq!(static_speed(&it), 400.0);
    // the sound plays at the same speed, in step
    let snd = clip(&s, a);
    assert_eq!((snd.speed, snd.duration, snd.source_out()), (4.0, it.duration, sound.source_out()));
    s.undo();
    assert_eq!(clip(&s, v), before);
    assert_eq!(clip(&s, a), sound);
}

#[test]
fn speed_duration_shows_up_as_the_static_speed() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
    s.execute("clip.speedDuration", json!({"speed": 50})).unwrap();
    assert_eq!(static_speed(&clip(&s, v)), 50.0);
    // and a static value set afterwards starts from there: 200 % plays it four times as fast
    let slow = clip(&s, v);
    set_speed(&mut s, v, 200.0, None);
    assert_eq!(clip(&s, v).duration, Tick(slow.duration.0 / 4));
}

#[test]
fn keyframes_ramp_the_speed() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    remap_audio(&mut s, v, true);
    let (before, sound) = (clip(&s, v), clip(&s, a));
    // 100 % up to one second into the clip, rising to 400 % at two seconds
    set_speed(&mut s, v, 100.0, Some(S));
    set_speed(&mut s, v, 400.0, Some(2 * S));
    let it = clip(&s, v);
    assert!(it.is_remapped());
    // the clip keeps its media and gets shorter
    assert!((it.source_out() - before.source_out()).0.abs() <= 1);
    assert!(it.duration < before.duration && it.duration > Tick(before.duration.0 / 4), "{:?}", it.duration);
    // normal speed in its first second, faster after the ramp
    assert_eq!(it.source_time_at(Tick(S / 2)), before.source_in + Tick(S / 2));
    let step = |t: i64| (it.source_time_at(Tick(t + S / 10)) - it.source_time_at(Tick(t))).0 as f64 / (S / 10) as f64;
    assert!((step(S / 4) - 1.0).abs() < 1e-3);
    assert!(step(it.duration.0 - S / 5) > 3.9);
    // the sound follows the ramp sample for sample
    let snd = clip(&s, a);
    assert!(snd.is_remapped());
    assert_eq!((snd.start, snd.duration), (it.start, it.duration));
    for i in 0..40 {
        let t = Tick(i * it.duration.0 / 40);
        assert_eq!(snd.source_time_at(t), it.source_time_at(t));
    }
    // Speed/Duration can't set a constant speed over the keyframes
    s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
    assert!(s.execute("clip.speedDuration", json!({"speed": 50})).is_err());
    // but OK on the speed it shows (the average, to two decimals) sets the Time Interpolation alone
    let shown = (it.speed * 10_000.0).round() / 100.0;
    s.execute("clip.speedDuration", json!({"speed": shown, "interpolation": "frameBlending"})).unwrap();
    let blended = clip(&s, v);
    assert_eq!(blended.time_interpolation, filmcraft_project::TimeInterpolation::FrameBlending);
    assert_eq!((blended.duration, blended.effect("time_remap")), (it.duration, it.effect("time_remap")));
    s.undo();
    // one undo step per keyframe
    s.undo();
    s.undo();
    assert_eq!(clip(&s, v), before);
    assert_eq!(clip(&s, a), sound);
}

#[test]
fn a_new_ramp_is_picture_only_until_remap_audio_is_turned_on() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    let sound = clip(&s, a);
    set_speed(&mut s, v, 100.0, Some(0));
    set_speed(&mut s, v, 400.0, Some(S));
    assert!(clip(&s, v).is_remapped());
    assert_eq!(clip(&s, a), sound);
    // turned on, the sound picks up the ramp
    remap_audio(&mut s, v, true);
    let (it, snd) = (clip(&s, v), clip(&s, a));
    assert!(snd.is_remapped());
    assert_eq!(snd.duration, it.duration);
    // a razor cut through both keeps them in step
    s.execute("sequence.addEdit", json!({"time": it.duration.0 / 2})).unwrap();
    let q = s.active_sequence().unwrap();
    for (pv, pa) in q.video_tracks[0].items.iter().zip(&q.audio_tracks[0].items) {
        assert_eq!((pv.start, pv.duration, pv.source_in), (pa.start, pa.duration, pa.source_in));
    }
}

/// The editor's Remap Audio choice, and the timing it gave the picture and the sound, survive a
/// save: on stays on, off stays off.
#[test]
fn the_remap_audio_choice_survives_save_and_reopen() {
    for on in [true, false] {
        let mut s = Session::default();
        let (v, a) = one_clip(&mut s);
        remap_audio(&mut s, v, true);
        set_speed(&mut s, v, 100.0, Some(0));
        set_speed(&mut s, v, 400.0, Some(S));
        remap_audio(&mut s, v, on);
        let (pic, snd) = (clip(&s, v), clip(&s, a));
        assert_eq!((pic.remaps_audio(), snd.is_remapped()), (on, on));
        save_and_reopen(&mut s, &format!("audio-{on}.fcproj"));
        assert_eq!((clip(&s, v), clip(&s, a)), (pic, snd), "Remap Audio {on}");
        // and later edits keep following it
        set_speed(&mut s, v, 200.0, Some(S));
        assert_eq!(clip(&s, a).duration == clip(&s, v).duration, on);
    }
}

/// Turning Remap Audio off after a static speed left the sound at the picture's speed.
#[test]
fn a_static_speeds_sound_returns_to_normal_speed() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    let sound = clip(&s, a);
    remap_audio(&mut s, v, true);
    set_speed(&mut s, v, 200.0, None);
    let synced = clip(&s, a);
    assert_eq!(synced.speed, 2.0);
    remap_audio(&mut s, v, false);
    assert_eq!(clip(&s, a), sound);
    assert_eq!(clip(&s, v).speed, 2.0, "the picture keeps its speed");
    s.undo();
    assert_eq!(clip(&s, a), synced);
    // Remove Attributes resets Remap Audio along with the speed
    s.execute("edit.removeAttributes", json!({"clips": [v.0], "motion": false, "opacity": false, "effects": false})).unwrap();
    assert_eq!(clip(&s, v).speed, 1.0);
    assert_eq!(clip(&s, a), sound);
}

#[test]
fn the_stopwatch_turns_a_ramp_on_and_off() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
    s.execute("clip.speedDuration", json!({"speed": 200})).unwrap();
    let constant = clip(&s, v);
    s.execute("playhead.set", json!({"seconds": 0.5})).unwrap();
    s.execute("effects.toggleAnimation", json!({"clip": v.0, "effect": "time_remap", "param": "speed"})).unwrap();
    // one keyframe at the clip's speed: the same timing
    let on = clip(&s, v);
    assert!(on.is_remapped());
    assert_eq!((on.start, on.duration, on.source_in), (constant.start, constant.duration, constant.source_in));
    set_speed(&mut s, v, 100.0, Some(S));
    assert!(clip(&s, v).duration > constant.duration);
    // off: the clip plays at the speed it had at the playhead (200 %) and shows its media again
    s.execute("effects.toggleAnimation", json!({"clip": v.0, "effect": "time_remap", "param": "speed"})).unwrap();
    let off = clip(&s, v);
    assert!(!off.is_remapped());
    assert_eq!(off.speed, 2.0);
    assert!((off.source_out() - constant.source_out()).0.abs() <= 1);
}

#[test]
fn remove_attributes_resets_the_speed() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    let before = clip(&s, v);
    set_speed(&mut s, v, 100.0, Some(0));
    set_speed(&mut s, v, 300.0, Some(S));
    s.execute("edit.removeAttributes", json!({"clips": [v.0], "motion": false, "opacity": false, "effects": false})).unwrap();
    let it = clip(&s, v);
    assert!(!it.is_remapped());
    assert_eq!((it.speed, it.duration, it.source_in), (1.0, before.duration, before.source_in));
}

#[test]
fn a_razor_cut_keeps_every_frame_of_a_ramp() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    set_speed(&mut s, v, 50.0, Some(0));
    set_speed(&mut s, v, 300.0, Some(2 * S));
    let whole = clip(&s, v);
    let shows = |s: &Session, t: Tick| {
        let q = s.active_sequence().unwrap();
        q.video_tracks[0].items.iter().find(|i| i.start <= t && t < i.end()).map(|i| i.source_time_at(t)).unwrap()
    };
    let probes: Vec<Tick> = (0..48).map(|i| Tick(i * whole.duration.0 / 48)).collect();
    let want: Vec<Tick> = probes.iter().map(|t| shows(&s, *t)).collect();
    s.execute("sequence.addEdit", json!({"time": whole.duration.0 / 3})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), 2);
    for (t, w) in probes.iter().zip(&want) {
        assert!((shows(&s, *t) - *w).0.abs() <= 2, "{t:?}");
    }
}

#[test]
fn hostile_speeds_stay_in_range() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    for value in [0.0, -250.0, 10_000.0, -10_000.0, 5e-324] {
        set_speed(&mut s, v, value, None);
        let it = clip(&s, v);
        assert!(it.speed >= 0.01 && it.speed <= 100.0, "{value}: {}", it.speed);
        assert!(it.duration > Tick::ZERO);
        set_speed(&mut s, v, value, Some(S));
        assert!(clip(&s, v).duration > Tick::ZERO);
        s.undo();
        s.undo();
    }
    // a speed outside the parameter's range is refused, but a project file can hold any number
    let seq = s.state.active_sequence.unwrap();
    for value in [1e300, -1e300, f64::MAX, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        for keyframed in [false, true] {
            let p = json!({"clip": v.0, "effect": "time_remap", "param": "speed", "value": value, "keyframe": keyframed});
            assert!(s.execute("effects.setParam", p).is_err(), "{value}");
            let mut project = (*s.project).clone();
            let it = project.sequence_mut(seq).unwrap().find_item_mut(v).unwrap().1;
            let at = it.source_in + Tick(S);
            let speed = it.effect_mut("time_remap").unwrap().param_mut("speed").unwrap();
            if keyframed {
                speed.put_keyframe(at, filmcraft_project::ParamValue::Float(value));
            } else {
                speed.value = filmcraft_project::ParamValue::Float(value);
            }
            crate::follow_time_remapping(Some(&s.project), &mut project);
            let it = project.sequence(seq).unwrap().find_item(v).unwrap().1;
            assert!(it.speed >= 0.01 && it.speed <= 100.0, "{value} keyframed {keyframed}: {}", it.speed);
            assert!(it.duration > Tick::ZERO, "{value} keyframed {keyframed}: {:?}", it.duration);
        }
    }
}

/// Dragging the Speed value with the stopwatch on wrote a new keyframe on every step of the drag:
/// each step retimes the clip, so the media under the playhead moved. A drag edits one keyframe.
#[test]
fn dragging_the_speed_edits_one_keyframe() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    set_speed(&mut s, v, 100.0, Some(0));
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    // as Effect Controls sends it: the effect by index, every step merged, the first one beginning
    let idx = clip(&s, v).effects.iter().position(|e| e.effect == "time_remap").unwrap();
    let undo = s.history.undo.len();
    for (i, value) in [90.0, 70.0, 50.0, 30.0, 12.0, 6.0].into_iter().enumerate() {
        s.execute("effects.setParam", json!({"clip": v.0, "effect": idx, "param": "speed", "value": value, "merge": true, "begin": i == 0})).unwrap();
    }
    let it = clip(&s, v);
    let keys = &it.effect("time_remap").unwrap().param("speed").unwrap().keyframes;
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert_eq!(keys[1].value, filmcraft_project::ParamValue::Float(6.0));
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    // the playhead followed the keyframe: it is on it (within half a frame)
    let frame = s.sequence_rate().frame_duration();
    let p = it.effect("time_remap").unwrap().param("speed").unwrap();
    assert_eq!(it.keyframe_near(p, it.source_time_at(s.playhead()), frame), Some(keys[1].time), "playhead {:?}", s.playhead());
    // a new drag at a new place adds its own keyframe
    s.execute("playhead.set", json!({"seconds": 0.25})).unwrap();
    for (i, value) in [95.0, 80.0].into_iter().enumerate() {
        s.execute("effects.setParam", json!({"clip": v.0, "effect": idx, "param": "speed", "value": value, "merge": true, "begin": i == 0})).unwrap();
    }
    assert_eq!(clip(&s, v).effect("time_remap").unwrap().param("speed").unwrap().keyframes.len(), 3);
}

/// The session's project with the Time Remapping on `v` as it was saved before Time Remapping
/// played (no Remap Audio parameter), with `edit` applied to its Speed.
fn as_saved_before_playback(s: &Session, v: ClipId, edit: impl FnOnce(&mut filmcraft_project::Param)) -> filmcraft_project::Project {
    let mut p = (*s.project).clone();
    let seq = s.state.active_sequence.unwrap();
    let it = p.sequence_mut(seq).unwrap().find_item_mut(v).unwrap().1;
    let tr = it.effect_mut("time_remap").unwrap();
    tr.params.remove("audio");
    edit(tr.param_mut("speed").unwrap());
    p
}

/// Write [`as_saved_before_playback`] to a file and open it.
fn reopen_as_saved_before_playback(s: &mut Session, v: ClipId, edit: impl FnOnce(&mut filmcraft_project::Param)) {
    let p = as_saved_before_playback(s, v, edit);
    let seq = s.state.active_sequence;
    let path = crate::media_test_util::tmp_dir("remap-old").join("old.fcproj");
    std::fs::write(&path, filmcraft_format::encode(&p, false)).unwrap();
    s.execute("file.open", json!({"path": path.to_string_lossy(), "force": true})).unwrap();
    // (the project opens on its first sequence)
    s.state.active_sequence = seq;
}

/// A Speed changed before Time Remapping played (#510: the field was there but did nothing) must
/// not change the clip when the project opens: it plays as it did, and the field shows its speed.
#[test]
fn a_static_speed_saved_before_playback_leaves_the_clip_as_it_was() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    let (pic, snd) = (clip(&s, v), clip(&s, a));
    reopen_as_saved_before_playback(&mut s, v, |p| p.value = filmcraft_project::ParamValue::Float(400.0));
    let (it, au) = (clip(&s, v), clip(&s, a));
    assert_eq!((it.speed, it.duration, it.source_in, it.source_out()), (pic.speed, pic.duration, pic.source_in, pic.source_out()));
    assert_eq!(static_speed(&it), 100.0);
    assert_eq!((au.speed, au.duration), (snd.speed, snd.duration));
    // and again after saving it in this version
    save_and_reopen(&mut s, "static.fcproj");
    assert_eq!((clip(&s, v), clip(&s, a)), (it, au));
}

/// Speed keyframes saved before Time Remapping played never changed the clip: they are kept but
/// switched off, so the project opens as it played, and turning the effect on applies them.
#[test]
fn keyframes_saved_before_playback_are_kept_switched_off() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    let (pic, snd) = (clip(&s, v), clip(&s, a));
    reopen_as_saved_before_playback(&mut s, v, |p| {
        p.put_keyframe(Tick(S), filmcraft_project::ParamValue::Float(100.0));
        p.put_keyframe(Tick(2 * S), filmcraft_project::ParamValue::Float(400.0));
    });
    let (it, au) = (clip(&s, v), clip(&s, a));
    assert!(!it.is_remapped());
    assert_eq!((it.speed, it.duration, it.source_in, it.source_out()), (pic.speed, pic.duration, pic.source_in, pic.source_out()));
    assert_eq!((au.speed, au.duration), (snd.speed, snd.duration));
    let tr = it.effect("time_remap").unwrap();
    assert!(!tr.enabled);
    assert_eq!(tr.param("speed").unwrap().keyframes.len(), 2, "the keyframes are kept");
    assert!(!it.remaps_audio());
    // saving it in this version, opening it again and editing around it change nothing
    save_and_reopen(&mut s, "ramp.fcproj");
    assert_eq!((clip(&s, v), clip(&s, a)), (it.clone(), au.clone()));
    s.execute("effects.setParam", json!({"clip": v.0, "effect": "opacity", "param": "opacity", "value": 50.0})).unwrap();
    assert_eq!((clip(&s, v).duration, clip(&s, v).source_out()), (pic.duration, pic.source_out()));
    // turned on, the ramp plays: the clip keeps its media and gets shorter, picture only
    let idx = it.effects.iter().position(|e| e.effect == "time_remap").unwrap();
    s.execute("effects.toggleEnabled", json!({"clip": v.0, "index": idx})).unwrap();
    let (on, au) = (clip(&s, v), clip(&s, a));
    assert!(on.is_remapped());
    assert!((on.source_out() - pic.source_out()).0.abs() <= 2);
    assert!(on.duration < pic.duration);
    assert_eq!((au.speed, au.duration), (snd.speed, snd.duration));
    remap_audio(&mut s, v, true);
    assert_eq!(clip(&s, a).duration, on.duration);
}

/// Opening an older project leaves clips without speed keyframes exactly as they were saved, and
/// such a clip takes a new ramp and Remap Audio like any other.
#[test]
fn an_older_clip_opens_unchanged_and_takes_a_new_ramp() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    let old = as_saved_before_playback(&s, v, |_| {});
    let mut opened = old.clone();
    crate::follow_time_remapping(None, &mut opened);
    assert!(opened == old, "opening changed a clip nobody touched");
    reopen_as_saved_before_playback(&mut s, v, |_| {});
    let (pic, snd) = (clip(&s, v), clip(&s, a));
    assert!(pic.effect("time_remap").unwrap().param("audio").is_none());
    set_speed(&mut s, v, 100.0, Some(0));
    set_speed(&mut s, v, 400.0, Some(2 * S));
    let it = clip(&s, v);
    assert!(it.is_remapped(), "the new ramp plays");
    assert!(it.duration < pic.duration);
    assert_eq!(clip(&s, a), snd, "picture only until Remap Audio is turned on");
    remap_audio(&mut s, v, true);
    assert_eq!(clip(&s, a).duration, it.duration);
    // Remap Audio is stored by its first edit on a clip without keyframes too
    reopen_as_saved_before_playback(&mut s, v, |p| p.keyframes.clear());
    remap_audio(&mut s, v, true);
    assert!(clip(&s, v).remaps_audio());
}

/// A project folder saves what changed since it was read. Keyframes switched off as the folder
/// opens count as changed: the next save writes them so, and opening it again finds nothing to do.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_project_folder_saves_the_keyframes_it_switched_off() {
    use filmcraft_format::project_folder::{FolderSnapshot, ROOT, pack};
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    let seq = s.state.active_sequence;
    let old = as_saved_before_playback(&s, v, |p| {
        p.put_keyframe(Tick(S), filmcraft_project::ParamValue::Float(100.0));
        p.put_keyframe(Tick(2 * S), filmcraft_project::ParamValue::Float(400.0));
    });
    let temp = tempfile::tempdir().unwrap();
    let (source, folder) = (temp.path().join("old.fcproj"), temp.path().join("folder"));
    std::fs::write(&source, filmcraft_format::encode(&old, false)).unwrap();
    pack(&source, &folder, filmcraft_format::atomic_write_new).unwrap();
    let open = || {
        let mut s = Session::local_folder_editor();
        s.execute("file.open", json!({"path": folder.join(ROOT)})).unwrap();
        s.state.active_sequence = seq;
        s
    };
    let mut s = open();
    let switched_off = clip(&s, v);
    assert!(!switched_off.effect("time_remap").unwrap().enabled);
    s.execute("effects.setParam", json!({"clip": v.0, "effect": "opacity", "param": "opacity", "value": 50.0})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    let (_, stored) = FolderSnapshot::open(&folder.join(ROOT)).unwrap();
    let it = stored.project.sequence(seq.unwrap()).unwrap().find_item(v).unwrap().1;
    assert_eq!(it.effect("time_remap"), switched_off.effect("time_remap"), "the folder holds what the editor shows");
    let mut reopened = open();
    assert_eq!(clip(&reopened, v).effect("time_remap"), switched_off.effect("time_remap"));
    assert_eq!(reopened.execute("file.save", json!({})).unwrap()["bytes"], 0);
}

/// FCP7 XML: the Time Remap filter's constant speed becomes the clip's speed, as it did before
/// Time Remapping played, so the clip plays at it; the Speed field now shows it.
#[test]
fn an_fcp7_time_remap_imports_as_the_clip_speed() {
    let rate = "<rate><timebase>24</timebase><ntsc>FALSE</ntsc></rate>";
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xmeml>
<xmeml version="5"><sequence id="sequence-1"><name>Remap</name><duration>48</duration>{rate}<media><video><track>
  <clipitem id="clipitem-1"><name>fast</name>{rate}<start>0</start><end>48</end><in>0</in><out>96</out>
    <file id="file-1"><name>fast.mov</name><pathurl>file:///nonexistent/fast.mov</pathurl>{rate}<duration>240</duration><media><video/></media></file>
    <filter><effect><name>Time Remap</name><effectid>timeremap</effectid><effectcategory>motion</effectcategory><effecttype>motion</effecttype><mediatype>video</mediatype>
      <parameter><parameterid>speed</parameterid><name>speed</name><value>200</value></parameter>
    </effect></filter>
  </clipitem>
</track></video></media></sequence></xmeml>"#
    );
    let path = crate::media_test_util::tmp_dir("remap-fcp7").join("remap.xml");
    std::fs::write(&path, xml).unwrap();
    let mut s = Session::default();
    s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
    let q = s.project.sequences().find(|i| i.name == "Remap").and_then(|i| s.project.sequence(i.id)).unwrap();
    let it = &q.video_tracks[0].items[0];
    assert_eq!(it.speed, 2.0);
    assert_eq!(it.duration, FrameRate::FPS_24.tick_of(48));
    assert!(!it.is_remapped());
    assert_eq!(static_speed(it), 200.0);
}
