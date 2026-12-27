//! Trimming and rate-stretching one side of a linked clip (#3300): `"linked": false` (Alt held
//! in the Timeline) edits only the given clip, while the default still edits its partners too.

use crate::Session;
use filmcraft_project::ClipId;
use filmcraft_time::{FrameRate, Tick};
use serde_json::json;

fn linked_pair() -> (Session, ClipId, ClipId) {
    linked_pair_at(None)
}

/// [`linked_pair`] in a sequence at `rate`, else at the new sequence's own rate.
fn linked_pair_at(rate: Option<FrameRate>) -> (Session, ClipId, ClipId) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Linked trim", "video": 1, "audio": 1})).unwrap();
    if let Some(rate) = rate {
        let id = s.state.active_sequence.unwrap();
        std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().settings.frame_rate = rate;
    }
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
    off_grid_pair_at(None)
}

fn off_grid_pair_at(rate: Option<FrameRate>) -> (Session, ClipId, ClipId) {
    let (mut s, video, sound) = linked_pair_at(rate);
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

/// At 23 fps a frame is not a whole number of ticks, so a move by n frames can be a tick off the time of n frames.
const UNEVEN: Option<FrameRate> = Some(FrameRate { num: 23, den: 1 });

fn frames(rate: FrameRate, t: Tick) -> i64 {
    rate.frame_at(rate.snap_nearest(t))
}

#[test]
fn a_dynamic_trim_at_an_uneven_rate_stops_only_at_a_real_limit() {
    for kind in ["trim", "ripple"] {
        for (edge, direction) in [("out", "reverse"), ("in", "forward")] {
            let (mut s, video, _) = linked_pair_at(UNEVEN);
            let rate = s.sequence_rate();
            let case = format!("{kind} {edge}");
            s.execute("trim.selectEditPoint", json!({"clip": video.0, "edge": edge, "kind": kind})).unwrap();
            s.execute("trim.shuttle", json!({"direction": direction, "clock": 0.0})).unwrap();
            for tenth in 1..=10 {
                s.execute("trim.tick", json!({"clock": f64::from(tenth) / 10.0})).unwrap();
                let info = s.execute("trim.monitor", json!({})).unwrap();
                assert_eq!(info["dynamic"]["atLimit"], json!(false), "{case}, tick {tenth}: {info}");
            }
            let moved = rate.frame_at(Tick::from_seconds_f64(1.0));
            assert_eq!(frames(rate, state(&s, video).1), 48 - moved, "{case}: a second of trimming");
            let sign = if direction == "reverse" { -1 } else { 1 };
            let info = s.execute("trim.monitor", json!({})).unwrap();
            assert_eq!(info["dynamic"]["offsetFrames"], json!(sign * moved), "{case}: {info}");
            assert_eq!(info[format!("{edge}Shift")], json!(sign * moved), "{case}: {info}");
            s.execute("trim.tick", json!({"clock": 600.0})).unwrap();
            let info = s.execute("trim.monitor", json!({})).unwrap();
            assert_eq!(info["dynamic"]["atLimit"], json!(true), "{case}: the clip cannot get shorter than a frame: {info}");
            assert_eq!(frames(rate, state(&s, video).1), 1, "{case}");
        }
    }
}

#[test]
fn the_trim_counters_count_each_frame_at_an_uneven_rate() {
    for kind in ["trim", "ripple"] {
        for (edge, step) in [("out", -1), ("in", 1)] {
            let (mut s, video, _) = linked_pair_at(UNEVEN);
            s.execute("trim.selectEditPoint", json!({"clip": video.0, "edge": edge, "kind": kind})).unwrap();
            for n in 1..=12 {
                s.execute("trim.nudge", json!({"frames": step})).unwrap();
                let info = s.execute("trim.monitor", json!({})).unwrap();
                assert_eq!(info[format!("{edge}Shift")], json!(step * n), "{kind} {edge}: {info}");
            }
        }
    }
}

#[test]
fn a_dynamic_trim_that_turns_around_keeps_an_edge_between_frames() {
    let (mut s, video, _) = off_grid_pair_at(UNEVEN);
    let rate = s.sequence_rate();
    let end = |s: &Session| state(s, video).0 + state(s, video).1;
    let before = end(&s);
    s.execute("trim.selectEditPoint", json!({"clip": video.0, "edge": "out", "kind": "ripple"})).unwrap();
    s.execute("trim.shuttle", json!({"direction": "reverse", "clock": 0.0})).unwrap();
    s.execute("trim.shuttle", json!({"direction": "forward", "clock": 0.5})).unwrap();
    s.execute("trim.tick", json!({"clock": 0.7})).unwrap();
    let moved = rate.frame_at(Tick::from_seconds_f64(0.2)) - rate.frame_at(Tick::from_seconds_f64(0.5));
    let off = (end(&s) - before - rate.tick_of(moved)).0.abs();
    assert!(off < rate.frame_duration().0 / 10, "moved by whole frames from where it stood, off by {off} ticks");
}

/// Turns a dynamic trim around after it stopped at a limit between two frames: it must run on, say
/// where the edge is, and stop again at the next real limit.
fn turn_around_at_a_limit(s: &mut Session, video: ClipId, edge: &str, kind: &str, to_limit: &str, back: &str) {
    let (_, placed, _) = state(s, video);
    let offset_of = |s: &Session| {
        let moved = state(s, video).1 - placed;
        // a later In edge shortens the clip
        if edge == "in" { -moved.0 } else { moved.0 }
    };
    s.execute("trim.selectEditPoint", json!({"clip": video.0, "edge": edge, "kind": kind})).unwrap();
    s.execute("trim.shuttle", json!({"direction": to_limit, "clock": 0.0})).unwrap();
    let r = s.execute("trim.tick", json!({"clock": 1.0})).unwrap();
    assert_eq!(r["dynamic"]["atLimit"], json!(true), "{kind} {edge}: the first limit: {r}");
    s.execute("trim.shuttle", json!({"direction": back, "clock": 1.0})).unwrap();
    let mut length = state(s, video).1;
    for tenth in 1..=5 {
        s.execute("trim.tick", json!({"clock": 1.0 + f64::from(tenth) / 10.0})).unwrap();
        let info = s.execute("trim.monitor", json!({})).unwrap();
        let case = format!("{kind} {edge}, tick {tenth}: {info}");
        assert_eq!(info["dynamic"]["atLimit"], json!(false), "{case}");
        assert!(state(s, video).1 < length, "{case}: the edge keeps moving");
        length = state(s, video).1;
        assert_eq!(info["dynamic"]["offset"], json!(offset_of(s)), "{case}: the offset is where the edge is");
    }
    let r = s.execute("trim.tick", json!({"clock": 600.0})).unwrap();
    assert_eq!(r["dynamic"]["atLimit"], json!(true), "{kind} {edge}: the other limit: {r}");
}

#[test]
fn a_dynamic_ripple_in_runs_on_after_it_turns_around_at_a_limit_between_frames() {
    // an In edge on a frame with five and a half frames of media before it
    let (mut s, video, _) = linked_pair_at(Some(FrameRate::FPS_30));
    let rate = s.sequence_rate();
    let half = Tick(rate.frame_duration().0 / 2);
    let id = s.state.active_sequence.unwrap();
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap();
    for it in q.all_tracks_mut().flat_map(|t| t.items.iter_mut()) {
        it.source_in = rate.tick_of(5) + half;
        it.duration = rate.tick_of(36);
    }
    turn_around_at_a_limit(&mut s, video, "in", "ripple", "reverse", "forward");
}

#[test]
fn a_dynamic_out_trim_runs_on_after_it_turns_around_at_a_limit_between_frames() {
    // an Out edge between two frames with a limit between two frames: the end of the media
    let (mut s, video, _) = off_grid_pair_at(Some(FrameRate::FPS_30));
    let rate = s.sequence_rate();
    let q = s.active_sequence().unwrap();
    let item = q.find_item(video).unwrap().1.item;
    let media = crate::media_duration(&s.project, &s.media, item).unwrap();
    let room = Tick(rate.tick_of(5).0 + rate.frame_duration().0 * 2 / 5);
    let id = s.state.active_sequence.unwrap();
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap();
    for it in q.all_tracks_mut().flat_map(|t| t.items.iter_mut()) {
        it.source_in = media - it.duration - room;
    }
    turn_around_at_a_limit(&mut s, video, "out", "trim", "forward", "reverse");
}
