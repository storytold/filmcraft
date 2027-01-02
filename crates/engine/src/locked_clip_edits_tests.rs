//! #911: a locked track refuses timing and source-range edits the way a locked destination
//! refuses `timeline.move`.

use super::*;
use filmcraft_project::ClipId;
use serde_json::json;

fn fixture() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Lock check"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 0, "width": 16, "height": 16})).unwrap();
    s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 4, "fps": 25, "video": true, "audio": false, "width": 16, "height": 16})).unwrap();
    let item = s.project.items.values().find(|i| i.as_media().is_some()).map(|i| i.id.0).unwrap();
    s.execute("timeline.place", json!({"item": item, "track": "V1", "time": 0, "sourceIn": 0, "duration": 1_016_064_000_000i64})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    (s, clip)
}

fn v1_clip(s: &Session, id: u64) -> filmcraft_project::TrackItem {
    s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.clone()
}

/// Place a 100-frame clip, lock V1, trim Out by −20 frames: the command errors and duration stays 100.
#[test]
fn locked_track_refuses_trim_out_and_keeps_duration() {
    let (mut s, clip) = fixture();
    let before = v1_clip(&s, clip);
    assert_eq!(s.sequence_rate().frame_at(before.duration), 100);
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let err = s.execute("timeline.trim", json!({"clip": clip, "edge": "out", "mode": "regular", "deltaFrames": -20})).unwrap_err();
    assert!(err.to_string().contains("locked"), "{err}");
    let after = v1_clip(&s, clip);
    assert_eq!(after.duration, before.duration);
    assert_eq!(after.start, before.start);
    assert_eq!(after.source_in, before.source_in);
    assert_eq!(after.speed, before.speed);
}

#[test]
fn unlocked_track_still_trims_out() {
    let (mut s, clip) = fixture();
    s.execute("timeline.trim", json!({"clip": clip, "edge": "out", "mode": "regular", "deltaFrames": -20})).unwrap();
    assert_eq!(s.sequence_rate().frame_at(v1_clip(&s, clip).duration), 80);
}

#[test]
fn locked_track_refuses_move_on_the_same_track() {
    let (mut s, clip) = fixture();
    let before = v1_clip(&s, clip);
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let err = s.execute("timeline.move", json!({"moves": [{"clip": clip, "track": "V1", "time": 1_016_064_000_000i64}], "linked": false})).unwrap_err();
    assert!(err.to_string().contains("locked"), "{err}");
    assert_eq!(v1_clip(&s, clip).duration, before.duration);
}

#[test]
fn locked_track_refuses_roll_slip_slide_speed() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Lock check"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 0, "width": 16, "height": 16})).unwrap();
    s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 4, "fps": 25, "video": true, "audio": false, "width": 16, "height": 16})).unwrap();
    let item = s.project.items.values().find(|i| i.as_media().is_some()).map(|i| i.id.0).unwrap();
    let frame = 10_160_640_000i64;
    s.execute("timeline.place", json!({"item": item, "track": "V1", "time": 0, "sourceIn": frame * 10, "duration": frame * 60})).unwrap();
    s.execute("timeline.place", json!({"item": item, "track": "V1", "time": frame * 60, "sourceIn": 0, "duration": frame * 100})).unwrap();
    let (left, right) = {
        let q = s.active_sequence().unwrap();
        (q.video_tracks[0].items[0].id.0, q.video_tracks[0].items[1].id.0)
    };
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let snap = s.project.clone();
    for cmd in [
        json!({"id": "timeline.roll", "p": {"left": left, "right": right, "deltaFrames": 10}}),
        json!({"id": "timeline.slip", "p": {"clip": left, "deltaFrames": -10}}),
        json!({"id": "timeline.slide", "p": {"clip": left, "deltaFrames": 10}}),
        json!({"id": "timeline.rateStretch", "p": {"clip": left, "edge": "out", "deltaFrames": 20}}),
        json!({"id": "clip.speedDuration", "p": {"clips": [left], "speed": 200}}),
        json!({"id": "timeline.trim", "p": {"clip": left, "edge": "in", "mode": "regular", "deltaFrames": 20}}),
    ] {
        let err = s.execute(cmd["id"].as_str().unwrap(), cmd["p"].clone()).unwrap_err();
        assert!(err.to_string().contains("locked"), "{}: {err}", cmd["id"]);
        assert_eq!(*s.project, *snap, "{} must leave the sequence unchanged", cmd["id"]);
    }
}

/// #1903: a move that lists one clip twice is refused before anything changes; it used to leave
/// the same clip id on both destination tracks. A copy may repeat a source.
#[test]
fn move_refuses_a_clip_listed_twice() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Twice"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 2, "audio": 2, "width": 16, "height": 16})).unwrap();
    s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 4, "fps": 25, "video": true, "audio": true, "width": 16, "height": 16})).unwrap();
    let item = s.project.items.values().find(|i| i.as_media().is_some()).map(|i| i.id.0).unwrap();
    let placed = s.execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0})).unwrap();
    let clip = placed["clips"][0].as_u64().unwrap();
    let before = s.project.to_json();
    let undo_len = s.history.undo.len();
    let t = 2_032_128_000_000i64;
    let err = s
        .execute("timeline.move", json!({"moves": [{"clip": clip, "track": "V1", "time": t}, {"clip": clip, "track": "V2", "time": t}], "linked": false}))
        .unwrap_err();
    assert!(err.to_string().contains("more than once"), "{err}");
    assert_eq!(s.project.to_json(), before, "nothing moved");
    assert_eq!(s.history.undo.len(), undo_len, "no undo step");
    let ids: Vec<u64> = s.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id.0)).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "every clip id is on one track: {ids:?}");
    // the same with insert
    let err = s
        .execute(
            "timeline.move",
            json!({"moves": [{"clip": clip, "track": "V1", "time": t}, {"clip": clip, "track": "V2", "time": t}], "linked": false, "insert": true}),
        )
        .unwrap_err();
    assert!(err.to_string().contains("more than once"), "{err}");
    // copies may repeat a source: each copy is a new clip
    let r = s
        .execute(
            "timeline.move",
            json!({"moves": [{"clip": clip, "track": "V2", "time": 0}, {"clip": clip, "track": "V2", "time": t}], "linked": false, "copy": true}),
        )
        .unwrap();
    let copied: Vec<u64> = r["copied"].as_array().unwrap().iter().filter_map(|v| v.as_u64()).collect();
    assert_eq!(copied.len(), 2, "{r}");
    assert_ne!(copied[0], copied[1]);
    assert!(!copied.contains(&clip));
}

/// A locked track refuses effects, effect presets, Color Grading presets, effect removal and
/// parameter changes, as it refuses a trim, and records no undo step; the same commands change
/// the clip once the track is unlocked.
#[test]
fn locked_track_refuses_effect_and_preset_changes() {
    let (mut s, clip) = fixture();
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"})).unwrap();
    let blur = r["applied"][0]["index"].as_u64().unwrap();
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let snap = s.project.clone();
    let undo_len = s.history.undo.len();
    let edits = [
        ("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"})),
        ("presets.apply", json!({"preset": "Fade In", "clips": [clip]})),
        ("lumetri.applyPreset", json!({"name": "Neutral Mono", "clips": [clip]})),
        ("effects.setParam", json!({"clip": clip, "effect": "gaussian_blur", "param": "blurriness", "value": 20.0})),
        ("effects.remove", json!({"clip": clip, "index": blur})),
    ];
    for (id, p) in &edits {
        let err = s.execute(id, p.clone()).unwrap_err();
        assert!(err.to_string().contains("locked"), "{id}: {err}");
        assert_eq!(*s.project, *snap, "{id} must leave the sequence unchanged");
        assert_eq!(s.history.undo.len(), undo_len, "{id} must add no undo step");
    }
    // the selected clip is refused the same way
    s.state.selection = vec![ClipId(clip)];
    for id in ["effects.apply", "presets.apply"] {
        let p = if id == "effects.apply" { json!({"effect": "gaussian_blur"}) } else { json!({"preset": "Fade In"}) };
        let err = s.execute(id, p).unwrap_err();
        assert!(err.to_string().contains("locked"), "{id} on the selection: {err}");
        assert_eq!(*s.project, *snap, "{id} on the selection must leave the sequence unchanged");
    }
    // unlocked, every one of them goes through
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": false})).unwrap();
    for (id, p) in &edits {
        let before = v1_clip(&s, clip).effects;
        s.execute(id, p.clone()).unwrap_or_else(|e| panic!("{id} unlocked: {e}"));
        assert_ne!(v1_clip(&s, clip).effects, before, "{id} changes the unlocked clip");
    }
}

/// A selection that spans a locked and an unlocked track: an effect or preset goes on the
/// unlocked clip only, and the locked clip keeps its effects as they are.
#[test]
fn a_mixed_selection_changes_only_its_unlocked_clips() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (locked, open) = {
        let q = s.active_sequence().unwrap();
        (q.video_tracks[0].items[0].id, q.video_tracks[1].items[0].id)
    };
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let kept = s.active_sequence().unwrap().find_item(locked).unwrap().1.effects.clone();
    for (id, p) in [
        ("effects.apply", json!({"clips": [locked.0, open.0], "effect": "gaussian_blur"})),
        ("lumetri.applyPreset", json!({"name": "Neutral Mono", "clips": [locked.0, open.0]})),
        ("presets.apply", json!({"preset": "Fade In", "clips": [locked.0, open.0]})),
    ] {
        let before = s.active_sequence().unwrap().find_item(open).unwrap().1.effects.clone();
        s.execute(id, p).unwrap_or_else(|e| panic!("{id}: {e}"));
        let q = s.active_sequence().unwrap();
        assert_ne!(q.find_item(open).unwrap().1.effects, before, "{id} changes the unlocked clip");
        assert_eq!(q.find_item(locked).unwrap().1.effects, kept, "{id} leaves the locked clip alone");
    }
    // a Color Grading preset on a locked video clip and an unlocked sound clip has no clip left to
    // change: it is refused without an undo step
    let sound = s.active_sequence().unwrap().audio_tracks[0].items[0].id;
    let (snap, undo_len) = (s.project.clone(), s.history.undo.len());
    s.execute("lumetri.applyPreset", json!({"name": "Neutral Mono", "clips": [locked.0, sound.0]})).unwrap_err();
    assert_eq!(*s.project, *snap, "the refused preset leaves the project unchanged");
    assert_eq!(s.history.undo.len(), undo_len, "the refused preset adds no undo step");
}

/// A refused Input LUT or Look leaves the LUT out of the project too: a locked clip without Color
/// Grading cannot take one, so nothing is imported and no undo step is recorded.
#[test]
fn a_refused_lut_is_not_imported() {
    let (mut s, clip) = fixture();
    let dir = std::env::temp_dir().join(format!("filmcraft-locked-lut-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("grade.cube");
    std::fs::write(&path, "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    let path = path.to_str().unwrap().to_string();
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let (snap, undo_len) = (s.project.clone(), s.history.undo.len());
    for id in ["lumetri.setInputLut", "lumetri.setLook"] {
        let err = s.execute(id, json!({"clip": clip, "path": path})).unwrap_err();
        assert!(err.to_string().contains("locked"), "{id}: {err}");
        assert_eq!(*s.project, *snap, "{id} must leave the project unchanged");
        assert_eq!(s.history.undo.len(), undo_len, "{id} must add no undo step");
    }
    // unlocked, the LUT is imported and set
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": false})).unwrap();
    s.execute("lumetri.setInputLut", json!({"clip": clip, "path": path})).unwrap();
    assert_eq!(s.project.luts.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A shared name ("Invert") is the one of the clips that can take it: a locked picture selected
/// with open sound does not turn it into the video effect, which no open clip could take.
#[test]
fn a_locked_clip_does_not_choose_a_shared_effect_name() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (picture, sound) = {
        let q = s.active_sequence().unwrap();
        (q.video_tracks[0].items[0].id, q.audio_tracks[0].items[0].id)
    };
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let kept = s.active_sequence().unwrap().find_item(picture).unwrap().1.effects.clone();
    for by_selection in [false, true] {
        let p = if by_selection {
            s.state.selection = vec![picture, sound];
            json!({"effect": "Invert"})
        } else {
            json!({"clips": [picture.0, sound.0], "effect": "Invert"})
        };
        let r = s.execute("effects.apply", p).unwrap_or_else(|e| panic!("by selection {by_selection}: {e}"));
        let applied = r["applied"].as_array().unwrap();
        assert!(!applied.is_empty() && applied.iter().all(|a| a["effect"] == "invert_a"), "{r}");
        let q = s.active_sequence().unwrap();
        assert!(q.find_item(sound).unwrap().1.effects.iter().any(|e| e.effect == "invert_a"), "the open sound takes Invert");
        assert_eq!(s.active_sequence().unwrap().find_item(picture).unwrap().1.effects, kept, "the locked picture is left alone");
    }
}

/// A shared name that open sound decided goes on that sound only: the sound linked to a locked picture beside it was not
/// chosen. The audio effect itself, named by its id, still goes from a picture to its linked sound.
#[test]
fn a_shared_effect_name_reaches_no_sound_through_a_locked_picture() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (picture, linked, other) = {
        let q = s.active_sequence().unwrap();
        let sounds = || q.audio_tracks.iter().flat_map(|t| &t.items);
        let (picture, linked) = q.video_tracks[0].items.iter().find_map(|v| Some((v.id, sounds().find(|a| v.link.is_some() && a.link == v.link)?.id))).unwrap();
        (picture, linked, sounds().find(|a| a.id != linked).unwrap().id)
    };
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let inverted = |s: &Session, c: ClipId| s.active_sequence().unwrap().find_item(c).unwrap().1.effects.iter().any(|e| e.effect == "invert_a");
    s.execute("effects.apply", json!({"clips": [picture.0, other.0], "effect": "Invert"})).unwrap();
    assert!(inverted(&s, other), "the selected sound takes Invert");
    assert!(!inverted(&s, linked), "the sound of the locked picture was not selected");
    s.execute("effects.apply", json!({"clips": [picture.0], "effect": "invert_a"})).unwrap();
    assert!(inverted(&s, linked), "an audio effect named by its id goes to the picture's sound");
}

/// Without a clip named, Color Grading goes to an unlocked clip of the selection, also when a locked one comes first or
/// is the one that has Color Grading; a selection of locked clips only, or a locked clip named, is refused.
#[test]
fn color_grading_takes_the_unlocked_clip_of_a_selection() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (locked, open) = {
        let q = s.active_sequence().unwrap();
        (q.video_tracks[0].items[0].id, q.video_tracks[1].items[0].id)
    };
    s.execute("effects.apply", json!({"clips": [locked.0], "effect": "lumetri"})).unwrap();
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let lut = json!({"lut": "builtin:slog3-sgamut3cine-to-rec709"});
    s.state.selection = vec![locked, open];
    let r = s.execute("lumetri.setInputLut", lut.clone()).unwrap();
    assert_eq!(r["clip"], open.0);
    s.state.selection = vec![locked];
    let err = s.execute("lumetri.setInputLut", lut).unwrap_err().to_string();
    assert!(err.contains("locked"), "{err}");
    s.state.selection = vec![open];
    let err = s.execute("lumetri.setSection", json!({"clip": locked.0, "section": "basic", "on": false})).unwrap_err().to_string();
    assert!(err.contains("locked"), "a locked clip named: {err}");
}

/// The Color Grading commands refuse a locked clip that has Color Grading already, as
/// `effects.setParam` does, and change it once the track is unlocked.
#[test]
fn locked_track_refuses_color_grading_commands() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (clip, after) = {
        let it = &s.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id, it.end() + filmcraft_time::Tick(filmcraft_time::TICKS_PER_SECOND))
    };
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "lumetri"})).unwrap();
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    let locked = s.execute("effects.setParam", json!({"clip": clip.0, "effect": "lumetri", "param": "saturation", "value": 50.0})).unwrap_err().to_string();
    let lut = "builtin:slog3-sgamut3cine-to-rec709";
    let edits = [
        ("lumetri.setInputLut", json!({"clip": clip.0, "lut": lut})),
        ("lumetri.setLook", json!({"clip": clip.0, "lut": lut})),
        ("lumetri.setSection", json!({"clip": clip.0, "section": "basic", "on": false})),
        ("lumetri.applyMatch", json!({"clip": clip.0, "referenceTime": after.0})),
    ];
    let mut wrong = Vec::new();
    for (id, p) in &edits {
        let (snap, undo_len) = (s.project.clone(), s.history.undo.len());
        let answer = s.execute(id, p.clone()).map_err(|e| e.to_string());
        if answer.as_ref().err() != Some(&locked) || *s.project != *snap || s.history.undo.len() != undo_len {
            wrong.push(format!("{id}: {answer:?}, changed {}", *s.project != *snap));
        }
    }
    assert!(wrong.is_empty(), "not refused as locked: {wrong:#?}");
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": false})).unwrap();
    for (id, p) in &edits {
        s.execute(id, p.clone()).unwrap_or_else(|e| panic!("{id} unlocked: {e}"));
    }
}

/// An Apply Match that is refused for its reference leaves the clip it would have graded as it is: no Color Grading goes
/// on it, no undo step is recorded and redo stays.
#[test]
fn a_refused_apply_match_adds_no_color_grading() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (locked, open, inside) = {
        let q = s.active_sequence().unwrap();
        let open = &q.video_tracks[1].items[0];
        (q.video_tracks[0].items[0].id, open.id, open.start + filmcraft_time::Tick(1))
    };
    s.execute("effects.apply", json!({"clips": [locked.0], "effect": "lumetri"})).unwrap();
    s.execute("timeline.setTrack", json!({"track": "V1", "locked": true})).unwrap();
    s.execute("effects.apply", json!({"clips": [open.0], "effect": "gaussian_blur"})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s.state.selection = vec![locked, open];
    let (snap, undo_len, redo_len) = (s.project.clone(), s.history.undo.len(), s.history.redo.len());
    for p in [json!({"referenceTime": inside.0}), json!({})] {
        s.execute("lumetri.applyMatch", p.clone()).unwrap_err();
        assert_eq!(*s.project, *snap, "{p} must leave the project unchanged");
        assert_eq!((s.history.undo.len(), s.history.redo.len()), (undo_len, redo_len), "{p} must leave the history alone");
    }
}

/// The effect commands that take a list refuse a named clip id the sequence does not hold, beside an open clip or a locked
/// one, and change nothing.
#[test]
fn effect_commands_refuse_an_unknown_clip_id() {
    let (mut s, clip) = fixture();
    for locked in [false, true] {
        s.execute("timeline.setTrack", json!({"track": "V1", "locked": locked})).unwrap();
        for (id, mut p) in [
            ("effects.apply", json!({"effect": "gaussian_blur"})),
            ("presets.apply", json!({"preset": "Fade In"})),
            ("lumetri.applyPreset", json!({"name": "Neutral Mono"})),
        ] {
            p["clips"] = json!([clip, 999_999]);
            let (snap, undo_len) = (s.project.clone(), s.history.undo.len());
            let err = s.execute(id, p).expect_err(id).to_string();
            assert!(err.contains("999999"), "{id}, locked {locked}: {err}");
            assert_eq!(*s.project, *snap, "{id}, locked {locked}");
            assert_eq!(s.history.undo.len(), undo_len, "{id}, locked {locked}");
        }
    }
}
