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
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Speed", "video": 1, "audio": 1})).unwrap();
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

/// Clears the sequence markers and adds one per frame given, with Ripple Sequence Markers on.
fn rippling_markers(s: &mut Session, frames: &[i64]) {
    s.execute("markers.clearAll", json!({})).unwrap();
    s.execute("markers.rippleSequenceMarkers", json!({"on": true})).unwrap();
    for frame in frames {
        s.execute("markers.add", json!({"frame": frame})).unwrap();
    }
}

fn marker_starts(s: &Session) -> Vec<Tick> {
    s.active_sequence().unwrap().markers.iter().map(|m| m.start).collect()
}

/// Ripple Sequence Markers (#7296): the markers after the clip move with the later clips, one half way
/// through it stays half way through it, and those before it stay.
#[test]
fn speed_with_ripple_moves_the_sequence_markers() {
    for (speed, expected) in [(200, [10, 48, 60, 72, 96]), (50, [10, 48, 96, 144, 168])] {
        let mut s = Session::default();
        let [_, (picture2, _), (picture3, _)] = three_clips(&mut s);
        rippling_markers(&mut s, &[10, 48, 72, 96, 120]);
        let before = s.project.clone();
        s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": speed, "ripple": true})).unwrap();
        let f = |n: i64| s.sequence_rate().tick_of(n);
        assert_eq!(marker_starts(&s), expected.map(f), "{speed} %");
        assert_eq!(range(&s, picture3).0, f(expected[3]), "{speed} %: the marker on the next clip's first frame is still there");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(*s.project, *before, "{speed} %: one undo step restores the markers");
    }
}

#[test]
fn sequence_markers_stay_without_ripple_or_the_setting() {
    for (ripple, setting) in [(false, true), (true, false)] {
        let mut s = Session::default();
        let [_, (picture2, _), _] = three_clips(&mut s);
        rippling_markers(&mut s, &[72, 120]);
        s.execute("markers.rippleSequenceMarkers", json!({"on": setting})).unwrap();
        let before = marker_starts(&s);
        s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": 200, "ripple": ripple})).unwrap();
        assert_eq!(marker_starts(&s), before, "ripple {ripple}, setting {setting}");
    }
}

#[test]
fn sequence_markers_follow_the_speed_of_two_clips() {
    let mut s = Session::default();
    let [(picture1, _), (picture2, _), _] = three_clips(&mut s);
    rippling_markers(&mut s, &[24, 72, 120]);
    s.execute("clip.speedDuration", json!({"clips": [picture1.0, picture2.0], "speed": 200, "ripple": true})).unwrap();
    let f = |n: i64| s.sequence_rate().tick_of(n);
    assert_eq!(marker_starts(&s), [f(12), f(36), f(72)]);
}

/// Two clips above each other, not linked: at 50 % the later clip moves twice, and the markers stay with
/// the clip they are over all the same.
#[test]
fn sequence_markers_stay_with_their_clip_when_stacked_clips_change_speed() {
    for speed in [200, 50] {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.execute("file.newSequence", json!({"name": "Stacked", "video": 2, "audio": 1})).unwrap();
        let rate = s.sequence_rate();
        let item = s.project.items.values().find(|i| i.has_video() && i.as_media().is_some()).map(|i| i.id).unwrap();
        for (track, frame) in [("V1", 0), ("V2", 0), ("V1", 48)] {
            let place = json!({"item": item.0, "track": track, "frame": frame, "sourceIn": rate.tick_of(48).0, "duration": rate.tick_of(48).0, "audio": false});
            s.execute("timeline.place", place).unwrap();
        }
        let id = |track: usize, n: usize| s.active_sequence().unwrap().video_tracks[track].items[n].id;
        let (below, above, later) = (id(0, 0), id(1, 0), id(0, 1));
        s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
        rippling_markers(&mut s, &[24, 72]);
        s.execute("clip.speedDuration", json!({"clips": [below.0, above.0], "speed": speed, "ripple": true})).unwrap();
        let f = |n: i64| s.sequence_rate().tick_of(n);
        assert_eq!(marker_starts(&s), [f(24 * 100 / speed), range(&s, later).0 + f(24)], "{speed} %");
    }
}

/// Slower, with sound that runs 12 frames into the next picture: that picture moves by the sound's
/// change, and the marker on its first frame with it.
#[test]
fn a_sequence_marker_stays_on_the_next_picture_of_a_split_edit() {
    let mut s = Session::default();
    let [_, (picture2, sound2), (picture3, sound3)] = three_clips(&mut s);
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.trim", json!({"clip": sound3.0, "edge": "in", "mode": "regular", "deltaFrames": 12})).unwrap();
    s.execute("timeline.trim", json!({"clip": sound2.0, "edge": "out", "mode": "regular", "deltaFrames": 12})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    rippling_markers(&mut s, &[96]);
    s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": 50, "ripple": true})).unwrap();
    assert_eq!(marker_starts(&s), [range(&s, picture3).0]);
}

/// A marker over nothing moves with the next clip, and one after the last clip with that one.
#[test]
fn sequence_markers_over_empty_time_move_with_the_later_clips() {
    let mut s = Session::default();
    let [(picture1, _), (picture2, _), (picture3, _)] = three_clips(&mut s);
    s.execute("edit.clear", json!({"clips": [picture2.0]})).unwrap();
    rippling_markers(&mut s, &[72, 200]);
    s.execute("clip.speedDuration", json!({"clips": [picture1.0], "speed": 200, "ripple": true})).unwrap();
    let f = |n: i64| s.sequence_rate().tick_of(n);
    assert_eq!(range(&s, picture3).0, f(72));
    assert_eq!(marker_starts(&s), [f(48), f(176)]);
}

/// A marker with a duration that runs from the clip into the next one keeps both ends over their clips.
#[test]
fn a_marker_with_a_duration_is_retimed_at_both_ends() {
    let mut s = Session::default();
    let [_, (picture2, _), _] = three_clips(&mut s);
    rippling_markers(&mut s, &[]);
    s.execute("markers.add", json!({"frame": 72, "durationFrames": 36})).unwrap();
    s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": 200, "ripple": true})).unwrap();
    let f = |n: i64| s.sequence_rate().tick_of(n);
    let marker = &s.active_sequence().unwrap().markers[0];
    assert_eq!((marker.start, marker.start + marker.duration), (f(60), f(84)));
}

/// A speed can make a clip end between two frames, and the later markers with it. The marker commands still find them
/// on their frame, in the Program and in the Source monitor.
#[test]
fn marker_commands_reach_a_marker_between_two_frames() {
    for target in ["program", "source"] {
        let mut s = Session::default();
        let [(picture1, _), _, _] = three_clips(&mut s);
        rippling_markers(&mut s, &[60, 100]);
        s.execute("clip.speedDuration", json!({"clips": [picture1.0], "speed": 130, "ripple": true})).unwrap();
        let rate = s.sequence_rate();
        assert!(marker_starts(&s).iter().all(|m| rate.snap(*m) != *m), "the markers are between two frames");
        if target == "source" {
            let sequence = s.state.active_sequence.unwrap();
            s.execute("source.open", json!({"item": sequence.0})).unwrap();
        }
        s.execute("playhead.set", json!({"frame": 0})).unwrap();
        for (command, frame) in [("markers.goNext", 48), ("markers.goNext", 88), ("markers.goNext", 88), ("markers.goPrev", 48)] {
            s.execute(command, json!({"target": target})).unwrap();
            let at = if target == "source" { s.state.source_playhead } else { s.playhead() };
            assert_eq!(at, rate.tick_of(frame), "{target}: {command}");
        }
        let second = marker_starts(&s)[1];
        s.execute("markers.clearCurrent", json!({"target": target})).unwrap();
        assert_eq!(marker_starts(&s), [second], "{target}");
    }
}

/// Faster, several markers can end up on one frame, or at one time: Clear Selected Marker still takes one at a time.
#[test]
fn clearing_a_marker_keeps_the_others_on_its_frame() {
    let mut s = Session::default();
    let [_, (picture2, _), _] = three_clips(&mut s);
    rippling_markers(&mut s, &[72, 73, 74]);
    let f = |n: i64| s.sequence_rate().tick_of(n);
    let (f54, f72) = (f(54), f(72));
    s.edit_sequence("Marker beside the first", |q, _, _| {
        let mut beside = q.markers[0].clone();
        (beside.id.0, beside.start) = (u64::MAX - 1, f72 + Tick(1));
        q.markers.insert(1, beside);
        Ok(())
    })
    .unwrap();
    s.execute("clip.speedDuration", json!({"clips": [picture2.0], "speed": 400, "ripple": true})).unwrap();
    let before = marker_starts(&s);
    assert_eq!(before[..2], [f54, f54], "two markers at one time");
    assert!(before.iter().all(|m| s.sequence_rate().snap(*m) == f54));
    s.execute("playhead.set", json!({"frame": 54})).unwrap();
    for left in [&before[1..], &before[2..], &before[3..], &[]] {
        s.execute("markers.clearCurrent", json!({})).unwrap();
        assert_eq!(marker_starts(&s), left);
    }
}

/// A subclip that doesn't restrict trims shows its parent's whole media, but only the parent's markers in its range.
#[test]
fn clearing_a_source_marker_leaves_the_ones_the_monitor_does_not_show() {
    // (restricted, last tick of the subclip after frame 100, marker, playhead, cleared)
    let quarter = |s: &Session| Tick(s.sequence_rate().frame_duration().0 / 4);
    let cases = [
        ("outside the subclip's range", false, 20.5, 20, false),
        ("inside it, between two frames", false, 40.5, 40, true),
        ("on the part of a frame the subclip ends with", true, 100.0, 99, false),
        ("on its last whole frame", true, 99.5, 99, true),
    ];
    for (place, restrict, marker, playhead, cleared) in cases {
        let mut s = Session::default();
        three_clips(&mut s);
        let rate = s.sequence_rate();
        let at = |frame: f64| rate.tick_of(frame as i64) + Tick((rate.frame_duration().0 as f64 * frame.fract()) as i64);
        let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
        s.execute("source.open", json!({"item": item.0})).unwrap();
        s.execute("markers.add", json!({"target": "source", "time": at(marker).0})).unwrap();
        let end = rate.tick_of(100) + quarter(&s);
        let made = s.execute("clip.makeSubclip", json!({"item": item.0, "start": at(30.0).0, "end": end.0, "restrictTrims": restrict})).unwrap();
        s.execute("source.open", json!({"item": made["item"]})).unwrap();
        s.execute("source.setPlayhead", json!({"frame": playhead})).unwrap();
        s.execute("markers.clearCurrent", json!({"target": "source"})).unwrap();
        let left = s.project.item(item).unwrap().as_media().unwrap().markers.len();
        assert_eq!(left, usize::from(!cleared), "{place}");
    }
}

/// Match Frame can leave the Source playhead between two frames: the marker commands then use the frame it shows.
#[test]
fn source_marker_commands_use_the_frame_match_frame_left() {
    let mut s = Session::default();
    let [(picture1, _), _, _] = three_clips(&mut s);
    s.execute("clip.speedDuration", json!({"clips": [picture1.0], "speed": 130, "ripple": true})).unwrap();
    s.execute("playhead.set", json!({"frame": 7})).unwrap();
    s.execute("sequence.matchFrame", json!({})).unwrap();
    let (at, rate) = (s.state.source_playhead, s.sequence_rate());
    assert_ne!(at, rate.snap(at), "between two frames");
    let item = s.state.source_item.unwrap();
    let count = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().markers.len();
    s.execute("markers.add", json!({"target": "source"})).unwrap();
    s.execute("markers.goPrev", json!({"target": "source"})).unwrap();
    assert_eq!(s.state.source_playhead, at, "the marker on this frame is not the previous one");
    s.execute("markers.clearCurrent", json!({"target": "source"})).unwrap();
    assert_eq!(count(&s), 0);
}

/// A speed can leave the sequence's last marker on the part of a frame it ends with, past the Source playhead's last stop.
#[test]
fn source_marker_commands_stop_on_the_last_whole_frame() {
    let mut s = Session::default();
    let [(picture1, _), _, _] = three_clips(&mut s);
    rippling_markers(&mut s, &[60, 144]);
    s.execute("clip.speedDuration", json!({"clips": [picture1.0], "speed": 130, "ripple": true})).unwrap();
    let (rate, sequence) = (s.sequence_rate(), s.state.active_sequence.unwrap());
    s.execute("source.open", json!({"item": sequence.0})).unwrap();
    assert_eq!(rate.snap(marker_starts(&s)[1]), rate.tick_of(132), "the sequence ends on a part of frame 132");
    let stops = ["markers.goNext", "markers.goNext", "markers.goNext", "markers.goPrev"].map(|command| {
        s.execute(command, json!({"target": "source"})).unwrap();
        s.state.source_playhead
    });
    assert_eq!(stops, [48, 131, 131, 48].map(|n| rate.tick_of(n)));
}
