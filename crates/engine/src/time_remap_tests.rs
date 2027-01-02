//! Time Remapping (#510, #1491, #1709): the clip's Speed in Effect Controls changes how the picture
//! plays, static or keyframed, through the same commands the panels, the control channel and MCP
//! use. Its linked sound follows when Remap Audio is turned on.

use filmcraft_project::{ClipId, Interpolation, Marker, TrackItem, TrackKind};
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
            crate::follow_time_remapping(Some(&s.project), &mut project).unwrap();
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
    crate::follow_time_remapping(None, &mut opened).unwrap();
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

/// The place of effect `name`'s `param` on `it`, and its keyframes' media times.
fn keys_of(it: &TrackItem, name: &str, param: &str) -> (usize, Vec<Tick>) {
    let effect = it.effects.iter().position(|e| e.effect == name).unwrap();
    (effect, it.effects[effect].param(param).unwrap().keyframes.iter().map(|k| k.time).collect())
}

fn move_keys(s: &mut Session, c: ClipId, keys: &[(&str, &str, usize)], delta: i64) -> serde_json::Value {
    let it = clip(s, c);
    let refs: Vec<_> = keys
        .iter()
        .map(|(name, param, i)| {
            let (effect, times) = keys_of(&it, name, param);
            json!({"clip": c.0, "effect": effect, "param": param, "time": times[*i]})
        })
        .collect();
    s.execute("effects.moveKeyframes", json!({"keyframes": refs, "delta": delta})).unwrap()
}

/// Keyframe effect `name`'s `param` at media times counted from the clip's In point.
fn put_keys(s: &mut Session, c: ClipId, name: &str, param: &str, keys: &[(f64, i64)], interp: Interpolation) {
    s.edit_sequence("Keyframes", |q, _, _| {
        let it = q.find_item_mut(c).unwrap().1;
        let start = it.source_in;
        let p = it.effect_mut(name).unwrap().param_mut(param).unwrap();
        for (value, at) in keys {
            p.put_keyframe(start + Tick(*at), filmcraft_project::ParamValue::Float(*value));
        }
        for k in &mut p.keyframes {
            k.interp = interp;
        }
        Ok(())
    })
    .unwrap();
}

fn ramp(s: &mut Session, c: ClipId, keys: &[(f64, i64)], interp: Interpolation) {
    put_keys(s, c, "time_remap", "speed", keys, interp);
}

/// A speed keyframe dragged along the timeline changes the curve that places it: it lands where it
/// was dropped, not where the curve before the drag would have put it.
#[test]
fn a_moved_speed_keyframe_lands_where_it_was_dropped() {
    for interp in [Interpolation::Hold, Interpolation::Linear, Interpolation::Bezier] {
        for reverse in [false, true] {
            let mut s = Session::default();
            let (v, _) = one_clip(&mut s);
            if reverse {
                s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
                s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
            }
            ramp(&mut s, v, &[(100.0, 0), (400.0, S), (50.0, 2 * S)], interp);
            let frame = s.sequence_rate().frame_duration();
            for frames in [1, 3, -2, -4, 5] {
                let before = clip(&s, v);
                let at = |it: &TrackItem| it.timeline_time_of(keys_of(it, "time_remap", "speed").1[1]);
                let r = move_keys(&mut s, v, &[("time_remap", "speed", 1)], frames * frame.0);
                assert_eq!(r["delta"], json!(frames * frame.0));
                let after = clip(&s, v);
                let moved = at(&after) - at(&before);
                assert!(
                    (moved - Tick(frames * frame.0)).0.abs() < 1000,
                    "{interp:?} reverse {reverse}: {frames} frames moved it {} frames",
                    moved.0 as f64 / frame.0 as f64
                );
                assert_eq!(r["keyframes"][0]["time"], json!(keys_of(&after, "time_remap", "speed").1[1]), "the reply names the moved key");
                assert!((after.source_out() - before.source_out()).0.abs() <= 100, "the clip keeps its media");
            }
        }
    }
}

/// Speed keys moved together keep their distance, and another effect's key moved with them lands
/// the same distance along, on the new curve.
#[test]
fn keyframes_moved_together_stay_together() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    ramp(&mut s, v, &[(100.0, 0), (300.0, S), (50.0, 2 * S)], Interpolation::Linear);
    put_keys(&mut s, v, "opacity", "opacity", &[(40.0, S + S / 2)], Interpolation::Linear);
    let places = |it: &TrackItem| {
        let speed = keys_of(it, "time_remap", "speed").1;
        [speed[1], speed[2], keys_of(it, "opacity", "opacity").1[0]].map(|t| it.timeline_time_of(t).0)
    };
    let before = places(&clip(&s, v));
    let delta = 2 * s.sequence_rate().frame_duration().0;
    move_keys(&mut s, v, &[("opacity", "opacity", 0), ("time_remap", "speed", 2), ("time_remap", "speed", 1)], delta);
    let after = places(&clip(&s, v));
    for (a, b) in after.iter().zip(before) {
        assert!((a - b - delta).abs() < 1000, "{after:?} {before:?}");
    }
}

/// A speed key dragged as far as it goes stays on the clip's media, and can be dragged back.
#[test]
fn a_speed_keyframe_dragged_to_the_end_can_come_back() {
    for (first, then) in [(100.0, 200.0), (400.0, 50.0), (50.0, 400.0)] {
        let mut s = Session::default();
        let (v, _) = one_clip(&mut s);
        ramp(&mut s, v, &[(first, 0), (then, S)], Interpolation::Hold);
        move_keys(&mut s, v, &[("time_remap", "speed", 1)], 100 * S);
        let it = clip(&s, v);
        let at = it.timeline_time_of(keys_of(&it, "time_remap", "speed").1[1]);
        assert!(it.range().contains(at), "{first} {then}: {at:?} in {:?}", it.range());
        let frame = s.sequence_rate().frame_duration();
        let r = move_keys(&mut s, v, &[("time_remap", "speed", 1)], -3 * frame.0);
        assert_eq!(r["delta"], json!(-3 * frame.0));
        let it = clip(&s, v);
        let back = it.timeline_time_of(keys_of(&it, "time_remap", "speed").1[1]);
        assert!((at - back - Tick(3 * frame.0)).0.abs() < 1000, "{first} {then}");
    }
}

/// Keyframes a tick apart stay two keyframes, even where the clip plays slower.
#[test]
fn keyframes_a_tick_apart_do_not_merge_when_moved() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    ramp(&mut s, v, &[(400.0, 0), (10.0, 2 * S)], Interpolation::Hold);
    put_keys(&mut s, v, "opacity", "opacity", &[(40.0, S), (60.0, S + 1)], Interpolation::Linear);
    assert_eq!(keys_of(&clip(&s, v), "opacity", "opacity").1.len(), 2);
    for delta in [10, S, -S] {
        let r = move_keys(&mut s, v, &[("opacity", "opacity", 0), ("opacity", "opacity", 1)], delta);
        assert_eq!(keys_of(&clip(&s, v), "opacity", "opacity").1.len(), 2, "moved by {delta}");
        assert_ne!(r["keyframes"][0], r["keyframes"][1]);
    }
}

/// OK in Speed/Duration with only the Time Interpolation changed keeps a ramp, and the linked sound
/// that does not follow it.
#[test]
fn a_picture_only_ramp_takes_a_time_interpolation() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    ramp(&mut s, v, &[(100.0, 0), (400.0, 2 * S)], Interpolation::Linear);
    s.execute("timeline.select", json!({"clips": [v.0, a.0]})).unwrap();
    let (pic, snd) = (clip(&s, v), clip(&s, a));
    assert!(!snd.is_remapped());
    let shown = (pic.speed * 10_000.0).round() / 100.0;
    s.execute("clip.speedDuration", json!({"speed": shown, "interpolation": "opticalFlow"})).unwrap();
    let after = clip(&s, v);
    assert_eq!(after.time_interpolation, filmcraft_project::TimeInterpolation::OpticalFlow);
    assert_eq!((after.duration, after.speed, after.effects), (pic.duration, pic.speed, pic.effects));
    assert_eq!((clip(&s, a).speed, clip(&s, a).duration), (snd.speed, snd.duration));
    // another speed is still refused
    assert!(s.execute("clip.speedDuration", json!({"speed": 50})).is_err());
}

/// Match Frame and Reverse Match Frame lead back to the same frame of a ramp.
#[test]
fn reverse_match_frame_returns_to_the_frame() {
    for reverse in [false, true] {
        for keys in [vec![(70.0, 0)], vec![(30.0, 0), (300.0, 3 * S)]] {
            let mut s = Session::default();
            let (v, _) = one_clip(&mut s);
            if reverse {
                s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
                s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
            }
            ramp(&mut s, v, &keys, Interpolation::Linear);
            let (it, rate) = (clip(&s, v), s.sequence_rate());
            for f in 0..rate.frame_at(it.end() - Tick(1)) {
                let t = rate.tick_of(f);
                let back = crate::sequence_tools::timeline_time_of(&it, it.source_time_at(t)).unwrap();
                assert_eq!(rate.frame_at(back), f, "reverse {reverse}, {keys:?}");
            }
        }
    }
}

/// A keyframe whose nearest frame is the clip's end, which is outside the clip, is edited from the
/// last frame instead of getting a second one beside it.
#[test]
fn a_keyframe_near_the_clips_end_is_edited_in_place() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    let rate = s.sequence_rate();
    ramp(&mut s, v, &[(100.0, rate.tick_of(95).0)], Interpolation::Linear);
    s.execute("playhead.set", json!({"time": rate.tick_of(95)})).unwrap();
    for value in [300.0, 250.0, 320.0] {
        set_speed(&mut s, v, value, None);
        let it = clip(&s, v);
        assert_eq!(keys_of(&it, "time_remap", "speed").1.len(), 1, "{value}");
        assert!(it.range().contains(s.playhead()));
    }
}

/// Shortening a clip by its Time Remapping keeps a transition on its cut within the two clips, as
/// Speed/Duration does, on the picture and on the sound that follows it.
#[test]
fn a_transition_stays_within_a_remapped_clip() {
    for (keyframed, on) in [(false, TrackKind::Video), (true, TrackKind::Video), (false, TrackKind::Audio), (true, TrackKind::Audio)] {
        let mut s = Session::default();
        let (v, _) = one_clip(&mut s);
        remap_audio(&mut s, v, true);
        let rate = s.sequence_rate();
        s.execute("sequence.addEditAllTracks", json!({"time": rate.tick_of(60).0})).unwrap();
        let track = |s: &Session| {
            let q = s.active_sequence().unwrap();
            if on == TrackKind::Video { q.video_tracks[0].clone() } else { q.audio_tracks[0].clone() }
        };
        let picture = s.active_sequence().unwrap().video_tracks[0].items[1].id;
        let (a, b) = (track(&s).items[0].id, track(&s).items[1].id);
        s.edit_sequence("Transition", |q, _, _| {
            let tr = if on == TrackKind::Video { &mut q.video_tracks[0] } else { &mut q.audio_tracks[0] };
            let effect = if on == TrackKind::Video { "cross_dissolve" } else { "constant_power" };
            tr.transitions = vec![filmcraft_project::Transition {
                id: filmcraft_project::TransitionId(999_999),
                effect: filmcraft_project::find_effect(effect).unwrap().instance(),
                start: rate.tick_of(48),
                duration: rate.tick_of(24),
                from: Some(a),
                to: Some(b),
                align: filmcraft_project::TransitionAlign::CenterAtCut,
                reverse: false,
            }];
            Ok(())
        })
        .unwrap();
        if keyframed {
            ramp(&mut s, picture, &[(1000.0, 0)], Interpolation::Linear);
        } else {
            set_speed(&mut s, picture, 1000.0, None);
        }
        let end = clip(&s, b).end();
        assert!(end < rate.tick_of(72), "the clip got shorter");
        let tr = &track(&s).transitions[0];
        assert!(tr.range().end() <= end, "{on:?} keyframed {keyframed}: the transition ends at {:?}, the clip at {end:?}", tr.range().end());
        assert!(tr.start < rate.tick_of(60), "still on its cut");
    }
}

/// Moving the playhead in the middle of a run of merged speed changes starts a keyframe there; the
/// playhead following the keyframe it changes does not.
#[test]
fn a_speed_change_after_moving_the_playhead_is_a_new_keyframe() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    let rate = s.sequence_rate();
    ramp(&mut s, v, &[(100.0, 0)], Interpolation::Linear);
    let change = |s: &mut Session, value: f64, begin: bool| {
        s.execute("effects.setParam", json!({"clip": v.0, "effect": "time_remap", "param": "speed", "value": value, "merge": true, "begin": begin})).unwrap();
        keys_of(&clip(s, v), "time_remap", "speed").1.len()
    };
    s.execute("playhead.set", json!({"frame": 24})).unwrap();
    for (i, value) in [110.0, 150.0, 80.0].into_iter().enumerate() {
        assert_eq!(change(&mut s, value, i == 0), 2, "one keyframe for the drag");
    }
    s.execute("playhead.set", json!({"frame": 60})).unwrap();
    assert_eq!(change(&mut s, 200.0, false), 3);
    let it = clip(&s, v);
    let on = it.timeline_time_of(keys_of(&it, "time_remap", "speed").1[2]);
    assert!((s.playhead() - on).0.abs() <= rate.frame_duration().0 / 2 + 1, "the playhead follows the new keyframe");
}

/// Synchronize by marker puts the marked frames of reversed clips at one time, with and without
/// speed keyframes, and moves the other clip later by the offset.
#[test]
fn synchronize_lines_up_clips_at_any_speed() {
    for reverse in [false, true] {
        for keyframed in [false, true] {
            for offset in [0, 7] {
                let mut s = Session::default();
                let (v, _) = one_clip(&mut s);
                let rate = s.sequence_rate();
                let mark = clip(&s, v).source_in + Tick(S);
                let mut other = ClipId(0);
                s.edit_sequence("Two clips", |q, _, _| {
                    let mut a = q.video_tracks[0].items[0].clone();
                    a.link = None;
                    a.reverse = reverse;
                    a.markers = vec![Marker {
                        url: String::new(),
                        author: String::new(),
                        custom_color: None,
                        id: filmcraft_project::MarkerId(900_001),
                        start: mark,
                        duration: Tick::ZERO,
                        name: "clap".into(),
                        comment: String::new(),
                        kind: filmcraft_project::MarkerKind::Comment,
                        color: filmcraft_project::Label::Rose,
                    }];
                    let mut b = a.clone();
                    a.start = rate.tick_of(240);
                    b.id = ClipId(900_002);
                    b.start = rate.tick_of(480);
                    b.markers[0].id = filmcraft_project::MarkerId(900_003);
                    other = b.id;
                    q.audio_tracks[0].items.clear();
                    q.video_tracks[0].items = vec![a, b];
                    Ok(())
                })
                .unwrap();
                if keyframed {
                    ramp(&mut s, v, &[(50.0, 0), (150.0, S)], Interpolation::Hold);
                    ramp(&mut s, other, &[(200.0, 0), (85.0, S)], Interpolation::Linear);
                } else {
                    s.execute("timeline.select", json!({"clips": [other.0]})).unwrap();
                    s.execute("clip.speedDuration", json!({"speed": 150, "reverse": reverse})).unwrap();
                }
                // B on its own track, so the two can overlap
                s.execute("sequence.addTracks", json!({"video": 1, "audio": 0})).unwrap();
                s.edit_sequence("Own track", |q, _, _| {
                    let b = q.video_tracks[0].items.pop().unwrap();
                    q.video_tracks[1].items.push(b);
                    Ok(())
                })
                .unwrap();
                s.execute("timeline.select", json!({"clips": [v.0, other.0]})).unwrap();
                s.execute("clip.synchronize", json!({"method": "marker", "marker": "clap", "reference": v.0, "offset": offset})).unwrap();
                let at = |c: ClipId| clip(&s, c).timeline_time_of(mark);
                // the offset is time on the timeline, whatever speed the clip plays at
                let got = (at(other) - at(v)).0 as f64 / rate.frame_duration().0 as f64;
                assert!((got - offset as f64).abs() < 0.6, "reverse {reverse}, keyframed {keyframed}: {got} frames apart, not {offset}");
                // and between the clips' starts, or their ends
                for method in ["in", "out"] {
                    s.execute("timeline.select", json!({"clips": [v.0, other.0]})).unwrap();
                    s.execute("clip.synchronize", json!({"method": method, "reference": v.0, "offset": offset})).unwrap();
                    let (a, b) = (clip(&s, v).range(), clip(&s, other).range());
                    let got = if method == "in" { b.start - a.start } else { b.end() - a.end() };
                    let got = got.0 as f64 / rate.frame_duration().0 as f64;
                    assert!((got - offset as f64).abs() < 0.6, "{method}, reverse {reverse}, keyframed {keyframed}: {got} frames apart, not {offset}");
                }
            }
        }
    }
}

/// A clip on a locked track keeps its timing, whichever command would change its speed; what isn't
/// its timing can be edited, as before.
#[test]
fn a_locked_track_keeps_its_clips_timing() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    ramp(&mut s, v, &[(100.0, 0), (400.0, S)], Interpolation::Linear);
    let track = s.active_sequence().unwrap().video_tracks[0].id;
    s.edit_sequence("Lock", |q, _, _| {
        q.video_tracks[0].locked = true;
        Ok(())
    })
    .unwrap();
    assert!(s.active_sequence().unwrap().track(track).unwrap().locked);
    let (before, undo) = (clip(&s, v), s.history.undo.len());
    let (effect, times) = keys_of(&before, "time_remap", "speed");
    let key = json!({"clip": v.0, "effect": effect, "param": "speed", "time": times[1]});
    for (command, params) in [
        ("effects.setParam", json!({"clip": v.0, "effect": "time_remap", "param": "speed", "value": 50})),
        ("effects.addKeyframe", json!({"clip": v.0, "effect": "time_remap", "param": "speed", "time": times[0]})),
        ("effects.toggleAnimation", json!({"clip": v.0, "effect": "time_remap", "param": "speed"})),
        ("effects.moveKeyframes", json!({"keyframes": [key], "delta": 5 * s.sequence_rate().frame_duration().0})),
    ] {
        let e = s.execute(command, params).unwrap_err();
        assert!(e.to_string().contains("locked"), "{command}: {e}");
        assert_eq!(clip(&s, v), before, "{command}");
        assert_eq!(s.history.undo.len(), undo, "{command}");
    }
    s.execute("effects.setParam", json!({"clip": v.0, "effect": "opacity", "param": "opacity", "value": 50})).unwrap();
    assert_ne!(clip(&s, v), before);
}

/// Every speed key, dragged any way along any clip, alone or with others, moves as far as the reply says: past other
/// keys, where the curve jumps, and on a reversed clip that the next clip cuts shorter or longer.
#[test]
fn a_moved_speed_keyframe_moves_as_far_as_reported() {
    let speeds: [&[(f64, i64)]; 3] =
        [&[(100.0, 0), (400.0, S), (50.0, 2 * S), (200.0, 3 * S)], &[(400.0, 0), (50.0, S / 2), (300.0, S), (100.0, 2 * S)], &[(50.0, S), (200.0, 2 * S)]];
    let mut moved = 0;
    for interp in [Interpolation::Hold, Interpolation::Linear, Interpolation::Bezier] {
        for (reverse, next) in [(false, false), (false, true), (true, false), (true, true)] {
            for keys in speeds {
                let mut s = Session::default();
                let (v, _) = one_clip(&mut s);
                if reverse {
                    s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
                    s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
                }
                ramp(&mut s, v, keys, interp);
                if next {
                    s.edit_sequence("Next clip", |q, _, _| {
                        let mut b = q.video_tracks[0].items[0].clone();
                        b.id = ClipId(900_010);
                        b.link = None;
                        b.start = b.end();
                        q.video_tracks[0].items.truncate(1);
                        q.video_tracks[0].items.push(b);
                        Ok(())
                    })
                    .unwrap();
                }
                let frame = s.sequence_rate().frame_duration().0;
                let last = keys.len() - 1;
                let alone = (0..keys.len()).map(|i| vec![i]);
                for group in alone.chain([vec![0, 1], vec![last - 1, last], vec![0, last], (0..keys.len()).collect()]) {
                    for frames in [-24, -12, -6, -1, 1, 6, 12, 24] {
                        let before = clip(&s, v);
                        let times = keys_of(&before, "time_remap", "speed").1;
                        let ends = [before.start, before.end() - Tick(1)].map(|t| before.moving_source_time_at(t));
                        let shown = ends[0].min(ends[1])..=ends[0].max(ends[1]);
                        if group.iter().any(|i| !shown.contains(&times[*i])) {
                            continue;
                        }
                        let refs: Vec<_> = group.iter().map(|i| ("time_remap", "speed", *i)).collect();
                        let r = move_keys(&mut s, v, &refs, frames * frame);
                        let delta = r["delta"].as_i64().unwrap();
                        let what = format!("{interp:?}, reverse {reverse}, next {next}, {keys:?}, keys {group:?}, {frames} frames");
                        assert!(delta.signum() * frames.signum() >= 0 && delta.abs() <= frames.abs() * frame, "{what}: {delta}");
                        if delta == 0 {
                            assert_eq!(clip(&s, v), before, "{what}");
                            continue;
                        }
                        for (n, i) in group.iter().enumerate() {
                            let to = Tick(r["keyframes"][n]["time"].as_i64().unwrap());
                            let got = (clip(&s, v).timeline_time_of(to) - before.timeline_time_of(times[*i])).0;
                            assert!((got - delta).abs() as f64 / (frame as f64) < 0.001, "{what}: said {delta}, moved key {i} {got}");
                        }
                        moved += 1;
                        s.undo();
                        assert_eq!(clip(&s, v), before);
                    }
                }
            }
        }
    }
    assert!(moved > 500, "only {moved} moves");
}

/// Keyframes closer than a frame share the playhead's frame: the one the playhead was sent to is
/// the one it is on, until it moves again.
#[test]
fn the_playhead_is_on_the_keyframe_it_was_sent_to() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    let frame = s.sequence_rate().frame_duration().0;
    ramp(&mut s, v, &[(400.0, 0)], Interpolation::Hold);
    // at 400 % a frame of the timeline plays four of the media
    let keys = [(10.0, S), (20.0, S + frame / 2), (30.0, S + frame)];
    put_keys(&mut s, v, "opacity", "opacity", &keys, Interpolation::Hold);
    let values = |s: &Session| -> Vec<f64> {
        clip(s, v).effect("opacity").unwrap().param("opacity").unwrap().keyframes.iter().map(|k| k.value.as_f64().unwrap()).collect()
    };
    let times = keys_of(&clip(&s, v), "opacity", "opacity").1;
    let on = |s: &Session| {
        let it = clip(s, v);
        s.keyframe_at_playhead(&it, it.effect("opacity").unwrap().param("opacity").unwrap(), it.source_time_at(s.playhead()))
    };
    let frame_of = |s: &Session, key: Tick| s.sequence_rate().snap_nearest(clip(s, v).timeline_time_of(key));
    let shared = frame_of(&s, times[0]);
    assert_eq!([frame_of(&s, times[1]), frame_of(&s, times[2])], [shared; 2], "the keys share a frame");
    let mut want = vec![10.0, 20.0, 30.0];
    for (i, key) in times.iter().enumerate() {
        s.execute("playhead.set", json!({"time": shared.0, "clip": v.0, "mediaTime": key.0})).unwrap();
        assert_eq!(on(&s), Some(*key));
        s.execute("effects.setParam", json!({"clip": v.0, "effect": "opacity", "param": "opacity", "value": 70 + i})).unwrap();
        want[i] = 70.0 + i as f64;
        assert_eq!(values(&s), want, "the edit at the playhead changes that keyframe");
    }
    // sought by hand, it is on the nearest
    s.execute("playhead.set", json!({"time": shared.0})).unwrap();
    let it = clip(&s, v);
    let nearest = it.keyframe_near(it.effect("opacity").unwrap().param("opacity").unwrap(), it.source_time_at(shared), Tick(frame));
    assert!(nearest.is_some() && nearest != Some(times[2]));
    assert_eq!(on(&s), nearest);
}

/// Speed/Duration that keeps the speed turns a ramped clip round: the same media, keyframes and
/// length, the ramp played backwards, and the linked sound with it.
#[test]
fn a_ramped_clip_can_be_reversed() {
    for follows in [false, true] {
        let mut s = Session::default();
        let (v, a) = one_clip(&mut s);
        remap_audio(&mut s, v, follows);
        ramp(&mut s, v, &[(100.0, 0), (400.0, S), (50.0, 2 * S)], Interpolation::Linear);
        s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
        let (before, sound) = (clip(&s, v), clip(&s, a));
        assert_eq!(sound.is_remapped(), follows);
        s.execute("clip.speedDuration", json!({"keepSpeed": true, "reverse": true})).unwrap();
        let after = clip(&s, v);
        assert_eq!(after, TrackItem { reverse: true, ..before.clone() });
        assert_eq!(clip(&s, a), TrackItem { reverse: true, ..sound.clone() });
        for i in 1..20 {
            let t = Tick(i * before.duration.0 / 20);
            let (forwards, backwards) = (before.moving_source_time_at(before.start + t), after.moving_source_time_at(after.end() - t));
            // (a tick of the timeline is up to four of the media)
            assert!((forwards - backwards).0.abs() <= 8, "{forwards:?} {backwards:?}");
        }
        // the direction left out stays, and so does everything else
        s.execute("clip.speedDuration", json!({"keepSpeed": true, "interpolation": "opticalFlow"})).unwrap();
        assert_eq!((clip(&s, v).reverse, clip(&s, v).duration), (true, before.duration));
        s.undo();
        s.undo();
        assert_eq!((clip(&s, v), clip(&s, a)), (before.clone(), sound));
        // a constant speed is still refused, and so is a locked track
        assert!(s.execute("clip.speedDuration", json!({"speed": 50, "reverse": true})).is_err());
        s.edit_sequence("Lock", |q, _, _| {
            q.video_tracks[0].locked = true;
            q.audio_tracks[0].locked = true;
            Ok(())
        })
        .unwrap();
        assert!(s.execute("clip.speedDuration", json!({"keepSpeed": true, "reverse": true})).is_err());
        assert_eq!(clip(&s, v), before);
    }
}

/// A speed drag goes on with its own keyframe, until the playhead is sent to another one, also one
/// on the same frame.
#[test]
fn a_speed_drag_ends_when_another_keyframe_is_picked() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    let frame = s.sequence_rate().frame_duration().0;
    ramp(&mut s, v, &[(400.0, 0), (400.0, S), (400.0, S + frame / 2)], Interpolation::Hold);
    let it = clip(&s, v);
    let times = keys_of(&it, "time_remap", "speed").1;
    let on = [1, 2].map(|i| s.sequence_rate().snap_nearest(it.timeline_time_of(times[i])));
    assert_eq!(on[0], on[1], "the keys share a frame");
    let go = |s: &mut Session, key: Tick| s.execute("playhead.set", json!({"time": on[0].0, "clip": v.0, "mediaTime": key.0})).unwrap();
    let drag = |s: &mut Session, value: f64| {
        s.execute("effects.setParam", json!({"clip": v.0, "effect": "time_remap", "param": "speed", "value": value, "merge": true})).unwrap();
    };
    let values = |s: &Session| -> Vec<f64> {
        clip(s, v).effect("time_remap").unwrap().param("speed").unwrap().keyframes.iter().map(|k| k.value.as_f64().unwrap()).collect()
    };
    go(&mut s, times[1]);
    drag(&mut s, 390.0);
    drag(&mut s, 380.0);
    assert_eq!(values(&s), [400.0, 380.0, 400.0]);
    go(&mut s, times[2]);
    assert_eq!(s.playhead(), on[0], "the same frame");
    drag(&mut s, 350.0);
    drag(&mut s, 340.0);
    assert_eq!(values(&s), [400.0, 380.0, 340.0]);
}

/// The reply holds the speed as it was stored, which is never less than 1 %.
#[test]
fn setting_a_static_speed_replies_with_the_speed_it_got() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    for (value, got) in [(0.0, 1.0), (-50.0, 1.0), (250.0, 250.0)] {
        let r = set_speed(&mut s, v, value, None);
        assert_eq!((r["value"].as_f64(), static_speed(&clip(&s, v))), (Some(got), got), "{value} %");
    }
    // a keyframe keeps the value it was given
    assert_eq!(set_speed(&mut s, v, 300.0, Some(2 * S))["value"], json!(300.0));
}

/// Keyframes of other parameters moved along with a speed keyframe stay on the clip, which the
/// new speed can make shorter: they can all be moved again.
#[test]
fn keyframes_moved_with_a_speed_keyframe_stay_on_the_clip() {
    let mut moved = 0;
    for reverse in [false, true] {
        for interp in [Interpolation::Hold, Interpolation::Linear] {
            for speeds in [(100.0, 800.0), (800.0, 100.0)] {
                let mut s = Session::default();
                let (v, _) = one_clip(&mut s);
                if reverse {
                    s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
                    s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
                }
                ramp(&mut s, v, &[(speeds.0, 0), (speeds.1, 2 * S)], interp);
                let frame = s.sequence_rate().frame_duration().0;
                let frames = clip(&s, v).duration.0 / frame;
                for at in [0, 1, frames / 2, frames - 2, frames - 1] {
                    let it = clip(&s, v);
                    s.execute(
                        "effects.setParam",
                        json!({"clip": v.0, "effect": "opacity", "param": "opacity", "value": 50, "keyframe": true, "time": it.start.0 + at * frame}),
                    )
                    .unwrap();
                    for by in [-12 * frame, -frame, -frame / 2, frame / 2, frame, 3 * frame, 12 * frame] {
                        let before = clip(&s, v);
                        let r = move_keys(&mut s, v, &[("time_remap", "speed", 1), ("opacity", "opacity", 0)], by);
                        let what = format!("reverse {reverse}, {interp:?}, {speeds:?}, frame {at} of {frames}, by {by}: {r}");
                        let after = clip(&s, v);
                        let shown = [after.start, after.end() - Tick(1)].map(|t| after.moving_source_time_at(t).0);
                        for key in r["keyframes"].as_array().unwrap() {
                            let time = key["time"].as_i64().unwrap();
                            assert!((shown[0].min(shown[1])..=shown[0].max(shown[1])).contains(&time), "{what}: {time} is off the clip, {shown:?}");
                        }
                        if r["delta"] == json!(0) {
                            assert_eq!(after, before, "{what}");
                        } else {
                            moved += 1;
                            s.undo();
                        }
                    }
                    s.undo();
                }
            }
        }
    }
    assert!(moved > 100, "only {moved} moves");
}

/// Turning Remap Audio off resets the sound that followed the picture, not one that only plays at
/// the same speed.
#[test]
fn only_a_sound_that_followed_returns_to_normal_speed() {
    let own_speed = |s: &mut Session, a: ClipId, speed: f64| {
        s.edit_sequence("Sound speed", |q, _, _| {
            let it = q.find_item_mut(a).unwrap().1;
            it.duration = Tick((it.duration.0 as f64 * it.speed / speed).round() as i64);
            it.speed = speed;
            Ok(())
        })
        .unwrap();
    };
    let lock = |s: &mut Session, on: bool| {
        s.edit_sequence("Lock", |q, _, _| {
            q.audio_tracks[0].locked = on;
            Ok(())
        })
        .unwrap();
    };
    // at the picture's speed on its own: its track was locked when the picture asked it to follow
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    own_speed(&mut s, a, 2.0);
    let own = clip(&s, a);
    lock(&mut s, true);
    set_speed(&mut s, v, 200.0, None);
    remap_audio(&mut s, v, true);
    lock(&mut s, false);
    remap_audio(&mut s, v, false);
    assert_eq!(clip(&s, a), own);

    // it followed, and still does after saving and opening the project
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    let normal = clip(&s, a);
    remap_audio(&mut s, v, true);
    set_speed(&mut s, v, 200.0, None);
    save_and_reopen(&mut s, "followed.fcproj");
    assert_eq!(clip(&s, a).speed, 2.0);
    remap_audio(&mut s, v, false);
    assert_eq!(clip(&s, a), normal);
    s.undo();

    // it followed, then got a speed of its own, which ends up the same
    own_speed(&mut s, a, 1.5);
    own_speed(&mut s, a, 2.0);
    let own = clip(&s, a);
    remap_audio(&mut s, v, false);
    assert_eq!(clip(&s, a), own);
}

/// A keyframe trimmed off the clip is hidden: changing the parameter on the clip's first frame
/// writes a keyframe there and leaves the hidden one, however close it is.
#[test]
fn a_trimmed_off_keyframe_is_not_the_one_on_the_first_frame() {
    for reverse in [false, true] {
        let mut s = Session::default();
        let (v, _) = one_clip(&mut s);
        if reverse {
            s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
            s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
        }
        ramp(&mut s, v, &[(100.0, 0), (100.0, S)], Interpolation::Linear);
        let near = s.sequence_rate().frame_duration().0 / 4;
        let it = clip(&s, v);
        let shown = (it.source_out() - it.source_in).0;
        // past the edge that plays first, and the same distance inside it
        let (hidden, inside) = if reverse { (shown + near, shown - near) } else { (-near, near) };
        s.execute("playhead.set", json!({"time": it.start.0})).unwrap();
        for (at, keys) in [(hidden, 2), (inside, 1)] {
            put_keys(&mut s, v, "opacity", "opacity", &[(40.0, at)], Interpolation::Linear);
            s.execute("effects.setParam", json!({"clip": v.0, "effect": "opacity", "param": "opacity", "value": 70})).unwrap();
            let it = clip(&s, v);
            let p = it.effect("opacity").unwrap().param("opacity").unwrap();
            let value = p.keyframes.iter().find(|k| k.time == it.source_in + Tick(at)).unwrap().value.as_f64();
            assert_eq!((p.keyframes.len(), value), (keys, Some(if keys == 2 { 40.0 } else { 70.0 })), "reverse {reverse}, key at {at}: {:?}", p.keyframes);
            s.undo();
            s.undo();
        }
    }
}

/// With a second Time Remapping on the clip, the reply is about the one that was changed.
#[test]
fn the_speed_reply_is_about_the_effect_that_was_changed() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    let r = s.execute("effects.apply", json!({"clips": [v.0], "effect": "time_remap"})).unwrap();
    let second = r["applied"][0]["index"].as_u64().unwrap();
    let r = s.execute("effects.setParam", json!({"clip": v.0, "effect": second, "param": "speed", "value": 150})).unwrap();
    assert_eq!(clip(&s, v).effects[second as usize].param("speed").unwrap().value.as_f64(), Some(150.0));
    assert_eq!(r["value"].as_f64(), Some(150.0));
}

/// An unlinked sound that is given a speed of its own no longer follows, whatever other unlinked
/// pictures of the same media play at.
#[test]
fn an_unlinked_sound_with_its_own_speed_no_longer_follows() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    remap_audio(&mut s, v, true);
    set_speed(&mut s, v, 200.0, None);
    assert!(clip(&s, a).follows_remap);
    let link = clip(&s, v).link;
    let relink = |s: &mut Session, to: Option<u64>| {
        s.edit_sequence("Link", |q, _, _| {
            for c in [v, a] {
                q.find_item_mut(c).unwrap().1.link = to;
            }
            Ok(())
        })
        .unwrap();
    };
    // unlinked and linked again as it was, it still follows
    relink(&mut s, None);
    relink(&mut s, link);
    assert!(clip(&s, a).follows_remap);
    // unlinked, the picture and then the sound go to the same speed
    relink(&mut s, None);
    set_speed(&mut s, v, 400.0, None);
    s.edit_sequence("Sound speed", |q, _, _| {
        let it = q.find_item_mut(a).unwrap().1;
        it.duration = Tick(it.duration.0 / 2);
        it.speed = 4.0;
        Ok(())
    })
    .unwrap();
    relink(&mut s, link);
    let own = clip(&s, a);
    remap_audio(&mut s, v, false);
    assert_eq!(clip(&s, a), own);
}

/// A keyframe on the first frame of a reversed clip stays the one there when a speed change or a
/// trim rounds the clip's end to a tick before it.
#[test]
fn a_keyframe_rounded_off_the_edge_is_still_on_the_first_frame() {
    for interp in [Interpolation::Linear, Interpolation::Bezier] {
        let mut s = Session::default();
        let (v, _) = one_clip(&mut s);
        s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
        s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
        ramp(&mut s, v, &[(100.0, 0), (130.0, S), (170.0, 2 * S)], interp);
        let frame = s.sequence_rate().frame_duration();
        let set = |s: &mut Session, value: f64| {
            s.execute("effects.setParam", json!({"clip": v.0, "effect": "opacity", "param": "opacity", "value": value, "keyframe": true})).unwrap();
            clip(s, v).effect("opacity").unwrap().param("opacity").unwrap().keyframes.len()
        };
        s.execute("playhead.set", json!({"time": clip(&s, v).start.0})).unwrap();
        for speed in [37.0, 83.0, 101.0, 133.0, 210.0, 399.0] {
            assert_eq!(set(&mut s, 50.0), 1);
            let key = keys_of(&clip(&s, v), "time_remap", "speed").1[1];
            s.edit_sequence("Speed", |q, _, _| {
                let it = q.find_item_mut(v).unwrap().1;
                it.effect_mut("time_remap").unwrap().param_mut("speed").unwrap().put_keyframe(key, filmcraft_project::ParamValue::Float(speed));
                Ok(())
            })
            .unwrap();
            s.execute("playhead.set", json!({"time": clip(&s, v).start.0})).unwrap();
            assert_eq!(set(&mut s, 60.0), 1, "{interp:?}, {speed} %");
            for _ in 0..3 {
                s.undo();
            }
        }
        for f in 1..clip(&s, v).duration.0 / frame.0 - 1 {
            s.execute("playhead.set", json!({"time": clip(&s, v).start.0 + f * frame.0})).unwrap();
            assert_eq!(set(&mut s, 50.0), 1);
            s.execute("timeline.trim", json!({"clip": v.0, "edge": "in", "deltaFrames": f})).unwrap();
            s.execute("playhead.set", json!({"time": clip(&s, v).start.0})).unwrap();
            assert_eq!(set(&mut s, 60.0), 1, "{interp:?}, trimmed by {f}");
            for _ in 0..3 {
                s.undo();
            }
        }
    }
}

/// How far, in media, the sound plays from its picture at timeline times across the picture
/// (where the sound plays too): one offset all along when they are in sync.
fn sound_offsets(s: &Session, v: ClipId, a: ClipId) -> Vec<i64> {
    let (p, q) = (clip(s, v), clip(s, a));
    let (from, to) = (p.start.max(q.start), p.end().min(q.end()));
    (0..=16).map(|i| from + Tick(i * (to - from - Tick(1)).0 / 16)).map(|t| (q.source_time_at(t) - p.source_time_at(t)).0).collect()
}

fn assert_in_sync(s: &Session, v: ClipId, a: ClipId, offset: i64, what: &str) {
    let all = sound_offsets(s, v, a);
    assert!(all.iter().all(|o| (o - offset).abs() <= 4), "{what}: the sound plays {all:?} ticks from the picture, not {offset}");
}

/// Trim the picture's (`v`) or the sound's (`a`) In later by `by`, the other clip left as it is.
fn trim_in(s: &mut Session, c: ClipId, by: i64) {
    s.edit_sequence("Trim In", |q, _, _| {
        let it = q.find_item_mut(c).unwrap().1;
        it.start += Tick(by);
        it.source_in += Tick((by as f64 * it.speed.abs()).round() as i64);
        it.duration -= Tick(by);
        Ok(())
    })
    .unwrap();
}

/// A sound whose In differs from its picture's (a split edit) stays in sync with it through a new
/// speed, a ramp and changes to the ramp, whichever clip starts first.
#[test]
fn a_split_edit_stays_in_sync() {
    for picture_first in [false, true] {
        for ramped in [false, true] {
            let mut s = Session::default();
            let (v, a) = one_clip(&mut s);
            let what = format!("{} starts first, {}", if picture_first { "picture" } else { "sound" }, if ramped { "ramp" } else { "static" });
            // with 8 s of media before the clips, for a sound that starts first and plays fast
            s.edit_sequence("Slip", |q, _, _| {
                for c in [v, a] {
                    q.find_item_mut(c).unwrap().1.source_in += Tick(7 * S);
                }
                Ok(())
            })
            .unwrap();
            trim_in(&mut s, if picture_first { a } else { v }, 2 * S);
            assert_in_sync(&s, v, a, 0, &format!("{what}, before"));
            remap_audio(&mut s, v, true);
            if ramped {
                ramp(&mut s, v, &[(300.0, 0), (50.0, 2 * S), (150.0, 4 * S)], Interpolation::Linear);
            } else {
                set_speed(&mut s, v, 200.0, None);
            }
            assert_in_sync(&s, v, a, 0, &what);
            // and again
            if ramped {
                ramp(&mut s, v, &[(80.0, S)], Interpolation::Linear);
            } else {
                set_speed(&mut s, v, 70.0, None);
            }
            assert_in_sync(&s, v, a, 0, &format!("{what}, changed again"));
            save_and_reopen(&mut s, "split.fcproj");
            assert_in_sync(&s, v, a, 0, &format!("{what}, reopened"));
            s.undo();
            assert_in_sync(&s, v, a, 0, &format!("{what}, undone"));
        }
    }
}

/// A sound slipped against its picture (a delay fixed in post) keeps that offset at any speed.
#[test]
fn a_slipped_sound_keeps_its_offset() {
    for ramped in [false, true] {
        let mut s = Session::default();
        let (v, a) = one_clip(&mut s);
        let slip = 3 * s.sequence_rate().frame_duration().0;
        s.edit_sequence("Slip", |q, _, _| {
            q.find_item_mut(a).unwrap().1.source_in += Tick(slip);
            Ok(())
        })
        .unwrap();
        let normal = clip(&s, a);
        assert_in_sync(&s, v, a, slip, "before");
        remap_audio(&mut s, v, true);
        if ramped {
            ramp(&mut s, v, &[(300.0, 0), (50.0, 2 * S)], Interpolation::Linear);
        } else {
            set_speed(&mut s, v, 200.0, None);
        }
        assert_in_sync(&s, v, a, slip, if ramped { "ramp" } else { "static" });
        assert!(clip(&s, a).follows_remap);
        // still a sound that followed: Remap Audio off returns it to normal speed
        remap_audio(&mut s, v, false);
        assert_eq!(clip(&s, a), normal);
    }
}

/// A sound that would need media from before its file starts to stay in sync is not retimed: the
/// edit is refused, and nothing changes.
#[test]
fn a_sound_that_cannot_stay_in_sync_refuses_the_edit() {
    let mut s = Session::default();
    let (v, a) = one_clip(&mut s);
    trim_in(&mut s, v, 2 * S);
    remap_audio(&mut s, v, true);
    let (pic, snd) = (clip(&s, v), clip(&s, a));
    // the sound starts 2 s before its picture, on 1 s of media: at 400 % it would need 8 s
    let r = s.execute("effects.setParam", json!({"clip": v.0, "effect": "time_remap", "param": "speed", "value": 400}));
    assert!(r.as_ref().is_err_and(|e| e.to_string().contains("sync")), "{r:?}");
    assert_eq!((clip(&s, v), clip(&s, a)), (pic, snd));
    // 150 % needs 3 s, which is there
    set_speed(&mut s, v, 150.0, None);
    assert_in_sync(&s, v, a, 0, "150 %");
}

/// A reversed split edit keeps its offset too.
#[test]
fn a_reversed_split_edit_stays_in_sync() {
    for ramped in [false, true] {
        let mut s = Session::default();
        let (v, a) = one_clip(&mut s);
        s.edit_sequence("Slip", |q, _, _| {
            for c in [v, a] {
                q.find_item_mut(c).unwrap().1.source_in += Tick(7 * S);
            }
            Ok(())
        })
        .unwrap();
        trim_in(&mut s, v, S);
        s.execute("timeline.select", json!({"clips": [v.0, a.0]})).unwrap();
        s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
        assert!(clip(&s, v).reverse && clip(&s, a).reverse);
        let offset = sound_offsets(&s, v, a)[0];
        assert_in_sync(&s, v, a, offset, "reversed");
        remap_audio(&mut s, v, true);
        if ramped {
            let at = clip(&s, v).source_in.0;
            ramp(&mut s, v, &[(300.0, 0), (50.0, 2 * S)], Interpolation::Linear);
            assert_eq!(keys_of(&clip(&s, v), "time_remap", "speed").1[0].0, at);
        } else {
            set_speed(&mut s, v, 200.0, None);
        }
        assert_in_sync(&s, v, a, offset, if ramped { "reversed ramp" } else { "reversed 200 %" });
    }
}

/// A speed key dragged past another, later or earlier, moves the way it was dragged: it never jumps
/// back over keys it wasn't dragged across, which can play at the same place too, nor lands on one
/// and replaces it.
#[test]
fn a_speed_key_dragged_past_another_never_jumps_back() {
    let speeds = [10.0, 100.0, 400.0];
    for reverse in [false, true] {
        for &a in &speeds {
            for &b in &speeds {
                for &c in &speeds {
                    for &d in &speeds {
                        let setup = || {
                            let mut s = Session::default();
                            let (v, _) = one_clip(&mut s);
                            if reverse {
                                s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
                                s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
                            }
                            ramp(&mut s, v, &[(a, S / 2), (b, S), (c, 3 * S / 2), (d, 8 * S / 5)], Interpolation::Linear);
                            s.edit_sequence("Hold", |q, _, _| {
                                let p = q.find_item_mut(v).unwrap().1.effect_mut("time_remap").unwrap().param_mut("speed").unwrap();
                                p.keyframes.last_mut().unwrap().interp = Interpolation::Hold;
                                Ok(())
                            })
                            .unwrap();
                            (s, v)
                        };
                        let (s, v) = setup();
                        let it = clip(&s, v);
                        let (_, keys) = keys_of(&it, "time_remap", "speed");
                        let mut order: Vec<usize> = (0..keys.len()).collect();
                        order.sort_by_key(|&i| it.timeline_time_of(keys[i]));
                        // the second key the clip plays dragged past the third, and the third past the second
                        for (k, next, way) in [(order[1], order[2], 1), (order[2], order[1], -1)] {
                            let (mut s, _) = setup();
                            let from = it.timeline_time_of(keys[k]);
                            let want = (it.timeline_time_of(keys[next]) - from).0 + way * S / 5;
                            if (from + Tick(want)).0 < S / 10 || (from + Tick(want)) >= it.end() - it.start - Tick(S / 10) {
                                continue;
                            }
                            let what = format!("{a} {b} {c} {d}{}{}", if reverse { " reversed" } else { "" }, if way < 0 { " earlier" } else { "" });
                            let got = move_keys(&mut s, v, &[("time_remap", "speed", k)], want)["delta"].as_i64().unwrap();
                            assert!(got * way > 0 && got.abs() <= want.abs(), "{what}: moved {got} of {want}");
                            let it = clip(&s, v);
                            let (_, after) = keys_of(&it, "time_remap", "speed");
                            assert_eq!(after.len(), keys.len(), "{what}: a key was replaced");
                            let moved: Vec<Tick> = after.iter().copied().filter(|t| !keys.iter().enumerate().any(|(i, o)| i != k && o == t)).collect();
                            assert_eq!(moved.len(), 1, "{what}: {keys:?} -> {after:?}");
                            let m = moved[0];
                            let later = (way > 0) != reverse;
                            assert!(if later { m >= keys[k] } else { m <= keys[k] }, "{what}: jumped back from {:?} to {m:?} ({keys:?})", keys[k]);
                            let landed = it.timeline_time_of(m) - from;
                            assert!((landed.0 - got).abs() < S / 100, "{what}: landed {landed:?}, reported {got}");
                        }
                    }
                }
            }
        }
    }
}

/// Speed keys dragged together land where they were dropped, later or earlier, forward and
/// reversed, without jumping back. Placing one key moves where the others play, so a key can need
/// correcting the other way from its drag: the search goes the way from where each key plays now
/// to where it was dropped, never back past where it was before the drag. Each of these stopped
/// short when the direction came from the drag alone.
#[test]
fn speed_keys_dragged_together_land_where_dropped() {
    // (reversed, keys moved, drag, speeds at 1/2, 1, 3/2 and 2 seconds of media)
    let cases: [(bool, [usize; 2], i64, [f64; 4]); 6] = [
        (false, [0, 2], -S / 10, [100.0, 100.0, 10.0, 10.0]),
        (false, [1, 3], -S / 10, [10.0, 400.0, 100.0, 10.0]),
        (false, [0, 2], S / 10, [100.0, 10.0, 10.0, 10.0]),
        (true, [1, 3], -S / 3, [400.0, 10.0, 100.0, 400.0]),
        (true, [0, 1], -S / 3, [100.0, 400.0, 400.0, 10.0]),
        (true, [1, 2], S / 3, [10.0, 10.0, 100.0, 400.0]),
    ];
    for (reverse, group, want, [a, b, c, d]) in cases {
        let what = format!("{a} {b} {c} {d} keys {group:?} by {want}{}", if reverse { " reversed" } else { "" });
        let mut s = Session::default();
        let (v, _) = one_clip(&mut s);
        if reverse {
            s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
            s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
        }
        ramp(&mut s, v, &[(a, S / 2), (b, S), (c, 3 * S / 2), (d, 2 * S)], Interpolation::Linear);
        let it = clip(&s, v);
        let (_, keys) = keys_of(&it, "time_remap", "speed");
        let from: Vec<Tick> = group.iter().map(|&k| it.timeline_time_of(keys[k])).collect();
        let got = move_keys(&mut s, v, &[("time_remap", "speed", group[0]), ("time_remap", "speed", group[1])], want)["delta"].as_i64().unwrap();
        assert_eq!(got, want, "{what}: stopped short");
        let it = clip(&s, v);
        let (_, after) = keys_of(&it, "time_remap", "speed");
        assert_eq!(after.len(), keys.len(), "{what}: a key was replaced");
        let moved: Vec<Tick> = after.iter().copied().filter(|t| !keys.iter().enumerate().any(|(i, o)| !group.contains(&i) && o == t)).collect();
        assert_eq!(moved.len(), 2, "{what}: {keys:?} -> {after:?}");
        let later = (want > 0) != reverse;
        for (&k, f) in group.iter().zip(&from) {
            let landed = moved.iter().map(|m| (it.timeline_time_of(*m) - *f - Tick(want)).0.abs()).min().unwrap();
            assert!(landed < S / 100, "{what}: key {k} is {landed} ticks from where it was dropped ({keys:?} -> {after:?})");
        }
        let (mut was, mut now) = (group.map(|k| keys[k]), [moved[0], moved[1]]);
        was.sort();
        now.sort();
        for (w, n) in was.iter().zip(&now) {
            assert!(if later { n >= w } else { n <= w }, "{what}: a key jumped back from {w:?} to {n:?} ({keys:?} -> {after:?})");
        }
    }
}

/// Speed keys dragged together that can't reach the drop without a key jumping back still move as
/// far towards it as they can, and land where the move says.
#[test]
fn speed_keys_that_cannot_reach_the_drop_move_part_way() {
    // (keys moved, drag, speeds at 1/2, 1, 3/2 and 2 seconds of media)
    let cases: [([usize; 2], i64, [f64; 4]); 3] =
        [([0, 2], S / 3, [100.0, 10.0, 400.0, 10.0]), ([0, 2], -S / 3, [100.0, 10.0, 400.0, 400.0]), ([1, 3], S / 3, [400.0, 10.0, 10.0, 400.0])];
    for (group, want, [a, b, c, d]) in cases {
        let what = format!("{a} {b} {c} {d} keys {group:?} by {want}");
        let mut s = Session::default();
        let (v, _) = one_clip(&mut s);
        ramp(&mut s, v, &[(a, S / 2), (b, S), (c, 3 * S / 2), (d, 2 * S)], Interpolation::Linear);
        let it = clip(&s, v);
        let (_, keys) = keys_of(&it, "time_remap", "speed");
        let from: Vec<Tick> = group.iter().map(|&k| it.timeline_time_of(keys[k])).collect();
        let got = move_keys(&mut s, v, &[("time_remap", "speed", group[0]), ("time_remap", "speed", group[1])], want)["delta"].as_i64().unwrap();
        assert!(got * want.signum() > 0 && got.abs() < want.abs(), "{what}: moved {got}");
        let it = clip(&s, v);
        let (_, after) = keys_of(&it, "time_remap", "speed");
        assert_eq!(after.len(), keys.len(), "{what}: a key was replaced");
        let moved: Vec<Tick> = after.iter().copied().filter(|t| !keys.iter().enumerate().any(|(i, o)| !group.contains(&i) && o == t)).collect();
        assert_eq!(moved.len(), 2, "{what}: {keys:?} -> {after:?}");
        for (&k, f) in group.iter().zip(&from) {
            let landed = moved.iter().map(|m| (it.timeline_time_of(*m) - *f - Tick(got)).0.abs()).min().unwrap();
            assert!(landed < S / 100, "{what}: key {k} is {landed} ticks from where the move says ({keys:?} -> {after:?})");
        }
        let (mut was, mut now) = (group.map(|k| keys[k]), [moved[0], moved[1]]);
        was.sort();
        now.sort();
        for (w, n) in was.iter().zip(&now) {
            assert!(if want > 0 { n >= w } else { n <= w }, "{what}: a key jumped back from {w:?} to {n:?}");
        }
    }
}

/// Keys a tick apart dragged to either edge of a remapped clip are kept apart there without one
/// leaving the clip: every key the move returns is on media the clip shows afterwards, and the drag
/// still reaches the edge.
#[test]
fn keys_kept_apart_at_the_clip_edge_stay_on_the_clip() {
    let mut off = Vec::new();
    for reverse in [false, true] {
        for interp in [Interpolation::Hold, Interpolation::Linear] {
            for speeds in [(100.0, 800.0), (800.0, 100.0), (400.0, 10.0)] {
                for moving in ["opacity", "speed and opacity", "speeds"] {
                    for (by, copy) in [(-100 * S, false), (100 * S, false), (-100 * S, true), (100 * S, true)] {
                        let what = format!("{moving}, reverse {reverse}, {interp:?} {speeds:?}, by {by}, copy {copy}");
                        let mut s = Session::default();
                        let (v, _) = one_clip(&mut s);
                        if reverse {
                            s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
                            s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
                        }
                        ramp(&mut s, v, &[(speeds.0, 0), (speeds.1, 2 * S)], interp);
                        // eight keys a tick apart, three frames inside the edge they are dragged to
                        let frame = s.sequence_rate().frame_duration();
                        let it = clip(&s, v);
                        let near = if by < 0 { it.start + Tick(3 * frame.0) } else { it.end() - Tick(3 * frame.0) };
                        let first = (it.moving_source_time_at(near) - it.source_in).0;
                        let (name, param) = if moving == "speeds" { ("time_remap", "speed") } else { ("opacity", "opacity") };
                        let group: Vec<(f64, i64)> = (0..8).map(|i| (if moving == "speeds" { speeds.1 } else { 50.0 }, first + i)).collect();
                        put_keys(&mut s, v, name, param, &group, interp);
                        let it = clip(&s, v);
                        let (effect, times) = keys_of(&it, name, param);
                        let mut refs: Vec<_> = times
                            .iter()
                            .filter(|t| group.iter().any(|(_, at)| it.source_in + Tick(*at) == **t))
                            .map(|t| json!({"clip": v.0, "effect": effect, "param": param, "time": t}))
                            .collect();
                        assert_eq!(refs.len(), 8, "{what}");
                        if moving == "speed and opacity" {
                            let (effect, speed) = keys_of(&it, "time_remap", "speed");
                            refs.push(json!({"clip": v.0, "effect": effect, "param": "speed", "time": speed[1]}));
                        }
                        let r = s.execute("effects.moveKeyframes", json!({"keyframes": refs, "delta": by, "copy": copy})).unwrap();
                        let after = clip(&s, v);
                        let shown = [after.start, after.end() - Tick(1)].map(|t| after.moving_source_time_at(t));
                        let shown = shown[0].min(shown[1])..=shown[0].max(shown[1]);
                        let mut to = std::collections::HashSet::new();
                        for key in r["keyframes"].as_array().unwrap() {
                            let time = Tick(key["time"].as_i64().unwrap());
                            assert!(to.insert((key["param"].to_string(), time)), "{what}: two keys at {time:?}");
                            assert!(
                                keys_of(&after, if key["param"] == "speed" { "time_remap" } else { "opacity" }, key["param"].as_str().unwrap())
                                    .1
                                    .contains(&time),
                                "{what}: no key at {time:?}"
                            );
                            if !shown.contains(&time) {
                                off.push(format!("{what}: {time:?} is off the clip, {shown:?}"));
                            }
                        }
                        if moving == "opacity" {
                            let edge = if by < 0 { after.start } else { after.end() - frame };
                            let key = Tick(r["keyframes"][0]["time"].as_i64().unwrap());
                            assert!((after.timeline_time_of(key) - edge).0.abs() < frame.0 / 10, "{what}: stopped before the edge");
                        }
                    }
                }
            }
        }
    }
    assert!(off.is_empty(), "{} keys: {off:#?}", off.len());
}

/// A speed key dragged onto the edge of a clip whose length snaps to whole frames gets there, though
/// the edge gives way by a tick for each tick the key does.
#[test]
fn a_speed_key_dragged_onto_a_snapping_edge_gets_there() {
    let mut s = Session::default();
    let (v, _) = one_clip(&mut s);
    s.execute("timeline.select", json!({"clips": [v.0]})).unwrap();
    s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true})).unwrap();
    ramp(&mut s, v, &[(100.0, 0), (10.0, 2 * S)], Interpolation::Hold);
    let frame = s.sequence_rate().frame_duration();
    let it = clip(&s, v);
    let near = (it.moving_source_time_at(it.end() - Tick(3 * frame.0)) - it.source_in).0;
    put_keys(&mut s, v, "opacity", "opacity", &[(10.0, near), (11.0, near + 1)], Interpolation::Linear);
    let r = move_keys(&mut s, v, &[("opacity", "opacity", 0), ("opacity", "opacity", 1), ("time_remap", "speed", 1)], -100 * S);
    let it = clip(&s, v);
    let last = it.moving_source_time_at(it.start);
    for key in r["keyframes"].as_array().unwrap() {
        assert!(key["time"].as_i64().unwrap() <= last.0, "{r}: past {last:?}");
    }
    let speed = it.timeline_time_of(keys_of(&it, "time_remap", "speed").1[1]);
    assert!((speed - it.start).0 < frame.0 / 100, "stopped {} ticks before the edge", (speed - it.start).0);
}

/// Every way a drag changes a speed, on a clip with another right behind it on both tracks.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    /// The Speed value without keyframes.
    Static,
    /// The Speed value with the stopwatch on: the drag writes a keyframe at the playhead.
    AtPlayhead,
    /// The value of a keyframe the clip has.
    Keyframe,
}

impl Drag {
    /// [`one_clip`] at 100 % with the next clip on its end (picture, sound), ready to drag.
    fn ready(self, audio: bool, reverse: bool, slip: i64) -> (Session, ClipId, ClipId) {
        let mut s = Session::default();
        let (v, a) = one_clip(&mut s);
        let rate = s.sequence_rate();
        let item = clip(&s, v).item;
        s.execute("timeline.place", json!({"item": item.0, "frame": 96, "sourceIn": 0, "duration": rate.tick_of(48).0})).unwrap();
        s.edit_sequence("Prepare", |q, _, _| {
            for id in [v, a] {
                q.find_item_mut(id).unwrap().1.reverse = reverse;
            }
            q.find_item_mut(a).unwrap().1.source_in += Tick(slip * rate.frame_duration().0);
            Ok(())
        })
        .unwrap();
        if audio {
            remap_audio(&mut s, v, true);
        }
        if self != Drag::Static {
            set_speed(&mut s, v, 100.0, Some(rate.tick_of(12).0));
        }
        s.execute("playhead.set", json!({"frame": 48})).unwrap();
        (s, v, a)
    }

    fn step(self, s: &mut Session, v: ClipId, value: f64, begin: bool) {
        let mut p = json!({"clip": v.0, "effect": "time_remap", "param": "speed", "value": value, "merge": true, "begin": begin});
        let mut command = "effects.setParam";
        if self == Drag::Keyframe {
            command = "effects.setKeyframe";
            p["mediaTime"] = json!(clip(s, v).effect("time_remap").unwrap().param("speed").unwrap().keyframes[0].time.0);
        }
        s.execute(command, p).unwrap();
    }
}

/// A Speed drag that slows a clip down against the next one is cut there, and each later step saw
/// only what was left: dragged back to 100 % the clip stayed short. Each step now gives what that
/// speed gives when set at once, so a drag back to where it began changes nothing but the keyframe.
#[test]
fn a_speed_drag_back_up_gives_the_clip_its_media_back() {
    for drag in [Drag::Static, Drag::AtPlayhead, Drag::Keyframe] {
        for (audio, reverse, slip) in [(false, false, 0), (true, false, 0), (true, false, 3), (false, true, 0), (true, true, 0)] {
            let on = format!("{drag:?}, audio {audio}, reverse {reverse}, slip {slip}");
            let (mut s, v, a) = drag.ready(audio, reverse, slip);
            let tracks = |s: &Session| {
                let q = s.active_sequence().unwrap();
                (q.video_tracks[0].clone(), q.audio_tracks[0].clone())
            };
            let (start, undo) = (tracks(&s), s.history.undo.len());
            for (i, value) in [80.0, 50.0, 25.0, 3.0, 40.0, 250.0, 60.0, 100.0].into_iter().enumerate() {
                drag.step(&mut s, v, value, i == 0);
                let (mut once, v, _) = drag.ready(audio, reverse, slip);
                drag.step(&mut once, v, value, true);
                assert_eq!(tracks(&s), tracks(&once), "{on}: dragged to {value} %");
            }
            for (id, old) in [(v, &start.0.items[0]), (a, &start.1.items[0])] {
                let it = clip(&s, id);
                assert_eq!((it.start, it.duration, it.source_in, it.source_out()), (old.start, old.duration, old.source_in, old.source_out()), "{on}");
            }
            let now = tracks(&s);
            assert_eq!((&now.0.items[1], &now.1.items[1]), (&start.0.items[1], &start.1.items[1]), "{on}: the next clip stays");
            if audio && !reverse {
                assert_in_sync(&s, v, a, slip * s.sequence_rate().frame_duration().0, &on);
            }
            assert_eq!(s.history.undo.len(), undo + 1, "{on}: one undo step");
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(tracks(&s), start, "{on}: undone");
        }
    }
}

/// A fast step shortens the clip off its cut, which drops the transition there: the drag back brings
/// it back with the clip.
#[test]
fn a_speed_drag_back_up_keeps_the_transition_on_the_cut() {
    let (mut s, v, _) = Drag::Static.ready(false, false, 0);
    let rate = s.sequence_rate();
    let next = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.edit_sequence("Transition", |q, _, _| {
        q.video_tracks[0].transitions = vec![filmcraft_project::Transition {
            id: filmcraft_project::TransitionId(999_999),
            effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
            start: rate.tick_of(84),
            duration: rate.tick_of(24),
            from: Some(v),
            to: Some(next),
            align: filmcraft_project::TransitionAlign::CenterAtCut,
            reverse: false,
        }];
        Ok(())
    })
    .unwrap();
    let start = s.active_sequence().unwrap().video_tracks[0].clone();
    Drag::Static.step(&mut s, v, 400.0, true);
    assert!(s.active_sequence().unwrap().video_tracks[0].transitions.is_empty(), "the clip left the cut");
    Drag::Static.step(&mut s, v, 100.0, false);
    assert_eq!(s.active_sequence().unwrap().video_tracks[0], start);
}

/// Only the drag itself is taken back: one that ended is done, as any trim is, and so is an edit
/// made between two steps.
#[test]
fn a_speed_drag_starts_from_the_clip_as_it_finds_it() {
    let (mut s, v, _) = Drag::Static.ready(false, false, 0);
    let whole = clip(&s, v).duration;
    Drag::Static.step(&mut s, v, 50.0, true);
    Drag::Static.step(&mut s, v, 100.0, true);
    let half = clip(&s, v).duration;
    assert_eq!(half, Tick(whole.0 / 2), "a new drag starts from what the last one left");
    // a trim between two steps with one key is an edit of its own
    Drag::Static.step(&mut s, v, 200.0, true);
    let frame = s.sequence_rate().frame_duration();
    s.edit_sequence("Trim", |q, _, _| {
        q.find_item_mut(v).unwrap().1.duration = Tick(12 * frame.0);
        Ok(())
    })
    .unwrap();
    Drag::Static.step(&mut s, v, 100.0, false);
    assert_eq!(clip(&s, v).duration, Tick(24 * frame.0));
}

/// A speed changed on several selected clips at once (`with`) drags as it does on one: each clip
/// keeps to the keyframe its first step wrote, moves by the change from where the drag began, and
/// comes back whole with its neighbor in place.
#[test]
fn a_speed_drag_on_several_clips_edits_one_keyframe_on_each() {
    for keyed in [false, true] {
        let (mut s, v, a) = Drag::Static.ready(true, false, 0);
        let rate = s.sequence_rate();
        // the same clip on a track above, a second later and with a clip right behind it too
        let (other, behind) = (ClipId(900_100), ClipId(900_101));
        s.edit_sequence("Second clip", |q, _, _| {
            let mut above = q.video_tracks[0].clone();
            above.id = filmcraft_project::TrackId(900_102);
            for (it, id) in above.items.iter_mut().zip([other, behind]) {
                (it.id, it.link) = (id, None);
                it.start += rate.tick_of(24);
            }
            q.video_tracks.push(above);
            Ok(())
        })
        .unwrap();
        for (c, speed) in [(v, 100.0), (other, 60.0)] {
            set_speed(&mut s, c, speed, None);
            if keyed {
                set_speed(&mut s, c, speed, Some(rate.tick_of(48).0));
            }
        }
        s.execute("playhead.set", json!({"frame": 48})).unwrap();
        let state = |s: &Session| {
            let q = s.active_sequence().unwrap();
            (q.video_tracks.clone(), q.audio_tracks.clone())
        };
        let keys = |s: &Session, c: ClipId| clip(s, c).effect("time_remap").unwrap().param("speed").unwrap().keyframes.clone();
        let (start, undo) = (state(&s), s.history.undo.len());
        let (kv, ko) = (keys(&s, v), keys(&s, other));
        for (i, value) in [80.0, 60.0, 45.0, 70.0, 130.0, 100.0].into_iter().enumerate() {
            let p = json!({"clip": v.0, "effect": "time_remap", "param": "speed", "value": value, "with": [other.0], "merge": true, "begin": i == 0});
            let r = s.execute("effects.setParam", p).unwrap();
            assert_eq!(r["skipped"], json!([]), "keyed {keyed}");
            let speed = |c: ClipId| {
                let p = clip(&s, c).effect("time_remap").unwrap().param("speed").unwrap().clone();
                assert_eq!(p.keyframes.len(), usize::from(keyed), "keyed {keyed}, {value} %: {:?}", p.keyframes);
                p.keyframes.first().map_or(p.value, |k| k.value.clone()).as_f64()
            };
            assert_eq!((speed(v), speed(other)), (Some(value), Some(value - 40.0)), "keyed {keyed}");
        }
        assert_eq!((keys(&s, v), keys(&s, other)), (kv, ko), "keyed {keyed}");
        assert_in_sync(&s, v, a, 0, "dragged with another clip");
        assert_eq!(state(&s), start, "keyed {keyed}: back where it began");
        assert_eq!(s.history.undo.len(), undo + 1);
    }
}
