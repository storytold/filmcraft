//! `clip.speedDuration` with `ripple` on a clip that has linked sound: the clip and its sound
//! change as one edit, and the later clips move once. Maintain Audio Pitch goes with them.

use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

use crate::Session;

fn range(s: &Session, c: ClipId) -> (Tick, Tick) {
    s.active_sequence().unwrap().find_item(c).map(|(_, i)| (i.start, i.end())).unwrap()
}

/// Three 48-frame clips in a row, pictures on V1 and their linked sounds on A1: [(picture, sound); 3].
fn three_clips(s: &mut Session) -> [(ClipId, ClipId); 3] {
    three_clips_on(s, 1)
}

/// [`three_clips`] in a sequence with `video` video tracks.
fn three_clips_on(s: &mut Session, video: usize) -> [(ClipId, ClipId); 3] {
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Speed", "video": video, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    for n in 0..3 {
        s.execute("timeline.place", json!({"item": item.0, "frame": 48 * n, "sourceIn": rate.tick_of(48).0, "duration": rate.tick_of(48).0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    [0, 1, 2].map(|n| (q.video_tracks[0].items[n].id, q.audio_tracks[0].items[n].id))
}

/// Slower with ripple moved the later clips twice (once for the picture, once for its sound) and
/// left a double gap.
#[test]
fn slower_with_ripple_moves_later_clips_once() {
    let mut s = Session::default();
    let [_, (picture2, sound2), (picture3, sound3)] = three_clips(&mut s);
    let f = |n: i64| s.sequence_rate().tick_of(n);
    let (f48, f144, f192) = (f(48), f(144), f(192));
    let before = s.project.clone();
    s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": 50, "ripple": true})).unwrap();
    let q = s.active_sequence().unwrap();
    q.check().unwrap();
    assert_eq!((range(&s, picture2), range(&s, sound2)), ((f48, f144), (f48, f144)), "the clip and its sound are twice as long");
    assert_eq!((range(&s, picture3), range(&s, sound3)), ((f144, f192), (f144, f192)), "the next clip follows, once");
    assert_eq!(q.duration(), f192);
    let after = s.project.clone();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before, "one undo step restores it");
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(*s.project, *after);
}

/// Faster with ripple was refused when more than one clip followed: the second ripple pulled the
/// farther clips onto the nearer ones.
#[test]
fn faster_with_ripple_moves_later_clips_once() {
    let mut s = Session::default();
    let [(picture1, sound1), (picture2, sound2), (picture3, sound3)] = three_clips(&mut s);
    let f = |n: i64| s.sequence_rate().tick_of(n);
    let (f0, f24, f72, f120) = (f(0), f(24), f(72), f(120));
    s.execute("clip.speedDuration", json!({"clips": [picture1.0], "speed": 200, "ripple": true})).unwrap();
    s.active_sequence().unwrap().check().unwrap();
    for (picture, sound, at) in [(picture1, sound1, (f0, f24)), (picture2, sound2, (f24, f72)), (picture3, sound3, (f72, f120))] {
        assert_eq!((range(&s, picture), range(&s, sound)), (at, at));
    }
}

/// A clip that is not in the sequence is an error and nothing changes, also next to one that is.
#[test]
fn speed_on_a_missing_clip_is_an_error() {
    let mut s = Session::default();
    let [_, (picture2, _), _] = three_clips(&mut s);
    let before = s.project.clone();
    let undo = s.history.undo.len();
    assert!(s.execute("clip.speedDuration", json!({"clips": [999_999], "speed": 50, "ripple": true})).is_err());
    assert!(s.execute("clip.speedDuration", json!({"clips": [picture2.0, 999_999], "speed": 50, "ripple": true})).is_err());
    assert_eq!(*s.project, *before);
    assert_eq!(s.history.undo.len(), undo);
}

/// Several clips in one call each ripple in turn, as before.
#[test]
fn speed_with_ripple_on_two_clips_ripples_each() {
    let mut s = Session::default();
    let [(picture1, sound1), (picture2, sound2), (picture3, sound3)] = three_clips(&mut s);
    let f = |n: i64| s.sequence_rate().tick_of(n);
    let (f0, f24, f48, f96) = (f(0), f(24), f(48), f(96));
    s.execute("clip.speedDuration", json!({"clips": [picture1.0, picture2.0], "speed": 200, "ripple": true})).unwrap();
    s.active_sequence().unwrap().check().unwrap();
    for (picture, sound, at) in [(picture1, sound1, (f0, f24)), (picture2, sound2, (f24, f48)), (picture3, sound3, (f48, f96))] {
        assert_eq!((range(&s, picture), range(&s, sound)), (at, at));
    }
}

/// Without `ripple` nothing after the clip moves.
#[test]
fn speed_without_ripple_leaves_later_clips() {
    let mut s = Session::default();
    let [_, (picture2, sound2), (picture3, sound3)] = three_clips(&mut s);
    let f = |n: i64| s.sequence_rate().tick_of(n);
    let (f48, f72, f96, f144) = (f(48), f(72), f(96), f(144));
    s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": 200})).unwrap();
    assert_eq!((range(&s, picture2), range(&s, sound2)), ((f48, f72), (f48, f72)));
    assert_eq!((range(&s, picture3), range(&s, sound3)), ((f96, f144), (f96, f144)));
}

/// Linked Selection off and both the picture and its sound named: still one edit, one ripple.
#[test]
fn speed_with_ripple_on_a_named_picture_and_sound() {
    let mut s = Session::default();
    let [_, (picture2, sound2), (picture3, sound3)] = three_clips(&mut s);
    let f = |n: i64| s.sequence_rate().tick_of(n);
    let (f48, f144, f192) = (f(48), f(144), f(192));
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("clip.speedDuration", json!({"clips": [picture2.0, sound2.0], "speed": 50, "ripple": true})).unwrap();
    assert_eq!((range(&s, picture2), range(&s, sound2)), ((f48, f144), (f48, f144)));
    assert_eq!((range(&s, picture3), range(&s, sound3)), ((f144, f192), (f144, f192)));
}

/// Two clips of one track that were linked to each other (Clip ▸ Link) ripple one after the
/// other, as unlinked clips do.
#[test]
fn speed_with_ripple_on_linked_clips_of_one_track() {
    let mut s = Session::default();
    let [(picture1, _), (picture2, _), (picture3, _)] = three_clips(&mut s);
    let f = |n: i64| s.sequence_rate().tick_of(n);
    let (f0, f96, f192, f240) = (f(0), f(96), f(192), f(240));
    s.execute("timeline.setTrack", json!({"track": "A1", "syncLock": false})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.select", json!({"clips": [picture1.0, picture2.0]})).unwrap();
    // both are linked to their sounds, so the first call unlinks them and the second links the two
    s.execute("clip.link", json!({})).unwrap();
    assert_eq!(s.execute("clip.link", json!({})).unwrap()["linked"], true);
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    s.execute("clip.speedDuration", json!({"clips": [picture1.0], "speed": 50, "ripple": true})).unwrap();
    s.active_sequence().unwrap().check().unwrap();
    assert_eq!((range(&s, picture1), range(&s, picture2), range(&s, picture3)), ((f0, f96), (f96, f192), (f192, f240)));
}

/// A split edit: the sound runs 12 frames longer than its picture. Slower, the later clips move
/// by the sound's change, so nothing lands on the sound and the next clip stays in sync.
#[test]
fn speed_with_ripple_on_a_split_edit() {
    let mut s = Session::default();
    let [_, (picture2, sound2), (picture3, sound3)] = three_clips(&mut s);
    let f = |n: i64| s.sequence_rate().tick_of(n);
    let (f48, f144, f156, f168) = (f(48), f(144), f(156), f(168));
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.trim", json!({"clip": sound3.0, "edge": "in", "mode": "regular", "deltaFrames": 12})).unwrap();
    s.execute("timeline.trim", json!({"clip": sound2.0, "edge": "out", "mode": "regular", "deltaFrames": 12})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": 50, "ripple": true})).unwrap();
    s.active_sequence().unwrap().check().unwrap();
    assert_eq!((range(&s, picture2), range(&s, sound2)), ((f48, f144), (f48, f168)), "picture 48 to 96 frames, sound 60 to 120");
    assert_eq!((range(&s, picture3).0, range(&s, sound3).0), (f156, f168), "the next sound still starts 12 after its picture");
}

/// Speed/Duration ▸ Maintain Audio Pitch is set on the clip and its linked sound, kept when a later
/// change leaves it out, shown by `sequence.inspect`, undone in one step and saved with the project.
#[test]
fn maintain_audio_pitch_goes_with_the_clip_and_its_sound() {
    let mut s = Session::default();
    let [(picture, sound), (other, _), _] = three_clips(&mut s);
    let flag = |s: &Session, c: ClipId| s.active_sequence().and_then(|q| q.find_item(c)).is_some_and(|(_, i)| i.maintain_pitch);
    let before = s.project.clone();
    s.execute("clip.speedDuration", json!({"clips": [picture.0], "speed": 150, "maintainPitch": true})).unwrap();
    assert!(flag(&s, picture) && flag(&s, sound));
    assert!(!flag(&s, other));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before, "one undo step");
    s.execute("edit.redo", json!({})).unwrap();
    // left out: unchanged; `false`: off
    s.execute("clip.speedDuration", json!({"clips": [picture.0], "speed": 120})).unwrap();
    assert!(flag(&s, sound));
    let inspect = s.execute("sequence.inspect", json!({})).unwrap();
    let shown = inspect["audio"][0]["items"].as_array().unwrap().iter().find(|c| c["clip"] == json!(sound.0)).unwrap().clone();
    assert_eq!(shown["maintainPitch"], json!(true), "{shown}");
    // saved with the project and read back
    let path = std::env::temp_dir().join(format!("fc-maintain-pitch-{}.fcproj", std::process::id()));
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let mut opened = Session::default();
    opened.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    let _ = std::fs::remove_file(&path);
    let saved = |c: ClipId| opened.project.sequences().filter_map(|i| i.as_sequence()).find_map(|q| q.find_item(c)).map(|(_, i)| i.maintain_pitch);
    assert_eq!((saved(picture), saved(sound), saved(other)), (Some(true), Some(true), Some(false)));
    s.execute("clip.speedDuration", json!({"clips": [picture.0], "speed": 120, "maintainPitch": false})).unwrap();
    assert!(!flag(&s, picture) && !flag(&s, sound));
}

/// A linked sound on a locked track keeps its speed, and so also how it follows that speed:
/// turning Maintain Audio Pitch on for its picture leaves the locked sound as it was.
#[test]
fn maintain_audio_pitch_leaves_a_locked_linked_sound_alone() {
    let mut s = Session::default();
    let [(picture, sound), _, _] = three_clips(&mut s);
    let flag = |s: &Session, c: ClipId| s.active_sequence().and_then(|q| q.find_item(c)).is_some_and(|(_, i)| i.maintain_pitch);
    let id = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().audio_tracks[0].locked = true;
    s.execute("clip.speedDuration", json!({"clips": [picture.0], "speed": 150, "maintainPitch": true})).unwrap();
    assert!(flag(&s, picture), "the picture's own setting changes");
    assert!(!flag(&s, sound), "the locked sound keeps its setting");
}

/// With Ripple Sequence Markers on, a ripple speed change moves the markers on the later clips
/// with them: later by the added length when slower, earlier when faster. A marker before the
/// clip stays, and so does every marker when Ripple Edit is off.
#[test]
fn speed_with_ripple_ripples_sequence_markers() {
    for (speed, ripple) in [(50, true), (200, true), (50, false)] {
        let mut s = Session::default();
        let [_, (picture2, _), (picture3, _)] = three_clips(&mut s);
        s.state.ripple_sequence_markers = true;
        let f = |n: i64| s.sequence_rate().tick_of(n);
        let (early, late) = (f(10), f(120));
        for (name, at) in [("early", early), ("late", late)] {
            s.execute("markers.add", json!({"time": at.0, "name": name})).unwrap();
        }
        let next_before = range(&s, picture3).0;
        s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": speed, "ripple": ripple})).unwrap();
        let moved = range(&s, picture3).0 - next_before;
        let q = s.active_sequence().unwrap();
        let at = |name: &str| q.markers.iter().find(|m| m.name == name).map(|m| m.start);
        assert_eq!(at("early"), Some(early), "speed {speed}, ripple {ripple}: a marker before the clip stays");
        assert_eq!(at("late"), Some(late + moved), "speed {speed}, ripple {ripple}: a later marker moves as far as the next clip");
    }
}

/// A ripple speed-up deletes the markers over the part of the clip's old range it no longer
/// covers, as a ripple trim of its Out point does. The second clip runs 48–96, so at 200% it ends
/// at 72: markers at 72 and 95 go, 71 stays and 96 moves to 72.
#[test]
fn speed_up_with_ripple_deletes_markers_over_the_removed_tail() {
    let mut s = Session::default();
    let [_, (picture2, _), _] = three_clips(&mut s);
    s.state.ripple_sequence_markers = true;
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    for n in [71, 72, 95, 96] {
        s.execute("markers.add", json!({"time": f(n).0, "name": format!("m{n}")})).unwrap();
    }
    s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": 200, "ripple": true})).unwrap();
    let q = s.active_sequence().unwrap();
    let marks: Vec<_> = q.markers.iter().map(|m| (m.name.as_str(), m.start)).collect();
    assert_eq!(marks, [("m71", f(71)), ("m96", f(72))], "71 stays, 72 and 95 go, 96 moves back 24 frames");
}

/// With Ripple Sequence Markers off, a ripple speed change still moves the later clips but leaves
/// every marker where it was.
#[test]
fn speed_with_ripple_and_marker_ripple_off_leaves_markers() {
    let mut s = Session::default();
    let [_, (picture2, _), (picture3, _)] = three_clips(&mut s);
    s.state.ripple_sequence_markers = false;
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let (early, late) = (f(10), f(120));
    for (name, at) in [("early", early), ("late", late)] {
        s.execute("markers.add", json!({"time": at.0, "name": name})).unwrap();
    }
    let next_before = range(&s, picture3).0;
    s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": 50, "ripple": true})).unwrap();
    assert_eq!(range(&s, picture3).0 - next_before, f(48), "the next clip moves 48 frames later");
    let q = s.active_sequence().unwrap();
    let at = |name: &str| q.markers.iter().find(|m| m.name == name).map(|m| m.start);
    assert_eq!((at("early"), at("late")), (Some(early), Some(late)), "both markers stay");
}

/// A split edit sped up with ripple: the sound runs 12 frames past its picture. The markers move
/// from the earlier member end, the picture's, by the picture's change, as far as the next picture,
/// whichever clip of the pair is picked. Picking the sound rippled the markers from the sound's
/// end and left the markers over the next picture behind it.
#[test]
fn speed_up_with_ripple_on_a_split_edit_moves_markers_whichever_clip_is_picked() {
    for pick_sound in [false, true] {
        let mut s = Session::default();
        let [_, (picture2, sound2), (picture3, sound3)] = three_clips(&mut s);
        let rate = s.sequence_rate();
        let f = |n: i64| rate.tick_of(n);
        s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
        s.execute("timeline.trim", json!({"clip": sound3.0, "edge": "in", "mode": "regular", "deltaFrames": 12})).unwrap();
        s.execute("timeline.trim", json!({"clip": sound2.0, "edge": "out", "mode": "regular", "deltaFrames": 12})).unwrap();
        s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
        s.state.ripple_sequence_markers = true;
        for n in [80, 100, 130] {
            s.execute("markers.add", json!({"time": f(n).0, "name": format!("m{n}")})).unwrap();
        }
        let pick = if pick_sound { sound2 } else { picture2 };
        s.execute("clip.speedDuration", json!({"clips": [pick.0], "speed": 200, "ripple": true})).unwrap();
        s.active_sequence().unwrap().check().unwrap();
        assert_eq!(range(&s, picture3).0, f(72), "the next picture moves back 24 frames");
        let q = s.active_sequence().unwrap();
        let marks: Vec<_> = q.markers.iter().map(|m| (m.name.as_str(), m.start)).collect();
        assert_eq!(marks, [("m100", f(76)), ("m130", f(106))], "sound picked: {pick_sound}");
    }
}

/// A split edit sped up with ripple, with an unlinked clip and a marker at frame 100 on V2. V2 has
/// Sync Lock on and holds no member, so its later clip moves from the same point as the markers,
/// whichever clip of the pair is picked. Picking the sound moved the markers from the picture's end
/// and V2 from the sound's end, so the marker left the clip it sat on.
#[test]
fn speed_up_with_ripple_on_a_split_edit_moves_a_sync_locked_track_with_the_markers() {
    for pick_sound in [false, true] {
        let mut s = Session::default();
        let [_, (picture2, sound2), (picture3, sound3)] = three_clips_on(&mut s, 2);
        let rate = s.sequence_rate();
        let f = |n: i64| rate.tick_of(n);
        s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
        s.execute("timeline.trim", json!({"clip": sound3.0, "edge": "in", "mode": "regular", "deltaFrames": 12})).unwrap();
        s.execute("timeline.trim", json!({"clip": sound2.0, "edge": "out", "mode": "regular", "deltaFrames": 12})).unwrap();
        s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
        let item = s.project.items.values().find(|i| i.has_video() && i.as_media().is_some()).map(|i| i.id).unwrap();
        s.execute("timeline.place", json!({"item": item.0, "frame": 100, "track": "V2", "audio": false, "sourceIn": f(48).0, "duration": f(10).0})).unwrap();
        let later = s.active_sequence().unwrap().video_tracks[1].items[0].id;
        assert!(s.active_sequence().unwrap().video_tracks[1].sync_lock, "V2 has Sync Lock on");
        s.state.ripple_sequence_markers = true;
        s.execute("markers.add", json!({"time": f(100).0, "name": "m100"})).unwrap();
        let pick = if pick_sound { sound2 } else { picture2 };
        s.execute("clip.speedDuration", json!({"clips": [pick.0], "speed": 200, "ripple": true})).unwrap();
        let q = s.active_sequence().unwrap();
        q.check().unwrap();
        let marker = q.markers.iter().find(|m| m.name == "m100").map(|m| m.start);
        assert_eq!(range(&s, picture3).0, f(72), "the next picture moves back 24 frames");
        assert_eq!((range(&s, later).0, marker), (f(76), Some(f(76))), "the V2 clip and its marker move together, sound picked: {pick_sound}");
    }
}

/// A pair and two unlinked clips on V2, which has Sync Lock on: `split` makes the pair's sound run
/// 12 frames past its picture (48–96 and 48–108), `long` puts CodeRabbit's single 100-frame clip at
/// 0 with its sound running to 112 instead of the three 48-frame clips. Returns the picture, its
/// sound and the V2 clips, in the order given.
fn pair_with_v2(s: &mut Session, split: bool, long: bool, v2: &[(i64, i64)]) -> (ClipId, ClipId, Vec<ClipId>) {
    let (picture, sound) = if long {
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.execute("file.newSequence", json!({"name": "Speed", "video": 2, "audio": 1})).unwrap();
        let rate = s.sequence_rate();
        let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
        s.execute("timeline.place", json!({"item": item.0, "frame": 0, "sourceIn": 0, "duration": rate.tick_of(100).0})).unwrap();
        let q = s.active_sequence().unwrap();
        (q.video_tracks[0].items[0].id, q.audio_tracks[0].items[0].id)
    } else {
        let [_, pair, _] = three_clips_on(s, 2);
        pair
    };
    if split || long {
        s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
        if !long {
            let sound3 = s.active_sequence().unwrap().audio_tracks[0].items[2].id;
            s.execute("timeline.trim", json!({"clip": sound3.0, "edge": "in", "mode": "regular", "deltaFrames": 12})).unwrap();
        }
        s.execute("timeline.trim", json!({"clip": sound.0, "edge": "out", "mode": "regular", "deltaFrames": 12})).unwrap();
        s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    }
    let rate = s.sequence_rate();
    let item = s.project.items.values().find(|i| i.has_video() && i.as_media().is_some()).map(|i| i.id).unwrap();
    let mut placed = Vec::new();
    for (a, b) in v2 {
        let before: Vec<ClipId> = s.active_sequence().unwrap().video_tracks[1].items.iter().map(|i| i.id).collect();
        s.execute(
            "timeline.place",
            json!({"item": item.0, "frame": a, "track": "V2", "audio": false, "sourceIn": rate.tick_of(48).0, "duration": rate.tick_of(b - a).0}),
        )
        .unwrap();
        placed.push(s.active_sequence().unwrap().video_tracks[1].items.iter().map(|i| i.id).find(|i| !before.contains(i)).unwrap());
    }
    assert!(s.active_sequence().unwrap().video_tracks[1].sync_lock, "V2 has Sync Lock on");
    (picture, sound, placed)
}

/// A ripple speed-up with an unlinked clip on sync-locked V2 across the stretch the pair's tail
/// closes refuses with a sync-lock conflict, as a ripple trim does, whichever clip of the pair is
/// picked. The V2 clip stayed put while the clip after it moved past it (CodeRabbit's case and a
/// pair without a split edit), or the edit failed with a bare overlap error.
#[test]
fn speed_up_with_ripple_is_refused_when_a_sync_locked_clip_crosses_the_closing_stretch() {
    let cases = [
        ("one 100-frame clip, sound to 112", false, true, [(80, 105), (110, 120)]),
        ("a pair without a split edit", false, false, [(90, 100), (100, 110)]),
        ("a split edit", true, false, [(90, 100), (100, 110)]),
        ("a split edit, the later clip landing on the earlier", true, false, [(80, 105), (110, 120)]),
    ];
    for (name, split, long, v2) in cases {
        for pick_sound in [false, true] {
            let mut s = Session::default();
            let (picture, sound, _) = pair_with_v2(&mut s, split, long, &v2);
            s.state.ripple_sequence_markers = true;
            let before = s.project.clone();
            let pick = if pick_sound { sound } else { picture };
            let e = s.execute("clip.speedDuration", json!({"clips": [pick.0], "speed": 200, "ripple": true})).unwrap_err();
            let label = format!("{name}, sound picked: {pick_sound}");
            assert!(e.to_string().contains("would break sync: V2 is sync-locked"), "{label}: {e}");
            assert_eq!(*s.project, *before, "{label}: a refused edit changes nothing");
        }
    }
}

/// A clip on sync-locked V2 that ends where the closing stretch starts is not in the way: the
/// speed-up goes ahead and the later V2 clip moves back with the next picture.
#[test]
fn speed_up_with_ripple_goes_ahead_when_a_sync_locked_clip_ends_before_the_stretch() {
    for pick_sound in [false, true] {
        let mut s = Session::default();
        let (picture, sound, v2) = pair_with_v2(&mut s, true, false, &[(40, 72), (100, 110)]);
        let rate = s.sequence_rate();
        let f = |n: i64| rate.tick_of(n);
        let pick = if pick_sound { sound } else { picture };
        s.execute("clip.speedDuration", json!({"clips": [pick.0], "speed": 200, "ripple": true})).unwrap();
        s.active_sequence().unwrap().check().unwrap();
        assert_eq!((range(&s, v2[0]), range(&s, v2[1]).0), ((f(40), f(72)), f(76)), "sound picked: {pick_sound}");
    }
}

/// A ripple slow-down closes nothing, so a clip on sync-locked V2 across the pair's old end stays
/// put and the later V2 clip moves on by the pair's added length.
#[test]
fn slow_down_with_ripple_leaves_a_sync_locked_clip_across_the_old_end() {
    for pick_sound in [false, true] {
        let mut s = Session::default();
        let (picture, sound, v2) = pair_with_v2(&mut s, false, false, &[(90, 100), (100, 110)]);
        let rate = s.sequence_rate();
        let f = |n: i64| rate.tick_of(n);
        let pick = if pick_sound { sound } else { picture };
        s.execute("clip.speedDuration", json!({"clips": [pick.0], "speed": 50, "ripple": true})).unwrap();
        s.active_sequence().unwrap().check().unwrap();
        assert_eq!((range(&s, v2[0]).0, range(&s, v2[1]).0), (f(90), f(148)), "sound picked: {pick_sound}");
    }
}

/// Clips with no links, each on its own track as `(track, first frame, end frame)`, in a sequence
/// with two video tracks and one audio track, all sync-locked. Returns the clips in the order given.
fn unlinked_clips(s: &mut Session, clips: &[(&str, i64, i64)]) -> Vec<ClipId> {
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Speed", "video": 2, "audio": 1})).unwrap();
    let rate = s.sequence_rate();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
    let ids = |s: &Session| -> Vec<ClipId> { s.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id)).collect() };
    let mut placed = Vec::new();
    for (track, a, b) in clips {
        let before = ids(s);
        let mut p = json!({"item": item.0, "frame": a, "track": track, "sourceIn": rate.tick_of(48).0, "duration": rate.tick_of(b - a).0});
        if track.starts_with('V') {
            p["audio"] = json!(false);
        }
        s.execute("timeline.place", p).unwrap();
        placed.push(ids(s).into_iter().find(|i| !before.contains(i)).unwrap());
    }
    let q = s.active_sequence().unwrap();
    assert!(q.all_tracks().all(|t| t.sync_lock), "every track has Sync Lock on");
    assert!(q.all_tracks().flat_map(|t| t.items.iter()).all(|i| i.link.is_none()), "no clip is linked");
    placed
}

/// Two selected clips with no link between them change in separate groups. Each sat in the
/// stretch the other's speed-up closes, so the edit refused with a sync-lock conflict, whichever
/// clip came first. Both clips change in the same command, so nothing is in the way.
#[test]
fn speed_up_with_ripple_on_two_selected_clips_without_a_link_goes_ahead() {
    let cases = [("both 0–100", (0, 100), (0, 100), (50, 50)), ("V1 0–100, A1 20–70", (0, 100), (20, 70), (50, 45))];
    for (name, v1, a1, (v1_end, a1_end)) in cases {
        for reversed in [false, true] {
            let mut s = Session::default();
            let c = unlinked_clips(&mut s, &[("V1", v1.0, v1.1), ("A1", a1.0, a1.1)]);
            let rate = s.sequence_rate();
            let f = |n: i64| rate.tick_of(n);
            let order: Vec<u64> = if reversed { vec![c[1].0, c[0].0] } else { vec![c[0].0, c[1].0] };
            s.execute("clip.speedDuration", json!({"clips": order, "speed": 200, "ripple": true})).unwrap();
            s.active_sequence().unwrap().check().unwrap();
            let label = format!("{name}, reversed: {reversed}");
            assert_eq!((range(&s, c[0]), range(&s, c[1])), ((f(v1.0), f(v1_end)), (f(a1.0), f(a1_end))), "{label}");
        }
    }
}

/// An unselected clip in the closing stretch on a sync-locked track still refuses the edit when
/// two selected clips change speed, whichever comes first.
#[test]
fn speed_up_with_ripple_on_two_selected_clips_is_refused_when_an_unselected_clip_is_in_the_way() {
    for reversed in [false, true] {
        let mut s = Session::default();
        let c = unlinked_clips(&mut s, &[("V1", 0, 100), ("A1", 0, 100), ("V2", 60, 90)]);
        let before = s.project.clone();
        let order: Vec<u64> = if reversed { vec![c[1].0, c[0].0] } else { vec![c[0].0, c[1].0] };
        let e = s.execute("clip.speedDuration", json!({"clips": order, "speed": 200, "ripple": true})).unwrap_err();
        assert!(e.to_string().contains("would break sync: V2 is sync-locked"), "reversed: {reversed}: {e}");
        assert_eq!(*s.project, *before, "reversed: {reversed}: a refused edit changes nothing");
    }
}

/// A later clip on the track of a selected clip must not move onto or past it while that clip waits
/// for its own group: with V1 first, the A1 clip at 100–105 moved to 50–55, ahead of the selected
/// A1 clip at 60–100. The edit refuses with a sync-lock conflict, whichever clip comes first.
#[test]
fn speed_up_with_ripple_on_two_selected_clips_is_refused_when_a_later_clip_would_pass_one() {
    for reversed in [false, true] {
        let mut s = Session::default();
        let c = unlinked_clips(&mut s, &[("V1", 0, 100), ("A1", 60, 100), ("A1", 100, 105)]);
        let before = s.project.clone();
        let order: Vec<u64> = if reversed { vec![c[1].0, c[0].0] } else { vec![c[0].0, c[1].0] };
        let e = s.execute("clip.speedDuration", json!({"clips": order, "speed": 200, "ripple": true})).unwrap_err();
        assert!(e.to_string().contains("would break sync"), "reversed: {reversed}: {e}");
        assert_eq!(*s.project, *before, "reversed: {reversed}: a refused edit changes nothing");
    }
}

/// [`unlinked_clips`] with Sync Lock set on every track as `sync_lock`.
fn unlinked_clips_sync(s: &mut Session, clips: &[(&str, i64, i64)], sync_lock: bool) -> Vec<ClipId> {
    let c = unlinked_clips(s, clips);
    for track in ["V1", "V2", "A1"] {
        s.execute("timeline.setTrack", json!({"track": track, "syncLock": sync_lock})).unwrap();
    }
    c
}

/// Selected clips at 0–100 on V1 and A1 with no link change in separate groups, and each group
/// ripples its own later material. Each group also rippled the sequence markers, so with
/// Sync Lock off a marker at 120 went to 320 while the later clips moved once, to 220. A marker
/// moves as far as the later clips, whichever clip comes first.
#[test]
fn speed_with_ripple_on_two_unlinked_tracks_moves_markers_with_the_later_clips() {
    for (speed, sync_lock) in [(50, false), (50, true), (200, false)] {
        for reversed in [false, true] {
            let mut s = Session::default();
            let c = unlinked_clips_sync(&mut s, &[("V1", 0, 100), ("A1", 0, 100), ("V1", 120, 140), ("A1", 120, 140)], sync_lock);
            s.state.ripple_sequence_markers = true;
            let rate = s.sequence_rate();
            let f = |n: i64| rate.tick_of(n);
            s.execute("markers.add", json!({"time": f(120).0, "name": "late"})).unwrap();
            let order: Vec<u64> = if reversed { vec![c[1].0, c[0].0] } else { vec![c[0].0, c[1].0] };
            let label = format!("speed {speed}, Sync Lock {sync_lock}, reversed {reversed}");
            s.execute("clip.speedDuration", json!({"clips": order, "speed": speed, "ripple": true})).unwrap();
            let q = s.active_sequence().unwrap();
            q.check().unwrap();
            let marker = q.markers.iter().find(|m| m.name == "late").map(|m| m.start);
            let (v, a) = (range(&s, c[2]).0, range(&s, c[3]).0);
            assert_eq!(v, a, "{label}: the later clips stay in sync");
            assert_eq!(marker, Some(v), "{label}: the marker moves as far as the later clips");
            if !sync_lock {
                let expect = if speed == 50 { f(220) } else { f(70) };
                assert_eq!(v, expect, "{label}: each later clip follows its own clip's new end");
            }
        }
    }
}

/// Selected clips of different lengths on V1 and A1 with no link, slowed down with Sync Lock off:
/// V1's later clip moves 100 frames and A1's 50. A marker over V1's later clip moved 150 frames,
/// once per group; it moves as far as the farther clip, as a split edit's markers do.
#[test]
fn slow_down_with_ripple_on_two_unlinked_tracks_moves_markers_as_far_as_the_farther_clip() {
    for reversed in [false, true] {
        let mut s = Session::default();
        let c = unlinked_clips_sync(&mut s, &[("V1", 0, 100), ("A1", 0, 50), ("V1", 120, 140), ("A1", 60, 80)], false);
        s.state.ripple_sequence_markers = true;
        let rate = s.sequence_rate();
        let f = |n: i64| rate.tick_of(n);
        s.execute("markers.add", json!({"time": f(120).0, "name": "late"})).unwrap();
        let order: Vec<u64> = if reversed { vec![c[1].0, c[0].0] } else { vec![c[0].0, c[1].0] };
        s.execute("clip.speedDuration", json!({"clips": order, "speed": 50, "ripple": true})).unwrap();
        let q = s.active_sequence().unwrap();
        q.check().unwrap();
        let marker = q.markers.iter().find(|m| m.name == "late").map(|m| m.start);
        assert_eq!((range(&s, c[2]).0, range(&s, c[3]).0), (f(220), f(110)), "reversed {reversed}: each later clip follows its own clip");
        assert_eq!(marker, Some(f(220)), "reversed {reversed}: the marker moves as far as the farther clip");
    }
}

/// Two selected clips on one track slowed down with ripple: each moves the material after it, so a
/// marker after both moves by both changes, as the last clip does.
#[test]
fn slow_down_with_ripple_on_two_clips_of_one_track_moves_a_later_marker_by_both() {
    for sync_lock in [false, true] {
        let mut s = Session::default();
        let c = unlinked_clips_sync(&mut s, &[("V1", 0, 100), ("V1", 100, 200), ("V1", 220, 240)], sync_lock);
        s.state.ripple_sequence_markers = true;
        let rate = s.sequence_rate();
        let f = |n: i64| rate.tick_of(n);
        s.execute("markers.add", json!({"time": f(220).0, "name": "late"})).unwrap();
        s.execute("clip.speedDuration", json!({"clips": [c[0].0, c[1].0], "speed": 50, "ripple": true})).unwrap();
        let q = s.active_sequence().unwrap();
        let marker = q.markers.iter().find(|m| m.name == "late").map(|m| m.start);
        assert_eq!(range(&s, c[2]).0, f(420), "Sync Lock {sync_lock}: the last clip moves by both changes");
        assert_eq!(marker, Some(f(420)), "Sync Lock {sync_lock}: the marker moves with it");
    }
}

/// An A1-only slow-down and a linked pair slowed down together with Sync Lock off. With the A1 clip
/// first, its ripple moves the pair's sound and not its picture, so the pair's members end at 150
/// on V1 and 250 on A1 when the pair changes. The A1 clip between them stays at 200, but the marker
/// on it moved on to 240, from the picture's end. The marker stays on the clip, whichever clip
/// comes first.
#[test]
fn slow_down_with_ripple_on_a_staggered_pair_after_an_unlinked_clip_moves_a_marker_once() {
    for reversed in [false, true] {
        let mut s = Session::default();
        let c = unlinked_clips_sync(&mut s, &[("A1", 0, 100), ("A1", 100, 110)], false);
        let rate = s.sequence_rate();
        let f = |n: i64| rate.tick_of(n);
        let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
        s.execute("timeline.place", json!({"item": item.0, "frame": 110, "sourceIn": f(48).0, "duration": f(40).0})).unwrap();
        let q = s.active_sequence().unwrap();
        let picture = q.video_tracks[0].items[0].id;
        let sound = q.audio_tracks[0].items.iter().find(|i| i.link.is_some()).map(|i| i.id).unwrap();
        let link = |c: ClipId| q.find_item(c).and_then(|(_, i)| i.link);
        assert_eq!(link(picture), link(sound), "the picture and its sound are linked");
        s.state.ripple_sequence_markers = true;
        s.execute("markers.add", json!({"time": f(100).0, "name": "on A1"})).unwrap();
        let order: Vec<u64> = if reversed { vec![picture.0, c[0].0] } else { vec![c[0].0, picture.0] };
        s.execute("clip.speedDuration", json!({"clips": order, "speed": 50, "ripple": true})).unwrap();
        let q = s.active_sequence().unwrap();
        q.check().unwrap();
        let marker = q.markers.iter().find(|m| m.name == "on A1").map(|m| m.start);
        let label = format!("reversed {reversed}");
        assert_eq!((range(&s, c[0]), range(&s, c[1]).0), ((f(0), f(200)), f(200)), "{label}: the A1 clip moves on by 100 frames");
        assert_eq!((range(&s, picture), range(&s, sound)), ((f(110), f(190)), (f(210), f(290))), "{label}: only the sound follows the A1 ripple");
        assert_eq!(marker, Some(f(200)), "{label}: the marker stays on the A1 clip");
    }
}
