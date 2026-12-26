//! Trimming and rate-stretching one side of a linked clip (#3300): `"linked": false` (Alt held
//! in the Timeline) edits only the given clip, while the default still edits its partners too.

use crate::Session;
use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

fn linked_pair() -> (Session, ClipId, ClipId) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Linked trim", "video": 1, "audio": 1})).unwrap();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).unwrap().id;
    s.execute("timeline.place", json!({"item": item.0, "frame": 0, "duration": s.sequence_rate().tick_of(48).0})).unwrap();
    let q = s.active_sequence().unwrap();
    let (video, sound) = (q.video_tracks[0].items[0].id, q.audio_tracks[0].items[0].id);
    assert!(q.find_item(video).unwrap().1.link.is_some(), "the pair is linked");
    (s, video, sound)
}

fn state(s: &Session, id: ClipId) -> (Tick, Tick, Tick) {
    let (_, it) = s.active_sequence().unwrap().find_item(id).unwrap();
    (it.start, it.duration, it.source_in)
}

#[test]
fn unlinked_trim_leaves_the_partner_alone() {
    for mode in ["regular", "ripple"] {
        for edge in ["in", "out"] {
            let (mut s, video, sound) = linked_pair();
            let (before_v, before_a) = (state(&s, video), state(&s, sound));
            let delta = if edge == "in" { 10 } else { -10 };
            s.execute("timeline.trim", json!({"clip": video.0, "edge": edge, "mode": mode, "deltaFrames": delta, "linked": false})).unwrap();
            assert_eq!(state(&s, video).1, before_v.1 - s.sequence_rate().tick_of(10), "{mode} {edge}: the video is trimmed");
            assert_eq!(state(&s, sound), before_a, "{mode} {edge}: the linked audio keeps its range");
            assert!(s.state.linked_selection, "the global toggle stays on");

            // without the flag, the partner follows as before
            let (mut s, video, sound) = linked_pair();
            s.execute("timeline.trim", json!({"clip": video.0, "edge": edge, "mode": mode, "deltaFrames": delta})).unwrap();
            assert_eq!(state(&s, video).1, before_v.1 - s.sequence_rate().tick_of(10));
            assert_eq!(state(&s, sound).1, before_a.1 - s.sequence_rate().tick_of(10), "{mode} {edge}: the linked audio follows");
        }
    }
}

#[test]
fn unlinked_rate_stretch_leaves_the_partner_alone() {
    let (mut s, video, sound) = linked_pair();
    let (before_v, before_a) = (state(&s, video), state(&s, sound));
    s.execute("timeline.rateStretch", json!({"clip": video.0, "edge": "out", "deltaFrames": 12, "linked": false})).unwrap();
    assert_eq!(state(&s, video).1, before_v.1 + s.sequence_rate().tick_of(12));
    assert_eq!(state(&s, sound), before_a, "the linked audio keeps its range");

    let (mut s, video, sound) = linked_pair();
    s.execute("timeline.rateStretch", json!({"clip": video.0, "edge": "out", "deltaFrames": 12})).unwrap();
    assert_eq!(state(&s, video).1, before_v.1 + s.sequence_rate().tick_of(12));
    assert_eq!(state(&s, sound).1, before_a.1 + s.sequence_rate().tick_of(12), "the linked audio follows");
}

#[test]
fn a_linked_trim_between_two_frames_keeps_the_picture_on_frames() {
    for (mode, edge) in [("regular", "in"), ("regular", "out"), ("ripple", "in"), ("ripple", "out")] {
        for from_sound in [false, true] {
            let (mut s, video, sound) = linked_pair();
            let rate = s.sequence_rate();
            let third = rate.frame_duration().0 / 3;
            let ten = rate.tick_of(10).0 + third;
            let delta = if edge == "in" { ten } else { -ten };
            let clip = if from_sound { sound } else { video };
            let edge_kind = if edge == "in" { filmcraft_edit::Edge::In } else { filmcraft_edit::Edge::Out };
            let mode_kind = if mode == "ripple" { filmcraft_edit::TrimMode::Ripple } else { filmcraft_edit::TrimMode::Regular };
            let shown = crate::commands::trim_delta(&s, clip, edge_kind, mode_kind, Tick(delta)).unwrap();
            let before = state(&s, video);
            let r = s.execute("timeline.trim", json!({"clip": clip.0, "edge": edge, "mode": mode, "delta": delta})).unwrap();
            let (start, duration, _) = state(&s, video);
            let case = format!("{mode} {edge}, from the sound: {from_sound}");
            assert!(duration < before.1, "{case}: the picture is shorter");
            for t in [start, start + duration] {
                assert_eq!(rate.snap_nearest(t), t, "{case}: the picture's edges are on frames");
            }
            assert_eq!((state(&s, sound).0, state(&s, sound).1), (start, duration), "{case}: the sound stays with the picture");
            assert_eq!(r["delta"].as_i64(), Some(shown.0), "{case}: the preview gives the delta the trim makes");
        }
    }
}

#[test]
fn a_sound_that_leaves_its_picture_alone_is_trimmed_between_frames() {
    // unlinked (Alt), or with the picture's track locked, no picture moves
    for locked in [false, true] {
        let (mut s, video, sound) = linked_pair();
        let third = s.sequence_rate().frame_duration().0 / 3;
        let (before_v, before_a) = (state(&s, video), state(&s, sound));
        if locked {
            let track = s.active_sequence().unwrap().video_tracks[0].id;
            s.execute("timeline.setTrack", json!({"track": track.0, "locked": true})).unwrap();
        }
        s.execute("timeline.trim", json!({"clip": sound.0, "edge": "out", "delta": -third, "linked": locked})).unwrap();
        assert_eq!(state(&s, sound).1, before_a.1 - Tick(third), "locked: {locked}");
        assert_eq!(state(&s, video), before_v, "locked: {locked}");
    }
}

/// The linked pair with both edges a third of a frame past a frame, as a speed change or a media end can leave them.
fn off_grid_pair() -> (Session, ClipId, ClipId) {
    let (mut s, video, sound) = linked_pair();
    let rate = s.sequence_rate();
    let third = Tick(rate.frame_duration().0 / 3);
    let id = s.state.active_sequence.unwrap();
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap();
    for it in q.all_tracks_mut().flat_map(|t| t.items.iter_mut()) {
        it.start = rate.tick_of(4) + third;
        it.duration = rate.tick_of(36);
    }
    (s, video, sound)
}

#[test]
fn extending_a_picture_edge_between_frames_ends_on_the_playhead() {
    for kind in ["trim", "ripple"] {
        let (mut s, video, sound) = off_grid_pair();
        let ph = s.sequence_rate().tick_of(44);
        s.execute("playhead.set", json!({"time": ph.0})).unwrap();
        s.execute("trim.selectEditPoint", json!({"clip": video.0, "edge": "out", "kind": kind})).unwrap();
        s.execute("trim.extendToPlayhead", json!({})).unwrap();
        for c in [video, sound] {
            let (start, duration, _) = state(&s, c);
            assert_eq!(start + duration, ph, "{kind}");
        }
    }
}

#[test]
fn a_trim_of_a_picture_edge_between_frames_lands_on_the_frame_asked() {
    for (mode, edge) in [("regular", "in"), ("regular", "out"), ("ripple", "in"), ("ripple", "out")] {
        let (mut s, video, _) = off_grid_pair();
        let rate = s.sequence_rate();
        let (start, duration, _) = state(&s, video);
        // the edge that moves on the timeline: a ripple trim of the In edge keeps the start and moves the end
        let moves_start = mode == "regular" && edge == "in";
        let at = if moves_start { start } else { start + duration };
        let frame = rate.snap_nearest(if moves_start { at + rate.tick_of(5) } else { at - rate.tick_of(5) });
        let delta = if edge == "in" && mode == "ripple" { at - frame } else { frame - at };
        s.execute("timeline.trim", json!({"clip": video.0, "edge": edge, "mode": mode, "delta": delta.0})).unwrap();
        let (start, duration, _) = state(&s, video);
        assert_eq!(if moves_start { start } else { start + duration }, frame, "{mode} {edge}");
    }
}

#[test]
fn whole_frames_move_a_picture_edge_between_frames_by_as_much() {
    for edge in ["in", "out"] {
        let (mut s, video, _) = off_grid_pair();
        let five = s.sequence_rate().tick_of(5);
        let (_, before, _) = state(&s, video);
        let frames = if edge == "in" { 5 } else { -5 };
        s.execute("timeline.trim", json!({"clip": video.0, "edge": edge, "deltaFrames": frames})).unwrap();
        assert_eq!(state(&s, video).1, before - five, "{edge}");
    }
}
