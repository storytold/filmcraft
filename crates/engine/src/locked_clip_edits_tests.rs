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

/// Paste Attributes and Remove Attributes leave clips on locked tracks as they are: a locked linked sound is skipped and
/// counted, and when only locked clips would have changed the command is refused with no undo step.
#[test]
fn pasting_and_removing_attributes_leave_locked_clips_alone() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (a, b, v1, a1) = {
        let q = s.active_sequence().unwrap();
        let pair = |n: usize| {
            let picture = &q.video_tracks[0].items[n];
            assert!(picture.link.is_some(), "premise: the picture has linked sound");
            [picture.id, q.audio_tracks[0].items.iter().find(|i| i.link == picture.link).unwrap().id]
        };
        (pair(0), pair(2), q.video_tracks[0].id.0, q.audio_tracks[0].id.0)
    };
    let effects = |s: &Session, c: ClipId| s.active_sequence().unwrap().find_item(c).unwrap().1.effects.clone();
    let set = |s: &mut Session, clip: ClipId, effect: &str, param: &str, value: f64| {
        s.execute("effects.setParam", json!({"clip": clip.0, "effect": effect, "param": param, "value": value})).unwrap();
    };
    let lock = |s: &mut Session, track: u64, locked: bool| {
        s.execute("timeline.setTrack", json!({"track": track, "locked": locked})).unwrap();
    };
    set(&mut s, a[0], "motion", "rotation", 30.0);
    set(&mut s, a[1], "volume", "level", -3.0);
    s.state.selection = a.to_vec();
    s.execute("edit.copy", json!({})).unwrap();
    s.state.selection = b.to_vec();

    for command in ["edit.pasteAttributes", "edit.removeAttributes"] {
        // both clips have settings the command would change
        set(&mut s, b[0], "motion", "rotation", 10.0);
        set(&mut s, b[1], "volume", "level", -6.0);
        lock(&mut s, a1, true);
        let (picture, sound) = (effects(&s, b[0]), effects(&s, b[1]));
        // the locked sound is reached by selecting it, and through its picture alone
        for selection in [&b[..], &b[..1]] {
            s.state.selection = selection.to_vec();
            let (project, steps) = (s.project.clone(), s.history.undo.len());
            let answer = s.execute(command, json!({})).unwrap();
            assert_eq!((answer["clips"].as_u64(), answer["skippedLocked"].as_u64()), (Some(1), Some(1)), "{command}: {answer}");
            assert_ne!(effects(&s, b[0]), picture, "{command} changes the unlocked picture");
            assert_eq!(effects(&s, b[1]), sound, "{command} leaves the locked sound alone");
            assert_eq!(s.history.undo.len(), steps + 1, "{command}");
            assert!(s.undo().is_some(), "{command} is one undo step");
            assert_eq!(s.project, project, "undoing {command}");
        }
        s.state.selection = b.to_vec();
        s.execute(command, json!({})).unwrap();

        lock(&mut s, v1, true);
        let (project, steps) = (s.project.clone(), s.history.undo.len());
        let err = s.execute(command, json!({})).unwrap_err();
        assert!(err.to_string().contains("locked"), "{command}: {err}");
        assert_eq!((&s.project, s.history.undo.len()), (&project, steps), "{command}");
        lock(&mut s, v1, false);
        lock(&mut s, a1, false);
    }

    // only the sound is unlocked, and picture settings have nowhere else to go
    set(&mut s, b[0], "motion", "rotation", 10.0);
    lock(&mut s, v1, true);
    let motion_only = json!({"opacity": false, "timeRemapping": false, "volume": false, "channelVolume": false, "panner": false, "effects": false});
    for command in ["edit.pasteAttributes", "edit.removeAttributes"] {
        let (project, steps) = (s.project.clone(), s.history.undo.len());
        let err = s.execute(command, motion_only.clone()).unwrap_err();
        assert!(err.to_string().contains("locked"), "{command}: {err}");
        assert_eq!((&s.project, s.history.undo.len()), (&project, steps), "{command}");
    }
}

/// A locked clip that would get and lose nothing is no reason to refuse: a command that changes nothing answers that,
/// as it does with no track locked.
#[test]
fn a_locked_clip_with_nothing_to_change_does_not_refuse_attributes() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let (a, b, b_sound, a1) = {
        let q = s.active_sequence().unwrap();
        let (a, b) = (&q.video_tracks[0].items[0], &q.video_tracks[0].items[2]);
        assert!(b.link.is_some(), "premise: the picture has linked sound");
        (a.id, b.id, q.audio_tracks[0].items.iter().find(|i| i.link == b.link).unwrap().id, q.audio_tracks[0].id.0)
    };
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "motion", "param": "rotation", "value": 30.0})).unwrap();
    // the sound has nothing to lose once its attributes are removed, and nothing to take: only the picture is copied
    s.execute("edit.removeAttributes", json!({"clips": [b_sound.0]})).unwrap();
    s.state.selection = vec![a];
    s.state.linked_selection = false;
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.clipboard.iter().all(|c| c.0 == filmcraft_project::TrackKind::Video), "premise: no sound is copied");
    s.state.linked_selection = true;
    s.state.selection = vec![b, b_sound];
    s.execute("timeline.setTrack", json!({"track": a1, "locked": true})).unwrap();
    for command in ["edit.pasteAttributes", "edit.removeAttributes"] {
        s.execute("effects.setParam", json!({"clip": b.0, "effect": "motion", "param": "rotation", "value": 10.0})).unwrap();
        for changed in [1, 0] {
            let answer = s.execute(command, json!({})).unwrap_or_else(|e| panic!("{command}, expecting {changed}: {e}"));
            assert_eq!((answer["clips"].as_u64(), answer["skippedLocked"].as_u64()), (Some(changed), Some(1)), "{command}: {answer}");
        }
    }
    // the same with nothing but the locked clip to work on
    s.state.linked_selection = false;
    for command in ["edit.pasteAttributes", "edit.removeAttributes"] {
        let answer = s.execute(command, json!({"clips": [b_sound.0]})).unwrap();
        assert_eq!(answer["clips"].as_u64(), Some(0), "{command}: {answer}");
    }
}
